# 翻译能力退役与二态阅读模型 实现状态

> 当前有效规范仍以 `./SPEC.md` 为准；这里记录实现覆盖、交付进度与 rollout 相关事实，避免这些细节散落到 PR / Git 历史里。

## Current Status

- Implementation: 阶段 A 已交付；阶段 B 进行中
- Lifecycle: active
- Catalog note: 阶段 A 停止生成、隐藏阅读 lane、旧端点 `410`；阶段 B 不可逆删除，按切片推进

## Implementation Coverage

| Requirement | Surface | Current state |
| --- | --- | --- |
| `REQ-TR-001` | feed、Release 详情、公告详情、公开 Release 与侧栏 Release 详情 lane | 阶段 A 已交付：只保留 `原文 / 润色`；持久化 `translated` 收敛到 `smart`/`original` |
| `REQ-TR-002` | sync 预热、前台请求、重试、调度准入、任务目录 | 阶段 A 已交付：旧端点与翻译 kind `410`；sync/worker/retry/resolve 不再创建翻译工作；共享 worker 跳过 `pipeline='translation'`；`*_smart` 走润色执行；任务目录中的翻译专属类型待阶段 B 按 `REQ-TR-010` 移除 |
| `REQ-TR-003` | feed、详情、公开 Release、hydration、旧端点 | 阶段 A 已交付：`translated` 恒为 `null`；`content=translated` 返回空翻译；翻译旧端点 `410`；搜索 `translated` 命中回落原文 lane |
| `REQ-TR-004` | `migrations_pg/` forward migration、一次性导出、搜索投影清理 | 阶段 B 进行中（迁移未开始）；删除范围为混合表内的翻译行，保留 smart 工作/请求/尝试/审计；包含 `announcement_summary` 与 legacy `llm_calls` 翻译审计 |
| `REQ-TR-005` | `/admin/jobs`、AI records、公开仓库管理、运行参数 | 阶段 A 已交付，阶段 B 进行中：旧翻译调度路由已删除；后端 admin 翻译读端点、任务目录翻译类型、隐藏 worker board 组件仍待 B 切片删除；润色与共享运行时设置保留 |
| `REQ-TR-006` | 搜索投影与索引、通知翻译 API 与任务 | 阶段 A 部分完成：通知翻译 kind 与旧端点已 `410`；搜索 `translated` lane 已回落原文，翻译搜索文档清理仍待阶段 B |
| `REQ-TR-007` | 润色内容回归、日报回归、公告二态 | 阶段 A 保持：润色/日报路径未改语义；测试与 Storybook 已收敛 |
| `REQ-TR-008` | 两阶段发布、访问日志检查、删除授权 | 阶段 A 已交付；阶段 B 仍需访问日志检查与主人授权 |
| `REQ-TR-009` | 词表、ADR 0027、相关 spec、公开文档与 API Key 文档 | 阶段 A 已交付：词表/ADR/spec 已同步；公开文档与 API Key 页面标记翻译为退役 |
| `REQ-TR-010` | 源码/类型/任务目录/测试/数据库残留检查 | 阶段 B 进行中（残留门禁未开始）；阶段 A 允许清单已记录，阶段 B 的残留门禁与类型/测试删除待执行 |

## Verification Commands

- `python3 bin/spec_contract_check.py --path docs/specs/translation-retirement/SPEC.md`
- `cargo test --locked --all-features`
- `bash scripts/check-rust-source-quality.sh`
- `cd web && bun x tsc -b && bun run lint && bun run test:storybook`
- 阶段 B 前补充：混合行数据库夹具迁移测试、一次性导出检查、残留 grep 允许清单。

## Stage-A Grep Allowlist

以下位置仍保留翻译命名的历史代码、兼容字段或退役测试；阶段 B 删除：

