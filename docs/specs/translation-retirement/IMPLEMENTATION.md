# 翻译能力退役与二态阅读模型 实现状态

> 当前有效规范仍以 `./SPEC.md` 为准；这里记录实现覆盖、交付进度与 rollout 相关事实，避免这些细节散落到 PR / Git 历史里。

## Current Status

- Implementation: 未开始（需求与替代合同已定，代码、迁移与数据未动）
- Lifecycle: active
- Catalog note: 阶段 A 兼容下线；阶段 B 不可逆删除

## Implementation Coverage

| Requirement | Planned surface | Current state |
| --- | --- | --- |
| `REQ-TR-001` | `web/src/feed/FeedItemCard.tsx`、Release/公告详情、公开 Release 页面 | 未开始 |
| `REQ-TR-002` | sync 预热、feed 请求、重试、调度准入、任务目录 | 未开始 |
| `REQ-TR-003` | `/api/feed`、详情、公开 Release、hydration、搜索与通用请求接口 | 未开始 |
| `REQ-TR-004` | `migrations_pg/` forward migration、一次性导出、搜索投影清理 | 未开始 |
| `REQ-TR-005` | `/admin/jobs`、AI records、公开仓库管理、运行参数 | 未开始 |
| `REQ-TR-006` | 搜索投影与索引、通知翻译 API 与任务 | 未开始 |
| `REQ-TR-007` | 润色内容回归、日报回归、公告二态 | 未开始 |
| `REQ-TR-008` | 两阶段发布、访问日志检查、删除授权 | 未开始 |
| `REQ-TR-009` | `GLOSSARY.md`、ADR 0027、相关 spec 与公开文档 | 需求合同已落；相关文档待阶段 A 同步 |
| `REQ-TR-010` | 源码/类型/任务目录/测试/数据库残留检查 | 未开始 |

## Verification Commands

- 当前可运行：`python3 bin/spec_contract_check.py --path docs/specs/translation-retirement/SPEC.md`
- 阶段 A 前补充：前端 lane 交互证据、API contract 测试、翻译工作零创建的 spy 测试。
- 阶段 B 前补充：混合行数据库夹具的迁移测试、一次性导出检查、残留 grep 允许清单。

## Rollout Facts

- 阶段 A：停止翻译写入、隐藏 UI、`translated` 恒为 `null`、`content=translated` 为空、翻译旧端点 `410`、文档标记 deprecated。阶段 A 必须可独立回滚。
- 阶段 B：删除字段、端点、任务类型与历史数据；forward-only，不可回滚；执行前必须取得主人对生产数据的明确授权。
- 删除前一次性导出必须留在仓库外，不提交；阶段 B 后翻译成本与尝试审计不再可查。
- 共享内容运行时、worker 并发设置与 `ai_model_context_limit` 保留，因为润色仍在用。

## Remaining Gaps

- 阶段 A 的全部代码与文档变更未开始。
- 阶段 B 的迁移、数据删除与公开 API breaking change 未开始。
- 相关 spec 的翻译合同尚未逐篇同步；具体清单见 `SPEC.md` 的 `REQ-TR-009`。
- 视觉证据、API contract 测试与迁移夹具待阶段 A/B 实现时补齐。

## Related Changes

- None

## References

- [SPEC.md](./SPEC.md)
- [HISTORY.md](./HISTORY.md)
- [ADR 0027](../../adr/0027-retire-translation-capability.md)
