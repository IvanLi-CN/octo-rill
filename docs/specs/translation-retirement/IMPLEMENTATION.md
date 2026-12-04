# 翻译能力退役与二态阅读模型 实现状态

> 当前有效规范仍以 `./SPEC.md` 为准；这里记录实现覆盖、交付进度与 rollout 相关事实，避免这些细节散落到 PR / Git 历史里。

## Current Status

- Implementation: 阶段 A 与阶段 B 的活跃路径、公开 wire、管理端、文档与迁移切片已交付；生产数据删除未执行
- Lifecycle: active
- Catalog note: `translation-worker-board` 标为 `superseded`（后继为本主题）；`release-translation-input-budget-runtime` 由本主题接替，标为 `superseded`；`translation-scheduler` 保留共享调度、尝试审计与采集记录合同
- Data note: `0026_retire_translation` 已编入启动迁移，但 migrator 在检测到翻译行且未设置 `OCTORILL_RETIRE_TRANSLATION_DATA=1` 时会 fail closed；必须先完成访问日志检查、仓库外一次性导出并取得主人授权，再设置该变量重启执行。生产库删除、导出与访问日志检查均未在本 PR 执行

## Implementation Coverage

| Requirement | Surface | Current state |
| --- | --- | --- |
| `REQ-TR-001` | feed、Release 详情、公告详情、公开 Release 与侧栏 Release 详情 lane | 阶段 B 已交付：只保留 `原文 / 润色`；无翻译选项、触发、加载、错误或空态；持久化 `translated` 值收敛为 `smart`/`original` |
| `REQ-TR-002` | sync 预热、前台请求、重试、调度准入、任务目录 | 阶段 B 已交付：翻译任务类型从任务目录与管理触发移除（共享润色执行器标识 `translation.generate` 例外，仅执行润色）；仅翻译旧端点删除；通用内容接口只接受 `release_smart`、`announcement_smart`、`notification_smart`；`polish.backfill` 已从 `translation` 组重映射到 `operations` 组；共享 worker 只执行润色与日报 |
| `REQ-TR-003` | feed、详情、公开 Release、hydration、旧端点、搜索 | 阶段 B 已交付：`translated` 成员、`content=translated`、仅翻译旧端点与仅翻译 `lang` 语义已从实现和公开文档移除；旧端点返回 `404`；搜索不再返回 `translated` lane；API Key 与公开 Release 文档声明 breaking change |
| `REQ-TR-004` | `migrations_pg/` forward migration、一次性导出、搜索投影清理 | 迁移已实现：按行删除 `pipeline='translation'` 与退役翻译 kind，保留 `*_smart` 工作/请求/尝试/审计；混合行夹具覆盖翻译归零、润色完整与重复执行安全。生产删除由 `OCTORILL_RETIRE_TRANSLATION_DATA=1` 显式放行；导出与访问日志检查未执行，等待主人授权 |
| `REQ-TR-005` | `/admin/jobs`、AI records、公开仓库管理、运行参数 | 阶段 B 已交付：翻译 worker board、翻译就绪/缺失计数、翻译任务类型、翻译 AI records 筛选与详情、`/api/admin/jobs/translations/*` 读写端点已删除；共享调度器、worker 并发与 `ai_model_context_limit` 保留；润色任务在任务中心按 `operations` 分组展示 |
| `REQ-TR-006` | 搜索投影与索引、通知翻译 API 与任务 | 阶段 B 已交付：通知翻译端点、任务类型与写入路径已删除；搜索不再匹配翻译文本或返回 `translated` lane；迁移清除翻译搜索文档并重建索引，原文与润色命中保持可用 |
| `REQ-TR-007` | 润色内容回归、日报回归、公告二态 | 阶段 B 保持：润色/日报路径未改语义；公告与 Release 仍以润色承载唯一中文阅读版本，原文一键可达 |
| `REQ-TR-008` | 两阶段发布、访问日志检查、删除授权 | 阶段 A 已交付且可回滚；阶段 B 为 forward-only。启动 migrator 在 pending `0026` 且存在翻译行时 fail closed，只有设置 `OCTORILL_RETIRE_TRANSLATION_DATA=1` 才执行生产删除；访问日志检查、导出与主人授权尚未执行 |
| `REQ-TR-009` | 词表、ADR 0027、相关 spec、公开文档与 API Key 文档 | 阶段 B 已交付：词表与 ADR 保持退役口径；API Key / 公开 Release 文档删除阶段 A 兼容承诺并声明破坏性变更；spec catalog 把无后续合同的翻译主题标为 `archived` |
| `REQ-TR-010` | 源码/类型/任务目录/测试/数据库残留检查 | 阶段 B 已交付：生成 TypeScript 类型与任务目录不含 `translated` 字段、lane 或翻译执行任务类型；共享润色执行器标识 `translation.generate` 仅作为允许的运行时命名保留；活路径残留仅限迁移、退役墓碑、退役测试与文档；允许清单与验证命令见下 |

