# 管理员任务中心的消费组划分与队列视图

本主题覆盖两件事：把 `job_tasks` 的消费从单一 FIFO 消费者改成按消费组的独立消费循环，以及把任务中心顶部的统计换成能回答“哪条链路堵、堵在哪一步”的视图。上游决定见 [ADR 0031](../../adr/0031-task-consumer-groups-and-factory-replanning.md)。

本主题同时取代 `postgresql-runtime` REQ-PGR-010 中“一次逻辑调用内切换候选模型”与“单次 `complete` 最多 8 次上游尝试”的条款：模型在会话开始时固定。取代范围与保留部分见 [HISTORY.md](./HISTORY.md) 的替代关系。

## 术语边界

本主题引入“消费组”作为任务消费的划分单位。它与三个既有概念不同，任何实现与文档都不得把它们混用：

- **消费组**（本主题）：`star` / `release` / `brief` / `polish` / `ops`。回答“哪些任务类型共用一条 claim 循环”；一个组只有一条循环，没有组级并发配置，组的处理能力来自执行器完成一个任务的速度。
- **`task_group`**（既存）：任务中心列表的筛选维度。取值包括任务分组 `sync` / `briefs` / `operations`，以及既有的入队方式别名 `scheduled` / `user_sync` / `realtime`（另有 `legacy` 与 `all`）；语义不变。
- **`AdminJobTaskLane`**（既存代码）：任务的入队方式，取值 `Scheduled` / `UserSync` / `Realtime`。

原因：`lane` 在仓库里已经指代阅读模式（feed 的 `原文 / 润色`，见 `docs/product.md`）与入队方式，本主题不再复用它。

## 背景 / 问题陈述

- `job_tasks` 只有一个消费者：`run_registered_until_shutdown` 在进程内只被 spawn 一次（`src/postgres_server.rs:681`），250ms 轮询、每 tick claim 一条、按 `created_at` 全局 FIFO（`src/postgres_jobs.rs:307`）。一次润色或其他长任务执行期间，全部同步任务停在原地。唯一的隔离是 `sync.subscriptions` 与 `retry.recent_failures` 的 claim 特判（`src/postgres_jobs.rs:320`）。
- 任务中心顶部的三个数字（队列中 / 运行中 / 近 24h 成功 / 失败）混合了瞬时计数与 24 小时计数，也混合了全部链路，看不出哪条链路积压、积压发生在排队还是等待上游退避。
- 待办实际分散在多个来源：`job_tasks`（派发与生命周期）、`content_work_items`（内容准入与投影账本）、`repo_release_work_items`（仓库刷新账本）、`star_sync_epochs`（星标对账进度）。只看 `job_tasks.status` 会把“还没编排”与“已派发待执行”混成一个数字。

## 目标 / 非目标

### Goals

- 每个消费组拥有独立的 claim 循环，长任务不再阻塞其他消费组。
- 任务中心顶部按消费组 × 队列来源展示“待编排 / 待派发 / 执行中 / 等待会话 / 阻塞”，并在同一行给出近 24 小时失败量。
- 消费组声明、消费循环、观测分组共用同一份声明源，避免出现第二份清单。

### Non-goals

- 不实现任务工厂的编排策略本身（装箱、上下文长度分组、任务包成员选择），只定义其对外契约与观测位。
- 不交付资格记录的写入与工厂重编排：本主题只要求失败不再表现为自动重试行，见 REQ-CONSUMER-004 的范围说明。
- 不实现日报生成器的内容修复，该工作见 issue #462。
- 不合并 `job_tasks` 与 `content_work_items` 的存储。
- 不新增 LLM 队列；模型访问只由 LLM 调度器按会话授权。
- 不改动内容输出契约与 prompt 结构。
- 不改动阅读模式的 lane 选择器与 `AdminJobTaskLane` 的入队语义。

## 范围（Scope）

### In scope

- 后端：`src/postgres_worker.rs`、`src/postgres_jobs.rs`、`src/admin_job_groups.rs`、`src/postgres_content.rs`、`src/postgres_admin_jobs.rs`。
- 后端：新增会话实体与其限流查询，`llm_calls` 关联会话；`GET /api/admin/jobs/llm/status` 的等待与并发数字改由会话表提供（Modify）。
- 迁移：`migrations_pg/` 新增会话表与必要索引，`llm_calls` 增加会话关联列；`content_work_items.status` 扩展 `awaiting_session`。
- 前端：`web/src/admin/JobManagement.tsx` 顶部统计区、`web/src/api.ts` 类型与请求、demo fixtures 与 Storybook。
- 自动化测试：Rust 单测 + Playwright 管理页用例。

