# 实现状态（仓库治理页与账号级同步观测）

## 当前状态

- Lifecycle: active
- Implementation: 账本、读模型、页面、暂停恢复语义、管理员筛选、运行时设置 PATCH 与 Dashboard 自适应新鲜度审计均已落地；退役表与预算字段已由 `0025` 删除
- Created: 2026-06-29
- Last: 2026-12-01
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 运行时归属

- 运行时权威存储是 PostgreSQL（ADR 0023）；本主题的读面只能读取 `public` schema 下的池表、逐仓账本、`repo_release_watchers`、`admin_runtime_settings` 与 `job_tasks`。
- `repo_refresh_governance_snapshots`、`repo_refresh_governance_cycles`、`repo_refresh_governance_cycle_members`、`repo_refresh_governance_retention_state` 与 `admin_runtime_settings.repo_refresh_system_budget_per_window` 已由 `migrations_pg/0025_drop_repo_refresh_governance.sql` 删除；读模型与页面 MUST NOT 再引用退役键。

## 覆盖表

| Requirement | Intended implementation surface | Status |
| --- | --- | --- |
| REQ-RRG-001 | 刷新池派生查询（`user_release_visible_repos`，排除 disabled/paused） | implemented；`postgres_repo_governance::load_pool` |
| REQ-RRG-002 | 治理优先级窗口函数 | implemented；同一条 CTE 的 `ROW_NUMBER()` |
| REQ-RRG-003 | `ReleasesExecutor` 与 `RepoReleaseRefreshExecutor` 共用 `repo_release_sync_state` upsert | implemented；`postgres_repo_sync_ledger` 为唯一写入方 |
| REQ-RRG-004 | 老化分桶、压力与覆盖率派生 | implemented；`postgres_repo_governance::{govern,stats}` + 单元测试 |
| REQ-RRG-005 | `GET /api/admin/repos/overview` | implemented；summary / account_sync / grid_cells |
| REQ-RRG-006 | `GET /api/admin/repos` | implemented；query + aging，缺失优先排序 |
| REQ-RRG-007 | `/admin/repos` 页面 | partial；三卡、账号同步说明、活动图与明细已实现，新读面的 1440x900 与窄视口视觉证据待补 |
| REQ-RRG-008 | 暂停账号维护与 `/account/paused` 恢复 | implemented；维护任务、恢复接口与 enabled/paused/disabled 筛选均已实现，恢复先提交再入队，入队失败返回 `access_sync_enqueue_failed` 且不撤销恢复 |
| REQ-RRG-009 | 读路径不触碰上游、账本缺行为 `missing` | implemented；只读本地表，无账本行即 `missing` |
| REQ-RRG-010 | Dashboard 自适应新鲜度审计 | implemented；`POST /api/sync/all?return_mode=task_id` 创建带标记的 `sync.access_refresh`；Release 阶段冻结时刻、有效仓库数、Release 队列、并发、活跃 Dashboard 任务与策略档位，按固定矩阵逐仓计算 1–30 分钟窗口并只由压力放宽；`postgres_release_freshness` 写 pending/终态 watcher 与共享 work item 槽位，任务结果与 `release_freshness_assessed` 事件携带审计摘要；管理员明细接口的 `items`、`status_counts` 与 `pending/succeeded/failed/deferred` 白名单读取这些行；延后仓库仍只记延后，不写账本 |

## 当前已知缺陷

- 页面每次请求会加载整张刷新池（当前约 850 行）在内存中排序与分页；池规模显著增长前可接受，但需重新评估。

## 验证命令

- `cargo test --locked --bin octo-rill postgres_tasks`
- `TEST_PG_TASKS_URL=… cargo test --locked --bin octo-rill postgres_tasks -- --ignored`
- `bash scripts/pg_seed_suite.sh`（含 `pg_seed_admin_governance_test.py`；需要可用的 PostgreSQL）
- `cd web && bun run lint && bun run build`
- `bun --no-install "$LOOMHELM_TOOLKIT_ROOT/skills/bin/spec_contract_check.ts" --path docs/specs/repo-refresh-governance/SPEC.md`（需先把 `LOOMHELM_TOOLKIT_ROOT` 指向 skill 工具根；本仓库不含该脚本）

## Remaining Gaps

- 自适应审计的逐仓明细接口仍只服务于 `sync.access_refresh`；非 Dashboard 的 `sync.all` 任务保留共享 30 分钟缓存语义，不写 watcher。