- `src/translation_retirement.rs`：阶段 A gate 与 retired kind 判定。
- `src/postgres_translate.rs`：旧翻译端点、worker、admission gate 与退役测试。
- `src/postgres_server.rs`：通用请求 gate、legacy retry/resolve gate、`translated: null` 兼容。
- `src/postgres_dashboard.rs`、`src/postgres_repo_releases.rs`：历史 `translated` 读取代码与兼容隐藏。
- `src/postgres_content.rs`：共享 worker 的 `pipeline <> 'translation'` 退役过滤。
- `src/translation_admin_types.rs`、`src/translation_error.rs`、`src/translation_runtime.rs`、`src/translation_types.rs`：共享或历史翻译命名模块。
- `src/api.rs`、`src/translations.rs`、`src/content_processing.rs`、`src/sync.rs`、`src/search.rs`、`src/postgres_content_overlay.rs`：历史翻译生成/读取、搜索 lane 与共享内容处理兼容命名。
- `src/admin_job_groups.rs`、`src/postgres_admin_jobs.rs`、`src/postgres_scheduler.rs`、`src/postgres_repo_release_worker.rs`、`src/jobs.rs`：翻译任务类型/分组、任务目录投影、调度 lane 与 sync admission 命名。
- `scripts/pg_seed_*_test.py`、`scripts/pg_seed_suite.sh`：已退役翻译 HTTP suite 与兼容断言。
- `web/e2e/*`、`web/src/**/*.stories.tsx`：阶段 A 的退役测试与历史 fixture。
- `web/src/feed/laneOptions.ts`、`web/src/sidebar/ReleaseDetailCard.tsx`、`web/src/dashboard/AnnouncementDetailPage.tsx`、`web/src/pages/Dashboard.tsx`：持久化 lane 收敛与 `useAutoTranslate` 兼容代码。
- `web/src/api.ts`、`web/src/feed/FeedItemCard.tsx`、`web/src/feed/useAutoTranslate.tsx`、`web/src/pages/PublicReleasePage.tsx`、`web/src/admin/*`：翻译类型、lane 读取、自动翻译与任务目录 UI 兼容。
- `migrations_pg/` 与 `docs/`：历史 schema、spec、ADR 与公开文档说明。

## Rollout Facts

- 阶段 A：停止翻译写入、隐藏阅读 lane、`translated` 恒为 `null`、`content=translated` 为空、翻译旧端点 `410`。阶段 A 可独立回滚。
- 阶段 B：删除字段、端点、任务类型与历史数据；forward-only，不可回滚；执行前必须取得主人对生产数据的明确授权。
- 删除前一次性导出必须留在仓库外，不提交；阶段 B 后翻译成本与尝试审计不再可查。
- 共享内容运行时、worker 并发设置与 `ai_model_context_limit` 保留，因为润色仍在用。

## Remaining Gaps

- 阶段 B 执行顺序：
  1. 管理端与任务目录残留：后端 `/admin/jobs/translations/*`、隐藏 scheduler/worker board、翻译任务类型；保留并重映射 `polish.backfill`。
  2. 公开 wire 与搜索：`translated` 字段、`content=translated`、翻译 kind、搜索 `translated` lane、TypeScript 生成类型。
  3. 数据迁移：混合表按行删除 `pipeline='translation'` 与退役 kind，保留 smart 工作/请求/尝试/审计；一次性导出留在仓库外；需主人对生产数据的明确授权。
  4. 文档与残留门禁：API Key/公开 Release 文档、spec catalog、阶段 B allowlist、grep/types 门禁。
- 翻译搜索文档与索引清理未完成；`translated` 命中已在阶段 A 回落原文 lane。
- 阶段 B 的迁移、数据删除与公开 API breaking change 未开始。
- 阶段 A 的视觉证据与残留门禁仍需补齐。

## Related Changes

- PR #443: `feat(content): retire translation and keep polished reading`

## References

- [SPEC.md](./SPEC.md)
- [HISTORY.md](./HISTORY.md)
- [ADR 0027](../../adr/0027-retire-translation-capability.md)
