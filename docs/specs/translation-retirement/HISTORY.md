# 翻译能力退役与二态阅读模型 主题历史

> 这里记录主题局部生命周期、替换、兼容性与必要背景；完整 ADR 取舍保留在 `docs/adr/`。单次任务流水账不放这里，规范正文仍以 `./SPEC.md` 为准。

## Lifecycle / Compatibility

- Lifecycle: active。
- 本主题取代翻译能力的长期合同，不取代润色内容语义或共享内容处理运行时。
- 阶段 A 是兼容退役，可回滚；阶段 B 是 forward-only 删除，不可回滚。

## Replacements / Background

- 2026-12-02：主人确认翻译在真实阅读路径中不再被使用，理解需求由润色覆盖；决定按阶段 A/B 退役 Release、公告与通知翻译，最终删除公开字段与历史数据。
- 整篇替代：`translation-worker-board` 由本主题接替；该主题只拥有翻译 worker board 与按用户翻译调度界面。
- 部分替代：
  - `global-translation-and-polish` 的 `REQ-GTP-LEGACY` 翻译保留义务与 `REQ-GTP-NAMING` 翻译命名义务。
  - `sqlite-runtime-retirement` 的 `REQ-RTR-008` 中按用户翻译表只读兼容义务。
  - `postgres-content-processing` 的公开翻译恢复要求。
  - `release-feed-smart-tabs` 的三 tabs 阅读模型。
  - `release-reading-content` 范围中的翻译内容选择。
  - `announcement-discussion-reading` 的公告翻译 lane。
  - `public-release-endpoints` 与 `api-keys` 中的 `translated` 字段、`content=translated` 与翻译端点承诺。
  - `translation-scheduler` 的翻译管理读面；共享调度器语义仍有效。
  - `release-translation-input-budget-runtime` 的翻译分块预算；`ai_model_context_limit` 作为共享运行参数保留。
  - `admin-job-detail-observability` 中的翻译批次详情。
- 词表变化：翻译标为退役能力，新增二态阅读模型，润色成为唯一中文阅读版本。决策背景见 [ADR 0027](../../adr/0027-retire-translation-capability.md)。

## Related Changes

- None. 阶段 A/B 的 PR、迁移版本与兼容窗口在此记录。

## References

- [SPEC.md](./SPEC.md)
- [IMPLEMENTATION.md](./IMPLEMENTATION.md)
- [ADR 0027](../../adr/0027-retire-translation-capability.md)