### Out of scope

- 任务详情的既有渲染与 LLM 调用详情页。
- 计划任务手动触发入口的交互。
- 退役 SQLite 运行时的任何改动。
- 资格记录写入与任务工厂编排（后续主题）。

## 需求（Requirements）

### MUST

- REQ-CONSUMER-001：消费组必须是单一声明源。消费循环的 task_type 白名单、`GET /api/admin/jobs/overview` 的分组、前端图例三者都从 `src/admin_job_groups.rs` 的同一声明派生，不得各存一份清单。
- REQ-CONSUMER-002：每个消费组由独立的 claim 循环消费，循环之间不共享进度。claim 仍使用现有的事务与 `FOR UPDATE SKIP LOCKED` 语义，隔离通过白名单实现，而不是通过新的调度算法。
- REQ-CONSUMER-003：每个消费组恰好一条 claim 循环，循环数不读任何设置、也不新增配置项。组的处理能力来自执行器完成一个任务的速度，而不是循环数：`repo_release_worker_concurrency` 已经在 `sync.releases` 任务内部限定 in-flight 请求数，把它当作循环数会把这个预算乘上循环数（N 个循环 × N 个请求，实际并发变 N²），因此必须只保留它原有的含义。provider 侧并发由会话限流器统一约束。
- REQ-CONSUMER-004：本主题范围内，任务失败不再产生“待重跑的任务”，也不出现自动重试行；`available_at` 继续只表达“延迟可运行”。失败之后的资格记录与按目标状态的重新编排由任务工厂主题承接，其存储与写入不在本主题交付。
- REQ-CONSUMER-005：本主题内 `content_work_items` 的重试字段只收敛语义、不改写入：`next_retry_at` 继续作为“最早可领取”的门控（等待会话的退避也写它），`retry_after_at` 继续作为手动重试的冷却门槛。停止写入 `retry_expires_at` / `deferred_provider` / `blocked_config` 随任务工厂主题：工厂尚未接管失败工作之前停写，会让失败的工作项永久滞留。读取端必须始终容忍历史行。
- REQ-CONSUMER-006：会话是一等实体。任务向调度器申请会话，会话在开始时固定调度器给出的模型，会话期间不更换；`llm_calls` 必须能归因到所属会话与所属任务。
- REQ-CONSUMER-007：LLM 调度器按“模型 × 并行会话数”限流，且限额在多实例部署下不随实例数放大；调度器不持有等待派发的会话。
- REQ-CONSUMER-008：取不到会话槽位的任务进入明确的 `awaiting_session` 状态并释放执行并发名额，不得占用“执行中”名额空转。内容工作项同理：`content_work_items.status` 扩展同值，两类实体在队列视图中都计入「等待会话」；两类实体的重新领取都必须同时满足“退避窗已到”与“仍存在空槽”，不得在一无所获的情况下每 tick 重试。
- REQ-CONSUMER-009：`sync.notifications`、`sync.all`、`sync.access_refresh` 归入 `star` 组；复合任务保持单一任务类型，不拆分为多个入队单位。
- REQ-CONSUMER-010：`translation.generate`（用户按需润色）与工厂派发的润色任务共用同一执行路径、并发与失败语义；按需请求只作为准入理由，不引入第二条执行路径。
- REQ-CONSUMER-011：实现与文档必须为三个维度使用不同名称：消费组、列表筛选维度 `task_group`、入队方式（现有 `AdminJobTaskLane`）。不得新增以 `lane` 命名的消费分组类型。
- REQ-OBS-001：`GET /api/admin/jobs/overview` 必须按消费组与队列来源分组返回计数，并对每个消费组返回近 24 小时失败量；顶层 `queued` / `running` 在迁移期内保留。
- REQ-OBS-002：任务中心顶部必须按消费组展示五段队列深度（待编排 / 待派发 / 执行中 / 等待会话 / 阻塞），并提供全局合计。
- REQ-OBS-003：现有三张 KPI 卡必须删除，不得与新口径并存。
- REQ-OBS-004：图表中每个可点击单元必须能下钻到已按消费组与状态筛选的任务列表。
- REQ-OBS-005：观测必须区分“没有工作”与“数据不可用”。任一来源查询失败时必须显式标记该来源不可用，不得以 0 代替。
- REQ-OBS-006：日报必须在队列视图中作为一等分组可见：既包含已派发的日报任务（待派发 / 执行中 / 等待会话），也包含“已到期但仍无可见当日日报”的用户欠账，后者计入待编排。欠账判定必须复用 `brief_snapshot_is_visible` 的可见性规则，不得在 SQL 里另写一份近似口径。
- REQ-OBS-007：日报欠账只统计已过期仍未生成的部分；本地生成时间尚未到达的用户不计入待编排。
- REQ-OBS-008：移除 `overview` 中前端从未使用的 `enabled_scheduled_slots` / `total_scheduled_slots`，并同步更新 demo fixtures 与端到端 mock。

