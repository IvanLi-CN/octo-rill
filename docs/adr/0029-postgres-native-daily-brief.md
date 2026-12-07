# ADR 0029: PostgreSQL 原生日报引擎与整篇润色流水线

## Status

Accepted

## Context

`release-daily-brief-v2`、`release-reading-content` 与 `brief-snapshot-timezone` 定义的日报合同（V2 章节结构、按用户时区的自然日窗口、release 要点复用 smart 结果、润色 canonical 校验与 deterministic 回退、release memberships）全部实现在 `src/ai.rs` / `src/api.rs` / `src/jobs.rs`，而这三个模块在 `src/main.rs` 里是 `#[allow(dead_code)]` 的不可达代码。生产路径上 `brief.generate` / `brief.daily_slot` 只由 `BriefExecutor` 处理，它按 `user_id` 读退役表 `public.releases`、固定 `UTC` / `now-1d..now` 的窗口、不读 smart 投影、不写 memberships、把 `generation_source` 写成合同外的 `postgres_deterministic`。

由此产生四条互相独立的缺陷：新同步的 Release 不进日报；窗口与时区不随用户偏好；`brief_release_memberships` 在 PG 侧没有写入者（release 详情可见性与 Dashboard 历史折叠同时失效）；`retry.recent_failures` 车道只挑 `content_refresh_failed`，而该值在 PG 侧无人写入，`brief.refresh_content` / `brief.history_recompute` 也没有 PG 执行器。

同时存在两个互相矛盾的唯一性契约：`migrations_pg/0009_brief_runtime.sql` 的 `idx_briefs_user_window_unique` 表达“窗口快照”，而 `0017_brief_user_date_unique.sql` 为迁就占位执行器的 `ON CONFLICT (user_id, date)` 又加了 `idx_briefs_user_date_unique`。用户改时区或本地边界时，两者对“同一 key_date 是否允许出现第二个窗口”给出相反答案。

可选路径：继续给 `BriefExecutor` 打补丁；把合同实现整体迁成 PG 原生；或让 SQLite 运行时代码复活为第二写入者。

## Decision

- **PG 原生引擎是日报唯一写入者。** 新增 `src/postgres_brief.rs`，`brief.generate` 与 `brief.daily_slot` 只做参数解包与调用它。窗口按 payload → 已存快照 → 用户偏好（`briefs::compute_daily_window_for_key_date`）顺序解析，落库写真实 `date` / `window_start_utc` / `window_end_utc` / `effective_time_zone` / `effective_local_boundary`；未关闭的窗口拒绝生成。
- **唯一性契约收敛到 key_date。** 一天一条快照，按 `(user_id, date)` 原位刷新并保留 `brief_id` 与 `created_at`；`idx_briefs_user_window_unique` 在 `migrations_pg/0028` 删除。改时区是重写同一天的快照，不是新增一条。
- **memberships 与快照同事务。** 生成时按窗口序 `DELETE` + `INSERT brief_release_memberships`，让 release 详情可见性、Dashboard 折叠与日报卡读同一份投影，不再依赖正文里的链接解析。
- **release 要点复用既有 smart 投影。** 日报读 `content_current_result_projections` 的 `polishing` 投影（按 `release_audience` 选 `smart_public` / `smart_authorized`）；当该 Release 整套受众变体既没有可用投影、也没有任何阅读工作项时，才通过 `admit_release_smart_request` 为其主变体提交全局工作，本轮回退 deterministic。已有终态失败状态的 Release 不由此路径重试（重试由内容侧的重试面负责），不新增第三条摘要链路：Feed、详情与日报消费同一份变更事实。
- **整篇润色是第三条全局 pipeline。** 新增 `brief_polishing` + `canonical_resource_type = 'brief'`，接入既有 content worker，从而复用 claim/lease、退避、`blocked_config`、`llm_calls` 审计与“只有产出通过输出契约才能发布投影”的规则。`BriefExecutor` 只读 ready 投影，未 ready 或校验不通过即落 deterministic 正文，因此润色失败永不阻塞日报生成。
- **generation_source 是一个词表。** 词表定义在 `briefs.rs::generation_source`，`migrations_pg/0028` 以 `NOT VALID` 的 CHECK 固化（不校验导入行，但拒绝新写入的拼写错误）；Dashboard 折叠、release 详情回退与 retry 车道都从该词表取值，不再各自内联字符串。
- **修复车道回到 PG。** `brief.refresh_content` 与 `brief.history_recompute` 成为 PG 执行器与调度 lane：前者重写正文不再满足 V2 契约的快照，后者把导入快照**重写**为按当前 `repo_releases` 重建的 V2 正文并补窗口与 memberships（导入正文只当作可重建的输入，不再原样保留）；两者各自把无法重建的行写成失败标记——`content_refresh_failed` 由要求窗口字段非空的 `retry.recent_failures` 车道重新入队，`history_recompute_failed` 由重算车道自身的候选谓词在下一轮重新选中。

## Consequences

- 日报正文稳定包含 `## 项目更新` 与 `## 获星与关注` 两章（含空态），并且窗口、时区与本地上边界等于用户偏好推导值，不再是 UTC 固化值。
- `public.releases` 在日报迁移后没有任何在线读者，成为纯退休对象；下线评估留给后续主题，本决定只停止读它。
- 日报消费 `polishing` 投影后，其变更要点与 Feed / 详情逐字一致；同一窗口内的 release 摘要 admission 每次运行最多 `SMART_ADMISSION_CAP` 条，冷窗口不会造成 provider 突发。
- `brief_polishing` 的投影是整篇正文，因此 `source_hash` 随 deterministic 正文变化：任何一次内容变化都会新建一个工作身份，而不是复用旧投影。
- 数据库新增 `pipeline = 'brief_polishing'` 与 `canonical_resource_type = 'brief'` 的允许值，读侧管理页与活动 lane 需要把新 pipeline 计入，而不是当成未知行。
- 断言旧行为的历史测试（例如“空窗口省略 `## 获星与关注`”）被改写为新契约，旧格式快照由 `brief.refresh_content` 原位修复而不是靠重算猜测。

## Alternatives Rejected

- **继续在 `BriefExecutor` 上打补丁**：读退役表、丢弃 payload 窗口、不写 memberships 这三件事分别需要同一套引擎，补丁会把日报逻辑继续分裂在 legacy 与 PG 两侧。
- **让 `public.releases` 重新获得写入者**：共享缓存 `repo_releases` 已是唯一 release 事实来源，再造一条按用户的镜像写入会引入第二份 release 真相。
- **整篇润色放在 `BriefExecutor` 内部直接调用 provider**：绕过 claim/lease、退避与 `blocked_config`，失败无法重试，也不再是投影的唯一发布者。
- **日报摘要另建 `brief_summary` pipeline**：release 级摘要已经存在且被 Feed/详情消费，再建一条会得到与阅读面不一致的变更事实。
- **保留 `(user_id, window)` 唯一索引并允许同一 key_date 多条快照**：与 `briefs.date` 的读模型唯一键、Dashboard 折叠与 `brief.generate` 的 upsert 语义直接冲突，且没有任何调用方需要一天两条快照。
- **给 CHECK 做全表校验**：导入库存在历史自由文本，校验型 ALTER 会让服务启动失败；`NOT VALID` 在保留导入行的同时约束新写入。
