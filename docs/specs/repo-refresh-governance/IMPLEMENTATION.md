# 实现状态（仓库治理页与账号级同步观测）

## 当前状态

- Lifecycle: active
- Implementation: 部分落地；逐仓账本写入与池派生读模型尚未实现，页面当前读取退役快照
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
| REQ-RRG-001 | 刷新池派生查询（starred ∪ 纳入的 owned ∪ following，排除 disabled/paused） | pending；当前页面读退役快照 |
| REQ-RRG-002 | 治理优先级窗口函数 | pending |
| REQ-RRG-003 | `ReleasesExecutor` 与 `RepoReleaseRefreshExecutor` 共用 `repo_release_sync_state` upsert | pending；仅单仓路径写入 |
| REQ-RRG-004 | 老化分桶、压力与覆盖率派生 | pending |
| REQ-RRG-005 | `GET /api/admin/repos/overview` | pending；当前返回冻结快照字段 |
| REQ-RRG-006 | `GET /api/admin/repos` | pending；当前返回目标窗口筛选选项 |
| REQ-RRG-007 | `/admin/repos` 页面 | pending；当前仍展示预算与闭环批次 |
| REQ-RRG-008 | 暂停账号维护与 `/account/paused` 恢复 | partial；每日 03:15 维护与暂停访问拦截已实现，但 PostgreSQL `POST /api/me/resume` 在同一事务内写恢复与入队，入队失败会回滚恢复并返回 500，未满足“入队失败 MUST NOT 回滚恢复状态”；`/api/admin/users` 的 enabled/paused/disabled 状态筛选尚未实现 |
| REQ-RRG-009 | 读路径不触碰上游、账本缺行为 `missing` | partial；读路径只读，但页面仍读退役快照，账本缺行尚未派生为 `missing` |
| REQ-RRG-010 | Dashboard 自适应新鲜度审计 | partial；新鲜度审计读接口与 `status_counts` 已在 PostgreSQL，账号级同步不写 watcher，1–30 分钟自适应窗口策略未实现 |

## 当前已知缺陷

- 治理页读取的物化快照最后写入 `2026-11-21T19:40:15Z`，页面显示 1035 个仓库、闭环 300/1035、选择窗口 2992150；同期活跃池为 844 个仓库，账号级同步持续成功（`repo_releases` 最后写入 `2026-11-30T02:43Z`）。
- 账号级 `sync.releases` 不写 `repo_release_sync_state`，因此每仓最近成功时间只由单仓路径与 webhook 维护，无法反映定时覆盖。
- 公开指标当前以 `search_documents` 计去重仓库数、以固定 `0.0` 返回压力值，违反 `public-metrics-api` 的 REQ-PUBLIC-METRICS-002/003。
- `PATCH /api/admin/jobs/sync/runtime-config` 在 PostgreSQL 路由中缺失，任务中心的“订阅同步设置”保存路径不完整。

## 验证命令

- `cargo test --locked --bin octo-rill postgres_tasks`
- `TEST_PG_TASKS_URL=… cargo test --locked --bin octo-rill postgres_tasks -- --ignored`
- `bash scripts/pg_seed_suite.sh`（治理池与账本套件 `pg_seed_admin_governance_test.py` 待新增）
- `cd web && bun run lint && bun run build`
- `bun --no-install "$LOOMHELM_TOOLKIT_ROOT/skills/bin/spec_contract_check.ts" --path docs/specs/repo-refresh-governance/SPEC.md`（需先把 `LOOMHELM_TOOLKIT_ROOT` 指向 skill 工具根；本仓库不含该脚本）

## Remaining Gaps

- 账本写入、池派生读模型、页面语义切换、公开指标口径，以及 Dashboard 1–30 分钟自适应窗口与任务级新鲜度审计仍待实现；`/api/admin/users` 状态筛选与 `POST /api/me/resume` 的回滚语义缺口见覆盖表。
- 退役表的删除随 `sqlite-runtime-retirement` 的删除批次执行。
