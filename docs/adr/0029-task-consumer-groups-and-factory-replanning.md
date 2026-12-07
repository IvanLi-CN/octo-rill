# ADR 0029: 任务消费组与内容工作项双轨，失败由任务工厂重编排

## Status

Accepted

## Context

PostgreSQL 运行时当前有两个持久化的执行基座，它们各自成立，但组合起来产生了三处说不清的行为：

- `job_tasks` 只有一个消费者。`run_registered_until_shutdown` 在整个进程里只被 `tokio::spawn` 一次（`src/postgres_server.rs:681`），250ms 轮询、每 tick 恰好 claim 一条、`ORDER BY created_at ASC` 全局 FIFO（`src/postgres_jobs.rs:307`）。任何一条长任务在执行期间都阻塞其余全部任务。唯一的例外是 `sync.subscriptions` 与 `retry.recent_failures` 在 claim SQL 里被特判成“同类型有 running 就跳过”（`src/postgres_jobs.rs:320`），这是补丁，不是分组机制。
- `content_work_items` 是第二套基座，有自己的 supervisor 与 recovery loop（`src/postgres_content.rs` 的 `run_supervisor` 与 `run_recovery_loop`）、自己的状态枚举、自己的三个重试时间字段（`next_retry_at` / `retry_expires_at` / `retry_after_at`）与失败分类。它和 `job_tasks` 不共享 claim、lease、重试或终态语义。
- 模型选择发生在一次逻辑调用内部：`complete_with_audit` 的候选模型循环依次尝试 primary 与 fallback，上限 8 次上游尝试、每模型 2 次（`src/postgres_translate.rs`）。

同时，仓库刷新已经是一个事实上的“工厂”模式：失败写入 `repo_release_sync_state.backoff_until`（`src/postgres_repo_release_worker.rs:711`、`src/postgres_repo_sync_ledger.rs:117`），claim 侧跳过退避窗内的仓库（`src/postgres_jobs.rs:333`），由下一个 sweep 重新挑选候选。而润色是“原地重试”模式：`next_retry_at` / `retry_expires_at` / `deferred_provider` / `blocked_config` 把失败重试编码在同一个工作项上。

结果是：任务中心顶部的三个数字（队列中 / 运行中 / 近 24h 成功失败）既无法说明哪条链路堵塞，也无法说明堵塞发生在排队、等待上游退避，还是等待模型配额。

命名上还有一处既存歧义：`lane` 在仓库里已经指 feed 的 `原文 / 润色` 阅读模式（`docs/product.md`）与代码中的入队方式（`AdminJobTaskLane`）。本决定引入新的分组维度，必须与两者分开命名。

## Decision

- **消费组划分**：`job_tasks` 保持单表，按消费组起独立 claim 循环，每组恰好一条，循环持有该组的 task_type 白名单。消费组取 `star` / `release` / `brief` / `polish` / `ops`。不新增组级并发配置，也不把任何设置当循环数用：`sync.releases` 已经用 `admin_runtime_settings.repo_release_worker_concurrency` 限定自己任务内部的 in-flight 请求数，若再按它开循环，N 条循环各自再开 N 个请求，实际并发会变成 N²；该旋钮只保留它原有的含义。分组维度命名为“消费组”，不复用 `lane`，也不与列表筛选维度 `task_group` 混用。
- **采集类失败统一重新编排**：星标、Release、通知与仓库刷新都不再保留原地重试分支，失败只留资格记录。
- **不做装箱**：退役路径中的 token 预算装箱（`docs/specs/llm-batch-efficiency/SPEC.md`）在 PostgreSQL 侧仍然缺失，属于独立立项，不在本决定范围内。
- **复合任务不拆分**：`sync.all` 与 `sync.access_refresh` 在一次执行里串行星标、Release 与通知，保留为单个任务类型并入 `star` 组；该组的并发不逐子域细分。
- **双轨并存，职责分离**：`job_tasks` 是任务派发与生命周期；`content_work_items` 是内容准入与投影账本。不合并存储，也不在两者之上再造第三套状态机。
- **失败不重试，改为重编排**：任务失败只留一条资格记录（最早可再编排时间、尝试次数），不保留“待重跑的任务”。任务包由任务工厂按目标状态重新推导，成员可与上一次不同，可以增减。
- **按需触发与工厂派发同路径**：用户按需请求（例如 `translation.generate`）只作为工厂的一种准入理由，与工厂派发的任务共用同一执行路径、并发与失败语义，不新增第二条路径。
- **LLM 没有队列，只有调度器**：任务向调度器申请会话，调度器给出模型并按模型与并行会话数限流，不持有等待派发的会话。会话是一等实体，模型在会话开始时固定，会话期间不再更换；失败后是否重试、是否开启新会话由任务自己决定。
- **`content_work_items` 不再写原地重试语义**：`next_retry_at` / `retry_expires_at` / `deferred_provider` / `blocked_config` 表达的重试与阻塞，改由工厂的资格条件与调度器的模型健康表达；同组的 `retry_after_at` 保留为手动重试的冷却门槛，不属于自动重试决策。

## Consequences

- 任务中心的可观测口径变成“待编排 / 待派发 / 执行中 / 等待会话 / 阻塞”，而不是任务原始状态的直方图。`GET /api/admin/jobs/overview` 需要按消费组与来源分组，见 `docs/specs/admin-job-consumer-groups/SPEC.md`。
- 需要新增会话实体表，`llm_calls` 挂到会话之下；限流以会话表为计数真相源，因此多实例部署下限额不随实例数放大。
- 需要在代码里引入任务工厂这一等概念。当前“目标状态 → 要做什么”的逻辑分散在 `admit_release_polish` / `admit_release_smart_request` / `admit_announcement_smart_work`、`polish.backfill` 游标与 `PENDING_CONTENT_MARKER` 三处，没有统一入口，因此也没有“待编排量”这个数字可观测。
- 可重试性要有一个明确的落点（工厂的资格条件），而不能继续停留在工作项的原地重试字段上。

## Alternatives Rejected

- **保持单循环，改为按消费组轮询的公平调度**：轮询公平不等于并发隔离，一次长 LLM 任务仍会让同步任务停摆。
- **每个业务域一张表 + 独立运行时**：`sync.repo_release` 必须同时写 `job_tasks` 与 `repo_release_work_items`，拆表会把同一个事务切成跨表事务，迁移代价远超收益。
- **任务层引入 `attempt_count` + 自动重试 + 死信状态**：把重试决策放在任务层，与“失败部分由工厂重新编排”直接冲突，会让同一次失败被两层各重试一次。
- **保留 `content_work_items` 的原地重试字段，只把决策挪到工厂**：字段还在，就会有人继续写，两套重试表达会长期共存。
- **会话内允许 primary → fallback 换模型**：同一段对话前后由不同模型生成，输出契约与审计都无法归因。
- **用 `lane` 命名消费分组**：与阅读模式及 `AdminJobTaskLane` 撞名，读者无法判断 `lane` 指哪一层。