### SHOULD

- 每个消费组显示最老等待时长，使“堵但没在动”与“堵但仍在消化”可区分。
- 移动端折叠为每消费组一行紧凑摘要，五段深度以最小宽度保留序关系。

## 接口契约（Interfaces & Contracts）

### 消费组声明

消费组的 key、标签与 task_type 集合在 `src/admin_job_groups.rs` 声明，映射如下；每组恰好一条 claim 循环（REQ-CONSUMER-003），因此表里不再单列并发。

| 消费组 | 标签 | task_type | 备注 |
| --- | --- | --- | --- |
| `star` | 星标与账号采集 | `sync.starred`、`sync.notifications`、`sync.all`、`sync.access_refresh` | `sync.all` / `sync.access_refresh` 是内部串行的复合任务，保留为单个任务，不拆分 |
| `release` | Release 同步与仓库刷新 | `sync.releases`、`sync.repo_release` | 仓库刷新账本为 `repo_release_work_items`；`sync.releases` 任务内部用 `repo_release_worker_concurrency` 限定 in-flight 请求 |
| `brief` | 日报 | `brief.daily_slot`、`brief.generate`、`brief.refresh_content`、`brief.history_recompute` | 四个 id 同属日报域：槽位入队与内容生成由同一 executor 承载，内容刷新与历史重算由 brief 流水线执行器承载；日报必须在队列视图中始终可见 |
| `polish` | 润色 | `translation.generate`、`polish.backfill` | 用户按需请求与工厂派发共用同一执行路径与并发；按需请求是工厂的一种准入理由 |
| `ops` | 运维 | `webhook.push.manage`、`webhook.push.reconcile`、`retry.recent_failures`、`release.reading_backfill` | 失败重试与回填属运维域 |

claim 白名单与 `POSTGRES_TASK_EXECUTOR_TYPES` 取交集：声明中存在但尚无执行器的类型（`release.reading_backfill`、`retry.recent_failures`）只参与观测分组与列表筛选，不会被领取，因此刻意排队等待执行器的行保持排队，而不是被领取后判失败。

### 队列来源

`queues[].sources[].source` 是前端直接渲染的契约字符串，取值固定为下表列出的六个；每个消费组由其中一到多个来源组成，来源之间不合并成一个数字。

| 消费组 | `sources[].source` | 数据来源 |
| --- | --- | --- |
| `star` | `job_tasks` | `job_tasks` 中 `sync.starred` 等类型的待派发与执行中 |
| `star` | `star_sync_epochs` | 未收口的星标对账 epoch |
| `release` | `job_tasks` | `sync.releases`、`sync.repo_release` |
| `release` | `repo_release_work_items` | 仓库刷新账本 |
| `release` | `repo_release_backoff` | `repo_release_sync_state.backoff_until` 仍在退避窗内的仓库 |
| `brief` | `job_tasks` | `brief.*` |
| `brief` | `briefs_backlog` | 已到期但仍无可见当日日报的用户欠账 |
| `polish` | `job_tasks` | `translation.generate`、`polish.backfill` |
| `polish` | `content_work_items` | `pipeline='polishing'` 的工作项，以及同一执行器承载的 `pipeline='brief_polishing'`（日报文档润色） |
| `ops` | `job_tasks` | Webhook 与回填类类型 |

### `GET /api/admin/jobs/overview`（Modify）

