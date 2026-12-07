# ADR 0030: Release 阅读内容只保留 V2，退役旧形态摘要变体

## Status

Accepted

## Context

Release 阅读内容有两代产物，共用一个 `polishing` pipeline、按 `variant` 区分：

- **V2 阅读变体**：`smart_public`（公开读者）与 `smart_authorized`（已授权读者），payload 带结构化 `reading`（`outcome`、`changes[]`、`machine_materials`、`evidence`）。
- **旧形态摘要变体**：`smart`，payload 只有 `title_zh` 与 `summary_md`（Markdown 列表），没有 `reading`。

退役之前，`smart` 仍在被**新增**，不是历史残留：`admit_release_polish` 无条件把它放进变体表（`vec!["smart"]`），只在原文陈述变化时才追加两个阅读变体；原文不陈述变化的 Release 因此只剩 `smart`。读侧同样依赖它：`ReleaseAudience::polishing_variants()` 对已授权读者返回 `[smart_authorized, smart]`，公告读取也把 `smart` 列在 `feed_card` 之后。

而规格对它的定性是"legacy"：`postgres-content-processing/SPEC.md` 只允许公开读取不依赖它，没有让任何读取路径依赖它成为契约；`release-reading-content` 要求日报消费结构化变更事实，而不是从 Markdown 段落是否带列表前缀推断摘要。两头的结果是：同一行数据在 feed 里被当作内容显示，在日报里被标成"阅读内容格式不兼容"，而运行时还在为每一条 Release 生产这份 legacy 产物。

可选路径：继续保留 `smart` 作为旧读者回退；解析旧 Markdown 当要点；或让 Release 阅读只保留 V2，并把"无有效变更信息"的表达交给发布文本的同一判据。

## Decision

- **Release 阅读内容只保留 V2。** 运行时 MUST NOT 再写 `smart` 变体：`admit_release_polish` 只为陈述了变化的原文投递两个阅读变体；worker 的领取谓词本身拒绝该变体（claim、租约恢复与配置解锁三处共用同一谓词），recovery loop 每一轮再把仍未终态的 `smart` 工作置为 `superseded`。两层都不依赖某次 admission 的批次范围，因此部署前遗留的行与任何绕过 producer 写入的行都不可能再生产摘要投影。
- **读侧只认 V2 变体。** 受众变体集合收敛为各自的阅读变体（`smart_public` / `smart_authorized`），不再回退到 `smart`；日报、feed 与 Release 详情因此消费同一份结构化事实。
- **"无有效变更信息"由发布文本判定，不由缺失的产物推断。** 原文未陈述变化的 Release 没有任何阅读产物；消费端用流水线自己的判据（`published_release_states_a_change`，admission 的 `actionable` 就是它）得出"无有效变更信息"，输出最简发布记录（无子要点、无处理标签）。原文陈述了变化但结果不可消费时才保留「阅读内容格式不兼容」。
- **历史数据保留为惰性数据。** 已存在的 `smart` 工作项与投影不删除、不改写：没有任何读路径再解析该变体，因此它们不可读但仍是审计事实。数据退役（压缩或删除）是独立步骤，需要单独的迁移与导出前提，本决定不包含它。
- **公告是明确的例外。** `announcement` 的 `smart` 是其当前唯一润色产物（读路径按 `feed_card` → `smart` 解析，而运行时不投递 `feed_card`），退役它必须先有公告侧的 V2 产物。在补上之前，公告继续保留 `smart` 的写入与读取；本决定只覆盖 `release`。

## Consequences

- 陈述了变化的 Release：每轮由 3 次 provider 调用（`smart` + 两个阅读变体）降为 2 次。
- 未陈述变化的 Release：不再产生任何 V1 产物，也不再为其花费调用；日报对它输出最简发布记录而不是处理标签。
- 已授权读者不再读到 cutover 之前的旧摘要；对没有当前阅读结果的 Release，各读面一致地表达"没有当前阅读"，而不是悄悄回退到历史行。
- `polish.backfill` 的候选规则仍以"存在 `smart` 行且缺少 `smart_public`"标记历史 backlog，因此退役不改变它的入口；被置为 `superseded` 的 `smart` 行仍能被该标记识别，增量扫描的行为不变。
- 规格需要同步修订：`postgres-content-processing` 增加"运行时 MUST NOT 写 legacy `smart` 变体（release）"，`announcement-discussion-reading` 把 `smart` 的可用资源收敛为 `announcement`。
- 数据库仍持有历史 `smart` 行与投影，占用不随时间增长；任何读取路径都不会再放大它们。

## Alternatives Rejected

- **保留 `smart` 作为已授权读者的回退**：等于继续新增 V1 产物，与"只支持 V2"直接冲突；回退还会掩盖"这条 Release 没有当前阅读结果"这一事实。
- **解析旧 Markdown 列表当要点**：规格禁止仅凭段落是否带列表前缀判断摘要存在，也禁止把非变化内容（发布模板、版本复述）当变化要点。
- **让未陈述变化的 Release 也投递阅读变体并返回 `insufficient`**：多花一次 provider 调用，而"无有效变更信息"的判据在本地已由 admission 使用，无需模型参与。
- **删除历史 `smart` 行与投影**：数据退役需要单独导出、校验与授权前提，与"停止新增"是两件事。
- **同时退役公告的 `smart`**：公告当前没有 V2 产物可替代，退役它会直接让公告阅读面失去内容；必须先补公告的产物再做。
