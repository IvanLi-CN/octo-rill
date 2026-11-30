# 实现状态（仓库治理页与账号级同步观测）

## 当前状态

- Lifecycle: active
- Implementation: 账本写入、池派生读模型与页面语义已落地；Dashboard 自适应窗口、管理员状态筛选与退役表删除待补
- Created: 2026-06-29
- Last: 2026-11-30
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 运行时归属

- 运行时权威存储是 PostgreSQL（ADR 0023）；本主题的读面只能读取 `public` schema 下的池表、逐仓账本、`admin_runtime_settings` 与 `job_tasks`。
- `repo_refresh_governance_snapshots`、`repo_refresh_governance_cycles`、`repo_refresh_governance_cycle_members`、`repo_refresh_governance_retention_state` 在 PostgreSQL 运行时没有写入者，属于退役对象。
- `repo_refresh_system_budget_per_window` 在 PostgreSQL 运行时没有调度消费者；退役的治理概览仍把它当作压力分母，随页面读模型切换删除。

## 覆盖表

| Requirement | Intended implementation surface | Status |
| --- | --- | --- |
| REQ-RRG-001 | 刷新池派生查询（`user_release_visible_repos`，排除 disabled/paused） | implemented；`postgres_repo_governance::load_pool` |
| REQ-RRG-002 | 治理优先级窗口函数 | implemented；同一条 CTE 的 `ROW_NUMBER()` |
| REQ-RRG-003 | `ReleasesExecutor` 与 `RepoReleaseRefreshExecutor` 共用 `repo_release_sync_state` upsert | implemented；`postgres_repo_sync_ledger` 为唯一写入方 |
| REQ-RRG-004 | 老化分桶、压力与覆盖率派生 | implemented；`postgres_repo_governance::{govern,stats}` + 单元测试 |
| REQ-RRG-005 | `GET /api/admin/repos/overview` | implemented；summary / account_sync / grid_cells |
| REQ-RRG-006 | `GET /api/admin/repos` | implemented；query + aging，缺失优先排序 |
| REQ-RRG-007 | `/admin/repos` 页面 | implemented；三卡、账号同步说明、活动图与明细 |
| REQ-RRG-008 | 暂停账号维护与 `/account/paused` 恢复 | partial；每日 03:15 维护与暂停访问拦截已实现，但 PostgreSQL `POST /api/me/resume` 在同一事务内写恢复与入队，入队失败会回滚恢复并返回 500，未满足“入队失败 MUST NOT 回滚恢复状态”；`/api/admin/users` 的 enabled/paused/disabled 状态筛选尚未实现 |
| REQ-RRG-009 | 读路径不触碰上游、账本缺行为 `missing` | implemented；只读本地表，无账本行即 `missing` |
| REQ-RRG-010 | Dashboard 自适应新鲜度审计 | partial；新鲜度审计读接口与 `status_counts` 已在 PostgreSQL，账号级同步不写 watcher，1–30 分钟自适应窗口策略未实现 |

## 当前已知缺陷

- 退役表仍在数据库中（无写入方、无读方）；删除随 `sqlite-runtime-retirement` 的 forward migration 执行。
- `PATCH /api/admin/jobs/sync/runtime-config` 在 PostgreSQL 路由中缺失，任务中心的“订阅同步设置”保存路径不完整。
- 页面每次请求会加载整张刷新池（当前约 850 行）在内存中排序与分页；池规模显著增长前可接受，但需重新评估。

## 验证命令

- `cargo test --locked --bin octo-rill postgres_tasks`
- `TEST_PG_TASKS_URL=… cargo test --locked --bin octo-rill postgres_tasks -- --ignored`
- `bash scripts/pg_seed_suite.sh`（治理池与账本套件 `pg_seed_admin_governance_test.py` 待新增）
- `cd web && bun run lint && bun run build`
- `bun --no-install "$LOOMHELM_TOOLKIT_ROOT/skills/bin/spec_contract_check.ts" --path docs/specs/repo-refresh-governance/SPEC.md`（需先把 `LOOMHELM_TOOLKIT_ROOT` 指向 skill 工具根；本仓库不含该脚本）

## Remaining Gaps

- Dashboard 1–30 分钟自适应窗口与任务级新鲜度审计仍待实现；`/api/admin/users` 状态筛选与 `POST /api/me/resume` 的回滚语义缺口见覆盖表。
- 退役表的删除随 `sqlite-runtime-retirement` 的删除批次执行。