```json
{
  "queued": 3,
  "running": 1,
  "failed_24h": 2,
  "succeeded_24h": 8,
  "generated_at": "2026-12-07T00:00:00Z",
  "queues": [
    {
      "key": "polish",
      "label": "润色",
      "oldest_wait_seconds": 320,
      "failed_24h": 1,
      "sources": [
        { "source": "job_tasks", "state": "ok", "awaiting_plan": null, "queued": 3, "running": 1, "awaiting_session": null, "blocked": null },
        { "source": "content_work_items", "state": "ok", "awaiting_plan": null, "queued": 5, "running": 3, "awaiting_session": null, "blocked": 1 }
      ]
    }
  ]
}
```

- 样例中顶层 `queued` / `running` 是迁移期保留的全链路计数，与被展示消费组的来源数字不是同一口径的求和关系；实现时不得用来源数字覆盖它们。
- `queues[].key` 取值即消费组 key；`queues` 是消费组维度的队列深度，与列表筛选维度 `task_group` 无关。
- `sources[].state` 取值为 `ok` 或 `unavailable`；`unavailable` 时该来源的计数不得以 0 解释（REQ-OBS-005）。
- `queues[].failed_24h` 在聚合查询失败时为 `null`，前端显示为 `—`；此时全局合计也不得给出一个遗漏该组的数字。
- `sources[].awaiting_plan` 由该消费组的资格查询提供：日报欠账（`briefs_backlog`）是第一个这样的来源，它计入待编排。尚未接入资格查询的消费组返回 `null`，前端显示为“未接入”，不得显示为 0。
- `sources[].awaiting_session` 与 `sources[].blocked` 同理：该状态尚未由运行时产生时返回 `null`。`blocked` 当前只在 `content_work_items` 来源上可用，计入 `blocked_config` 与 `deferred_provider`；REQ-CONSUMER-005 落地后这两个状态只存在于迁移期历史行，新的阻塞来源（模型健康与工厂资格条件）随工厂主题接入。
- `repo_release_backoff` 来源把退避窗内的仓库计为待派发：它们的刷新工作已知且在等待，而不是未接入。

### `GET /api/admin/jobs/realtime`（Modify）

- 新增查询参数 `consumer_group`，取值为消费组 key（`star` / `release` / `brief` / `polish` / `ops`）或 `all`；空值与 `all` 不筛选。
- 该参数是队列视图分段下钻的契约：点击消费组的分段时，前端按该组 key 传参，列表只返回该组的任务类型；响应结构不变（`items` / `page` / `page_size` / `total`）。
- 未知取值按“失败关闭”处理：返回空列表，而不是忽略筛选后返回全部任务。

### `GET /api/admin/jobs/llm/status`（Modify）

- 等待与并发数字改由会话表提供：等待中的请求数取两类 `awaiting_session` 实体之和，并行数取按模型统计的进行中会话数；`max_concurrency` 语义不变，仍是**每个模型各自**的并行会话上限。

### 数据与存储（internal / Modify）

- 新增会话表（会话 id、调度器给出的固定模型、状态、所属任务与工作项、起止时间），索引按 `(model, status)` 支持限流计数。
- `llm_calls` 增加会话关联列；历史行为空的调用继续可读。
- `content_work_items` 的 `next_retry_at` 继续作为最早可领取门控被写入（失败重试与等待会话的退避共用），`retry_after_at` 继续作为手动重试冷却门槛被写入；`retry_expires_at` / `deferred_provider` / `blocked_config` 在本主题内保持可读，写入端何时停写由任务工厂主题决定。
- `llm_sessions` 以 `(model, status)` 索引统计每个模型的进行中会话；槽位计数与授予在同一个事务内完成并取模型级咨询锁，多实例下限额不随实例数放大。
- 两类实体的领取条件都要求“仍存在空槽”（任务侧叠加 `available_at` 退避，工作项侧叠加 `next_retry_at`），因此等待会话不会变成空转轮询。
- 失败资格记录（最早可再编排时间与尝试次数）的存储与写入由任务工厂主题定义，不在本主题交付；本主题只要求它不以 `job_tasks` 自动重试行的形式出现。

## 观测呈现

- 每个消费组一行水平堆叠条，分段顺序为 待编排 → 待派发 → 执行中 → 等待会话 → 阻塞；行右侧显示近 24 小时失败量与最老等待时长。
- 顶部第一行为全局合计；删除现有三张 KPI 卡。
- 颜色沿用任务中心既有状态色（排队=琥珀、进行中=天蓝、失败=红），新增分段使用中性色以避免与状态色混淆。
- 点击分段下钻到已筛选的列表视图；筛选参数走既有任务路由状态。

