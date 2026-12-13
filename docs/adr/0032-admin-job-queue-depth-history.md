# ADR 0032: 队列深度历史在应用内采样，不复用 Prometheus

## Status

Accepted

## Context

任务中心顶部的队列深度是即时聚合：`GET /api/admin/jobs/overview` 每次打开页面按消费组与队列来源现算一遍，进程里没有任何历史。管理员因此只能看到“现在堵成什么样”，看不出“是在恶化还是在消化”。

仓库里已经有两处与历史相关的既存设施，但都不能直接承担这件事：

- Prometheus 的 `octorill_queue_depth{executor}` 与 `octorill_queue_oldest_age_seconds{executor}` 由 `src/metrics.rs::set_queue` 发布，历史保存在 Prometheus 里。它的维度是执行器（`jobs` / `content` / `translation` / `repo_release` / `search_projection`），不是消费组；`awaiting_session` 与 `blocked` 只有合并后的 `running` 与总量，没有分段；采集默认关闭，没有任何对外可见的历史可用。
- ADR 0020 明确“应用内不新增性能历史库与图表”，理由是避免把性能趋势写进业务库、扩大写竞争，并让性能历史留在 Prometheus。

同时，队列深度本身不是纯性能指标：它是管理员对业务积压的判读对象，和“待派发 / 等待会话 / 阻塞”的语义绑在同一个工作队列模型上，`briefs_backlog` 这类来源还是逐用户现算的结果。

## Decision

- 在应用内新增一张低频的采样表，把 `overview` 已经算出的消费组 × 队列来源深度按分钟落一行，供任务中心画历史。
- 采样由进程内的固定循环写入，不读任何设置来控制间隔；表按 `(bucket_start, consumer_group)` 主键幂等写入，同一时间片重复采样不产生重复行。当前部署按单实例运行，幂等写入只是让“多实例不会写出重复的历史点”，不引入 leader 选举或跨实例协调。
- 保留期固定，由同一个循环顺带删除过期行，不依赖外部 cron。
- 采样与 Prometheus 各管一段：Prometheus 继续承担执行器维度的性能趋势与告警（MON-08），采样表承担消费组 × 队列来源的业务积压历史。两者不互相替代，也不把同一份数据写两遍。
- 采样是只读观测：采样写入失败不得影响任务领取、执行或 `overview` 的响应。

## Considered Options

- 只读 Prometheus：需要把采集默认打开才有历史，且必须把 label 扩成分段 × 消费组，与“label 必须有界、不得承载业务身份”的既有约束冲突；`octorill_queue_depth` 也无法表达“未接入”与 0 的区别。
- 前端在页面停留期间累积样本：刷新即丢，只能看到当前这几次打开的片段，不能回答“昨天发生了什么”。
- 不新增存储、只把 `octorill_queue_depth` 的 executor 换成消费组：仍然要依赖 Prometheus 可达，且会打乱已有看板与告警的维度。

## Consequences

- ADR 0020 “应用内不新增性能历史库”的结论被本 ADR 收窄：不与 Prometheus 重复的性能趋势仍留在 Prometheus，业务积压的历史在应用内。
- 历史点的数值是采样那一刻的成果，与前端打开页面时的即时查询不同源；两者相差最多一个采样间隔，界面必须如实表达这一点，不得把即时值伪造成采样点。
- 采样表是纯增量数据：删除它只会丢失历史曲线，不影响任何业务状态与恢复路径。
