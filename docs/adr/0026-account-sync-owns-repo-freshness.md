# ADR 0026: 账号级同步拥有仓库新鲜度

## Status

Accepted

## Context

ADR 0023 把 PostgreSQL 定为唯一运行时权威，但 `repo_refresh_governance_*` 这套治理账本没有随之迁移写入方：

- 唯一写入路径是 `src/sync.rs` 里的 `sync.subscriptions` 阶段，它依赖 `repo_release_work_items` 共享队列与 SQLite writer。
- PostgreSQL 调度器只入队按用户的 `sync.releases` 与 `sync.notifications`，worker 注册表里没有 `sync.subscriptions`；没有任何 PG 代码写这些表。
- 最后一次写入是 `2026-11-21T19:40:15Z`，迁移冻结时刻为 `19:40:34Z`；最后一个 `sync.subscriptions` 任务在 `19:40:33Z` 失败。
- 但管理页照常渲染：2026-11-30 仍显示“去重仓库数 1035 / 闭环 300/1035 / 选择窗口 2992150”，而当时活跃池是 844，且账号级同步每 10 分钟正常刷新（`repo_releases` 最后写入 `2026-11-30T02:43Z`）。
- 单仓执行器写 `repo_release_sync_state`，账号级执行器不写；因此“每仓最近成功时间”在 PG 运行时里没有完整来源。

可选路径：把预算选仓与冻结闭环迁移成 PG 原生实现；保留冻结快照只读；或让账号级同步成为新鲜度的唯一来源。

## Decision

- **账号级同步拥有新鲜度。** 每个活跃账号的 `sync.releases` 覆盖其全部可见仓库，单仓刷新与 webhook 复用同一份读取路径。不引入第二套调度真相。
- **逐仓账本是唯一来源。** 账号级与单仓执行器共用一个 `repo_release_sync_state` upsert：成功推进 `last_success_at` 并保存 `etag`/`last_modified`，失败只推进 `last_attempt_at` 与错误，匿名预算延后不改写成功或错误事实。后续读取复用条件请求。
- **治理读面派生，不物化。** 刷新池、治理优先级、老化分桶、压力与覆盖率由池表与账本即时派生；850 行规模不需要快照表、重建任务或 writer 锁。
- **退役预算模型。** `repo_refresh_system_budget_per_window`、`repo_refresh_governance_*`、闭环批次与选择窗口不再是运行时契约。页面删除这些字段，SPEC 同步删除对应需求；`migrations_pg/0025_drop_repo_refresh_governance.sql` 删除表与预算列（forward-only），SQLite 侧写入路径随退役批次删除。
- **公开指标口径跟随。** `deduplicatedRepositories`、`pressure` 与 `freshness` 改用同一池派生；`freshness` 分桶改为 30 分钟 / 6 小时 / 24 小时并按治理优先级排序，允许数值口径在切换日断裂。

## Consequences

- 页面数字首次反映真实池与真实新鲜度；历史截图记录的是退役模型，不再作为当前 UI 契约。
- 账号同步以“全量覆盖”换掉“预算限流”，GitHub 读取量下降依赖条件请求而非少选仓库。
- 公开指标的压力值定义改变，12 小时趋势在切换日不连续；这是可接受的口径变更，需要在 `public-metrics-api` 的 HISTORY 记录日期。
- 两个执行器共享 upsert 后，同一公共仓库被多个账号读取时以最后一次成功为准；这是既有共享缓存语义，不是新增冲突。
- 单账号超大仓库集仍受单次任务时长约束，覆盖率是观测值，不承诺 SLA。
- 删除治理表后，任何仍读 `repo_refresh_governance_*` 的代码会显式失败而不是静默返回冻结行。

## Alternatives Rejected

- **在 PG 重建预算选仓与闭环批次**：需要新的选仓器、member 账本、retention 任务与 writer 协调，而账号级同步已经全量覆盖；再造一层会给出与真实刷新不一致的第二套压力数字。
- **保留冻结快照只读并在页面标注时间**：数字依旧错误（1035 vs 844），且标注无法让运维从页面判断“现在是否在正常刷新”。
- **只改页面文案、继续读快照**：把一个数据缺陷包装成展示缺陷，下一次读者仍会重复同样的误判。
- **让治理页直接读 `public_repo_release_usage`**：该表按 API 消费者登记，不覆盖未被公开访问的仓库，不等于刷新池。