## Verification Commands

- `python3 bin/spec_contract_check.py --path docs/specs/translation-retirement/SPEC.md`
- `bash scripts/check-spec-lifecycle.sh`
- `cargo test --locked --all-features`
- `bash scripts/check-rust-source-quality.sh`
- `cd web && bun x tsc -b && bun run lint && bun run test:storybook`
- `DATABASE_URL=<admin-postgres-url> python3 scripts/pg_translation_retirement_test.py`：运行阶段 B 的混合行迁移夹具，覆盖翻译行归零、`*_smart` 行完整与重复执行安全。
- 残留门禁（活路径命中仅允许迁移、退役墓碑、退役测试与文档）：

```bash
rg -n 'translated|content=translated|translation_retired|/admin/jobs/translations|translate\.(release|notification)' \
  src web/src migrations_pg scripts docs-site/docs
rg -n '"translated"|matched_lane' web/src src
```

## Stage-B Grep Allowlist

阶段 B 完成后，以下位置允许保留翻译命名或历史文本：

- `migrations_pg/0026_*`：阶段 B 的 forward-only 删除与搜索投影清理；已发布迁移不修改。
- `src/postgres_database_migrations.rs` 与 `scripts/pg_seed_*_test.py` 中的迁移版本 pin 与混合行夹具：只验证删除边界、幂等与润色保留。
- 退役墓碑与退役测试：验证旧端点 `404`、`content=translated` 被拒绝、翻译 kind 被拒绝、管理端条目不存在；不得保留固定翻译可用行为的测试。
- 共享内容运行时保留的内部 `translation*` 命名（`REQ-TR-005` 允许，只服务润色）：表 `translation_work_items`、`translation_requests`、`translation_attempt_events`、`translation_attempt_llm_calls`、`translation_batches`、`translation_batch_items`；设置键 `translation_general_worker_concurrency`、`translation_dedicated_worker_concurrency`；模块 `translation_error`、`translation_types`、`translation_admin_types`、`translation_runtime`；执行器 `translation.generate`。这些命名不再出现在任务目录、公开 wire 或管理翻译入口。
- 文档：`docs/specs/translation-retirement/**`、`docs/GLOSSARY.md`、`docs/adr/0027-retire-translation-capability.md`、`docs/specs/README.md`、已归档或已取代的翻译主题目录、`docs-site/docs/api-key.md`、`docs-site/docs/public-releases.md`。

离线 SQLite 导入与回归层（`src/translations.rs`、`src/api.rs`、`src/jobs.rs`、`src/search_index.rs`、`src/database_migrations.rs`、`src/online_migrations.rs` 等）不在活路径上；若本 PR 未同步删除其中翻译命名，属于 `sqlite-runtime-retirement` 的剩余缺口，不计入本主题允许清单，残留门禁按活路径执行。`src/content_processing.rs` 是共享活路径模块，`src/postgres_content.rs` 与 `src/postgres_content_overlay.rs` 依赖其 prompt、输出契约和协议常量；不得按离线 SQLite 层删除。

## Rollout Facts

- 阶段 A：停止翻译写入、隐藏阅读 lane、`translated` 恒为 `null`、`content=translated` 为空、翻译旧端点 `410`。阶段 A 可独立回滚。
- 阶段 B：删除字段、端点、任务类型与历史数据；forward-only，不可回滚。公开 wire 的 breaking change 已在本分支文档声明。
- 阶段 B 的数据库迁移为幂等、前向修复；生产执行前必须完成访问日志检查、仓库外一次性导出快照，并取得主人对生产数据的明确授权，然后设置 `OCTORILL_RETIRE_TRANSLATION_DATA=1` 并重启。
- 共享内容运行时、worker 并发设置与 `ai_model_context_limit` 保留，因为润色仍在用。

## Remaining Gaps

- 生产数据删除未执行：启动迁移受 `OCTORILL_RETIRE_TRANSLATION_DATA` 门禁保护；不运行生产库删除、不生成仓库内快照；执行需主人显式授权。
- 阶段 B 前的访问日志检查仍需主人侧证据；若仍有翻译专属端点调用，删除前必须先行告知。
- 离线 SQLite 导入/回归层的翻译命名若未随本 PR 删除，由 `sqlite-runtime-retirement` 跟踪清理，避免未来全新导入重新制造翻译行。
- 阶段 B 迁移后的搜索索引重建验收需在隔离 PostgreSQL 18 上按 `VER-TR-004`/`VER-TR-006` 运行。

## Related Changes

- PR #443: `feat(content): retire translation and keep polished reading`（阶段 A）
- 阶段 B：PR #448，删除公开翻译 wire、端点、管理面、任务类型与搜索 lane，并实现 forward-only 删除迁移

## References

- [SPEC.md](./SPEC.md)
- [HISTORY.md](./HISTORY.md)
- [ADR 0027](../../adr/0027-retire-translation-capability.md)
