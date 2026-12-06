# 演进记录（Release 日报内容格式 V2 与历史快照修复）

## 生命周期

- Lifecycle: active
- Created: 2026-04-16
- Last: 2026-09-08

## 内容合同边界

[Release 阅读内容与变更依据](../release-reading-content/SPEC.md) 收口正文选择、必要链接、无信息发布记录与处理状态；本主题继续维护日报格式、窗口与快照。下列 related links 输出和提示式兜底为历史行为，不再作为新增正文的目标要求。

## 变更记录

- 2026-04-16: 创建规格，冻结“移除概览/窗口、补社交摘要、支持历史内容刷新”的实现口径。
- 2026-04-19: 收紧 brief canonical Markdown 契约，新增结构校验 / deterministic fallback，并把 V2 正文层级漂移纳入历史刷新。
- 2026-05-10: 明确日报 release 要点默认简体中文倾向；AI 不可用或摘要不可解析时，deterministic fallback 改为中文提示式摘要，不直接复用原始 release notes bullet。
- 2026-07-19: 日报 release 要点复用 `release_smart` 的 valuable / compare fallback 语义，低信息 release 不再补伪摘要；历史 brief 可原位刷新去伪摘要。
- 2026-09-08: related links 改为 ` · ` 分隔的裸 GitHub URL；共享 Markdown 统一压缩 PR、Issue、commit、release、compare 与标准行号片段，既有 brief 无需迁移。
- 2026-12-06: 日报生成成为 PostgreSQL 原生引擎（`src/postgres_brief.rs`）：按 payload/快照/用户偏好解析自然日窗口，读 `repo_releases` 与 smart 投影，删写 `brief_release_memberships`，并把 content contract 抽成 `src/brief_content.rs` 供两侧共享；`## 获星与关注` 改为常驻并补空态。整篇润色进入 `brief_polishing` 全局 pipeline，`brief.refresh_content` / `brief.history_recompute` 成为 PG 执行器与调度 lane。见 [ADR 0029](../../adr/0029-postgres-native-daily-brief.md)。

## 变更记录（Change log）

- 2026-04-16: 创建规格，冻结“移除概览/窗口、补社交摘要、支持历史内容刷新”的实现口径。
- 2026-04-19: 收紧 brief canonical Markdown 契约，新增结构校验 / deterministic fallback，并把 V2 正文层级漂移纳入历史刷新。
- 2026-04-22: 同步 brief release 主链接 current truth；新生成内容默认输出 `/<owner>/<repo>/releases/tag/<tag>?from=briefs`，legacy query 链接继续兼容。
- 2026-07-19: 日报 release 要点改为复用 `release_smart` 的 valuable / compare fallback 事实链路；低信息 release 不再生成伪摘要，历史 brief refresh 继续原位修复。
- 2026-09-08: related links 改为 ` · ` 分隔的裸 GitHub URL；共享 Markdown 统一压缩 PR、Issue、commit、release、compare 与标准行号片段，既有 brief 无需迁移。
