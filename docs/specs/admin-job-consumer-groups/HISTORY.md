# 演进历史（管理员任务中心的消费组划分与队列视图）

## 关键事实

- 2026-12-07：本主题从“任务中心顶部缺少队列长度图表”这一观察出发，核实后发现根因不在前端：`job_tasks` 只有一个消费者，长任务会阻塞其它全部任务；待办实际分散在 `job_tasks`、`content_work_items`、`repo_release_work_items`、`star_sync_epochs` 四处，因此任何只看 `job_tasks.status` 的统计都无法说明积压成因。
- 2026-12-07：确立“失败不重试、由任务工厂重编排”的口径。仓库刷新已经是这一模式的既存事实（退避窗 + 下一轮重选候选），润色的 `next_retry_at` / `deferred_provider` / `blocked_config` 原地重试与之不一致，随本主题收敛。
- 2026-12-07：确立“LLM 没有队列，只有调度器”的口径。模型路由原本发生在一次逻辑调用内部（primary 之后 fallback，上限 8 次上游尝试），与“会话内模型固定”冲突；该行为由本主题替换。
- 2026-12-07：分组术语定为“消费组”。`lane` 在仓库中已同时指 feed 的 `原文 / 润色` 阅读模式与代码里的 `AdminJobTaskLane` 入队方式，本主题不再复用它。

## 替代关系

- 本主题取代 `docs/specs/admin-job-center-phase2/SPEC.md` 与其 `contracts/http-apis.md` 中 `GET /api/admin/jobs/overview` 的响应契约（含被移除的 `enabled_scheduled_slots` / `total_scheduled_slots`）与任务中心顶部呈现，其余部分继续有效。
- 本主题取代 `docs/specs/postgresql-runtime/SPEC.md` 的 REQ-PGR-010 / VER-PGR-010 中“一次逻辑调用内切换候选模型”与“单次 `complete` 最多 8 次上游尝试”的条款：模型改由会话授予时固定，会话内最多两次尝试，全部候选都在退避时挂起为 `awaiting_session`，只有未配置任何模型才 fail closed；该 SPEC 其余条款继续有效。
- 本主题不取代 `docs/specs/admin-llm-scheduler-observability/SPEC.md` 的调用排障视图；LLM 调度页继续保留，但其中的等待与并发数字改由会话实体提供。
- 日报内容修复不属于本主题，见 issue #462。

## 被否方案

- 单消费者内部做按组轮询的公平调度：不解决长任务阻塞。
- 每个业务域独立成表与独立运行时：`sync.repo_release` 的跨表写入会被切碎。
- 在任务层引入 `attempt_count` 与自动重试：与工厂重编排冲突。
- 复用 `lane` 命名消费分组：与阅读模式及 `AdminJobTaskLane` 撞名。