## 验收

- VER-CONSUMER-DECLARATION：消费组声明是唯一来源——用夹具断言 claim 白名单、`overview` 分组与前端图例同源（新增或改名一个任务类型只需改声明一处即可同时生效）。
- VER-CONSUMER-ISOLATION：一条长任务（例如润色）执行期间，`sync.starred` 仍能被 claim 并完成；用固定夹具在同一进程内验证。
- VER-CONSUMER-CONFIG：消费组的循环数不随任何设置变化；调大 `repo_release_worker_concurrency` 不会增加 claim 循环数，该旋钮仍只作用于 `sync.releases` 任务内部的 in-flight 请求上限。
- VER-CONSUMER-NORETRY：任务失败后 `job_tasks` 不出现自动重试行；`available_at` 只表达延迟可运行。
- VER-CONSUMER-GATE：`next_retry_at` 仍是内容工作项最早可领取的时间门控（失败退避与等待会话退避都写它），`retry_after_at` 仍写入手动重试冷却；写入端仍保留 `retry_expires_at` / `deferred_provider` / `blocked_config` 的兼容读取。
- VER-CONSUMER-COMPOSITE：`sync.all` 与 `sync.access_refresh` 保持单一任务类型并归入 `star` 组；`/api/me/resume` 与仪表盘同步入口语义不变。
- VER-CONSUMER-ONDEMAND：用户按需润色请求与工厂派发的润色任务在同一消费组并发下执行，不存在第二条执行路径与第二套失败语义。
- VER-CONSUMER-NAMING：代码与文档中不存在以 `lane` 命名的消费分组；阅读 lane 与 `AdminJobTaskLane` 的既有语义保持不变。
- VER-SESSION-PIN：同一会话内的全部 `llm_calls` 具有相同模型；模型失败并进入冷却后，会话不切换到 fallback 模型；每条 `llm_calls` 都能归因到所属会话与所属任务，未关联会话的历史行仍可读。
- VER-SESSION-LIMIT：并行会话数达到模型限额时，新任务与内容工作项都进入 `awaiting_session`，等待期间不计入“执行中”并释放执行并发名额；槽位释放后按等待顺序重新领取；限额在启动多个实例时保持一致。
- VER-OBS-OVERVIEW：`overview` 返回按消费组与来源分组的计数，每个消费组的 `failed_24h` 与该组的失败任务数一致，顶层 `queued` / `running` 仍按全链路口径返回；来源查询失败时该来源标记为 `unavailable` 而不是 0。
- VER-OBS-SEGMENTS：顶部渲染五段队列深度与全局合计；缺省分段不显示为 0。
- VER-OBS-DRILLDOWN：点击任一分段后，列表以该消费组 key 作为 `consumer_group` 参数请求，返回的筛选口径与分段一致；未知消费组 key 返回空列表。
- VER-OBS-NO-LEGACY-KPI：任务中心顶部不再渲染原三张 KPI 卡，相关端到端断言同步更新。
- VER-OBS-BRIEF-VISIBLE：日报在队列视图中始终可见；已到期但仍无可见当日日报的用户计入待编排，而已生成但被仪表盘可见性规则隐藏的历史行不得计入。
- VER-OBS-BRIEF-DUE：本地生成时间尚未到达的用户不计入日报待编排。
- VER-OBS-SLOTS-REMOVED：`overview` 不再返回 `enabled_scheduled_slots` / `total_scheduled_slots`，前端与 mock 无残留引用。

## Related ADRs

- [ADR 0031: 任务消费组与内容工作项双轨，失败由任务工厂重编排](../../adr/0031-task-consumer-groups-and-factory-replanning.md)
- [ADR 0023: PostgreSQL 运行时权威](../../adr/0023-postgresql-runtime-authority.md)
- [ADR 0024: PostgreSQL 内容处理运行时](../../adr/0024-postgres-content-processing-runtime.md)
- [管理员任务中心（二期）](../admin-job-center-phase2/SPEC.md)
- [管理员任务中心：LLM 调度观测与调用排障](../admin-llm-scheduler-observability/SPEC.md)
- issue #462：日报生成在 PostgreSQL 运行时的内容修复
