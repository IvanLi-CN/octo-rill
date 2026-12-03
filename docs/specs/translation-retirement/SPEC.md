# 翻译能力退役与二态阅读模型

> 本文件是该主题的持久需求契约。当前实现事实在 `IMPLEMENTATION.md`；生命周期与变更引用在 `HISTORY.md`。
> 本主题拥有翻译能力的退役边界；润色的内容语义仍由 [`../release-reading-content/SPEC.md`](../release-reading-content/SPEC.md) 拥有，共享内容处理运行时仍由 [`../global-translation-and-polish/SPEC.md`](../global-translation-and-polish/SPEC.md) 与 [`../postgres-content-processing/SPEC.md`](../postgres-content-processing/SPEC.md) 拥有。

## Context and Scope

- Context: OctoRill 当前对 Release 与公告提供 `原文 / 翻译 / 润色` 三态阅读；翻译与润色共用全局内容处理管道。翻译不再被主人使用，理解和扫读需求已由润色覆盖，继续生成翻译会消耗模型调用、增加时延与维护面。
- Decision: 退役 Release、公告与通知的翻译能力，保留润色；阅读模型收敛为 `原文 / 润色` 二态。退役分两阶段：阶段 A 停止写入并下线行为，阶段 B 删除公开字段、端点与历史数据。
- In scope: 阅读界面、生成与调度准入、公开与内部 API、搜索投影、通知翻译、管理端、数据库迁移、词表、ADR 与相关文档。
- Out of scope: 润色内容规则本身、共享调度器与 worker 并发设置、日报生成窗口与格式、原文内容、多语言产品设置、内部 `translation*` 共享符号的重命名。

## Terms and Interfaces

- **翻译（Translation）**：已退役的忠实中文阅读版本能力；不再生成、展示，也不构成当前阅读模式。
- **润色（Polished reading）**：基于可核实事实组织的中文阅读版本，是产品唯一的中文阅读版本。
- **二态阅读模型（Two-lane reading model）**：Release 与公告只提供**原文**和**润色**两个阅读版本的模型。
- **阶段 A（Compatibility retirement）**：停止翻译写入、隐藏翻译入口、保留 wire 形状但返回空或 `410` 的兼容阶段。
- **阶段 B（Destructive retirement）**：删除翻译字段、端点、任务类型与历史数据的不可逆阶段。
- **翻译专属路径**：只服务翻译生成、读取、管理或搜索投影的代码、表、任务与端点。
- **共享内容运行时**：同时调度润色与（退役前）翻译的全局工作、尝试、结果与 worker 基础设施。
- Interface: 阅读 lane 控件、`/api/feed`、Release 与公告详情、公开 Release API、`/api/translate/*` 请求接口、管理端任务与 AI records、搜索投影、PostgreSQL schema。

## Requirements

### REQ-TR-001 阅读面二态

- Release feed 卡片、Release 详情、公告卡片、公告详情与公开 Release 页面 MUST 只提供 `原文 / 润色` 两个阅读版本。
- 默认阅读版本 MUST 为润色；原文 MUST 始终通过一次可见操作可达，并在润色缺失、失败或不兼容时作为回退。
- 上述界面 MUST NOT 出现翻译选项、翻译触发、翻译加载态、翻译错误态、重试翻译或“翻译不可用”空态。
- 面向用户的文案 MUST NOT 把翻译描述为可用能力；文档可以说明该能力已退役。
- Inputs: 现有 Reading lane 状态、Release/公告内容与润色投影。
- Outputs: 二态 lane 控件与正文状态机；不存在翻译相关交互。

### REQ-TR-002 停止翻译生成与准入

- 从阶段 A 起，同步预热、前台请求、自动轮询、手动重试、通知适配器与调度器 MUST NOT 创建新的翻译工作项、翻译请求、翻译批次或翻译 provider 调用。
- 阶段 A MUST 停止自动创建翻译专属任务类型；阶段 B MUST 从任务目录与管理触发中移除这些类型。通用内容请求接口 MUST 对翻译 kind 返回稳定的退役响应，对润色 kind 保持原行为。
- 翻译专属端点 MUST NOT 再创建或重试翻译工作；阶段 A 返回 `410 Gone`，阶段 B 删除路由。
- 共享内容运行时 MUST 继续服务润色与日报；翻译停止 MUST NOT 降低润色吞吐、破坏 lease 恢复或改变润色结果契约。
- Inputs: release sync、feed 可见窗口、手动请求、通知翻译请求、调度任务。
- Outputs: 零翻译工作与零翻译模型调用；润色工作正常创建与完成。

### REQ-TR-003 公开读 API 分阶段收敛

- 阶段 A：`/api/feed`、Release 详情、公告详情、公开 Release 列表与详情中的 `translated` 成员 MAY 保留，但 MUST 恒为 `null`。
- 阶段 A：公开 hydration 的 `content=translated` MUST 返回空翻译内容；`content=all` MUST 只包含原文与润色；搜索响应 MUST NOT 返回 `matched_lane=translated`。
- 阶段 A：仅服务翻译的旧端点 MUST 返回 `410 Gone` 与稳定错误码；通用 `/api/translate/*` 请求接口 MUST 保留并继续服务润色。
- 阶段 B：`translated` 成员、`content=translated`、仅翻译端点与仅翻译的 `lang` 语义 MUST 从实现与公开文档移除。
- 阶段 B 的 wire 变化 MUST 作为 breaking change 在公开文档与 API Key 文档中明确说明。
- Inputs: 公开与登录态读取请求、公开 hydration、搜索请求、通用内容请求。
- Outputs: 阶段 A 的可解析空语义；阶段 B 的无翻译字段与无翻译端点。

### REQ-TR-004 数据删除与旧事实废止

- 阶段 B MUST 使用 forward-only PostgreSQL 迁移删除共享内容表中 `pipeline='translation'` 的工作项、身份、成员、准入事件、尝试事件、LLM 调用、provider 准入、结果投影、当前投影、请求关联、翻译旧事实观察，以及成员全部属于翻译的批次与批次项。
- 阶段 B MUST 在混合遗留表中按行删除翻译记录：`translation_work_items`/`translation_requests` 中退役翻译 kind，关联的 `translation_attempt_events`/`translation_attempt_llm_calls`，以及成员全部属于翻译的 `translation_batches`/`translation_batch_items`。`release_smart`/`announcement_smart`/`notification_smart` 的工作、请求、尝试与审计 MUST 保留；只有确认无润色行且无存活读写方后，才 MAY 删除整表。
- 阶段 B MUST 删除 `ai_translations` 中翻译实体（`release_detail`、`announcement_summary`、`announcement_detail`、`notification` 及遗留 `release_summary`）的行，同时 MUST 保留 `release_smart`、`announcement_smart` 等润色行。
- 阶段 B MUST 删除 legacy `llm_calls` 中由翻译任务或 `translation_attempt_llm_calls` 关联的 prompt/成本审计行；润色与日报的 LLM 调用 MUST 保留。
- 阶段 B MUST 清除翻译搜索投影并重建索引；原文与润色搜索 MUST 保持可用。
- 阶段 B MUST 保留润色工作、润色结果投影、润色审计与非翻译 LLM 调用事实；删除条件 MUST NOT 以表名一刀切。
- 删除前 MUST 在仓库外生成一次性导出快照；该快照 MUST NOT 提交到仓库。阶段 B 完成后翻译业务与审计历史不再可查询。
- 本要求 MUST 显式废止 `REQ-GTP-LEGACY` 中翻译行只读保留的义务，以及 `REQ-RTR-008` 中按用户翻译表只读兼容的义务；润色行的保留义务继续有效。
- 删除迁移 MUST 幂等、前向修复，MUST NOT 修改已发布迁移。
- Inputs: 含翻译与润色混合行的 PostgreSQL 数据库、搜索投影、一次性导出。
- Outputs: 零翻译业务行；润色行完整保留；翻译历史不可查询且无只读假象接口。

### REQ-TR-005 管理端退役

- 管理端 MUST 移除翻译 worker board、翻译就绪/缺失计数、翻译任务类型、翻译 AI records 筛选与详情，以及只服务翻译的运行控件。
- 管理端 MUST NOT 展示翻译为可用能力，也 MUST NOT 提供翻译重试、重新生成或空占位控件。
- 共享内容调度器、worker 并发设置与 `ai_model_context_limit` 等同时服务润色的运行参数 MUST 保留；内部 `translation*` 命名 MAY 暂时保留。
- Inputs: `/admin/jobs`、AI records、公开仓库管理、运行参数设置。
- Outputs: 无翻译管理入口；润色与共享运行时管理面正常。

### REQ-TR-006 搜索与通知

- 搜索结果 MUST NOT 返回 `translated` lane；翻译搜索文档 MUST 被清除，索引 MUST 重建，原文与润色命中保持可用。
- 通知翻译端点、任务类型与数据 MUST 随翻译退役删除；收件箱 MUST 只读取通知原文与现有非翻译字段。
- 阶段 A 的通知翻译端点 MUST 返回 `410 Gone`；阶段 B MUST 删除路由。
- Inputs: 搜索查询、通知翻译请求、收件箱读取。
- Outputs: 无翻译搜索命中；无翻译通知写入或读取路径。

### REQ-TR-007 润色承载唯一中文入口

- 润色 MUST 保留破坏性变更、迁移步骤、安全公告、版本区别与必要操作等读者决策所需信息，MUST NOT 退化为薄摘要。
- 原文 MUST 始终一键可达；产品 MUST NOT 再承诺逐字对照的中文全文。
- [`../release-reading-content/SPEC.md`](../release-reading-content/SPEC.md) 的内容规则与日报消费 MUST 继续有效；日报 MUST NOT 读取翻译。
- 公告润色 MUST 支持同一二态阅读模型，并在缺少忠实全文翻译时仍能承载理解所需信息。
- Inputs: Release 原文、公告正文、受控差异依据、日报生成。
- Outputs: 可直接理解变化的润色内容；原文回退与日报无回归。

### REQ-TR-008 发布顺序、回滚与授权

- 阶段 A MUST 先于阶段 B 发布，且 MUST 可独立回滚；回滚后翻译历史数据仍完整，润色继续工作。
- 阶段 B MUST 为 forward-only、不可回滚，并在执行数据删除前取得主人对生产数据的明确授权。
- 阶段 A 与阶段 B 之间 MUST NOT 存在翻译与润色的长期双写。
- 进入阶段 B 前 MUST 检查阶段 A 的访问日志中是否仍有翻译专属端点调用；存在调用时 MUST 先告知主人再删除。
- Inputs: 发布顺序、访问日志、主人授权、数据库迁移。
- Outputs: 可回滚的兼容版本；经授权的不可逆删除。

### REQ-TR-009 词表、ADR 与文档

- `GLOSSARY.md` MUST 把翻译标为退役能力，新增二态阅读模型，并明确润色是唯一中文阅读版本。
- MUST 新增 ADR 记录不可逆删除、公开 API 破坏、废止翻译旧事实义务与放弃忠实全文翻译的取舍。
- MUST 更新相关 spec 与公开文档，使它们不再承诺翻译能力；至少覆盖 `global-translation-and-polish`、`sqlite-runtime-retirement`、`postgres-content-processing`、`release-feed-smart-tabs`、`release-reading-content`、`announcement-discussion-reading`、`public-release-endpoints`、`api-keys`、`translation-scheduler`、`translation-worker-board`、`release-translation-input-budget-runtime`、`command-palette-search`、`admin-job-detail-observability`。
- Spec catalog MUST 把整篇翻译主题标为 `superseded`，并在完全退役后将无后续合同的主题标为 `archived`。
- 公开文档 MUST 说明 breaking change、阶段 A 的兼容窗口与阶段 B 的删除范围。
- Inputs: 现有词表、spec catalog、公开文档、API Key 文档。
- Outputs: 无现行翻译承诺的文档体系；可追溯的退役决策。

### REQ-TR-010 无残留验收

- 阶段 B 完成后，活路径 MUST NOT 创建、读取或暴露翻译，唯一例外是迁移、退役墓碑、阶段 A 的 `410` 响应与历史文档。
- 阶段 B 的源码 grep MUST 只允许迁移、退役测试与文档命中翻译专属 kind、路由或字段；允许清单 MUST 记录在 `IMPLEMENTATION.md`。
- 阶段 B 的生成 TypeScript 类型 MUST NOT 包含 `translated` 字段或 `translated` lane 取值；任务目录 MUST NOT 包含翻译任务类型。
- 阶段 B 只覆盖退役翻译行为的测试 MUST 随实现删除；润色、日报、搜索原文/润色与公开 API 的测试 MUST 保留并通过。
- 阶段 B 的迁移夹具 MUST 验证翻译行归零、润色行完整、重复执行安全。
- Inputs: 源码、生成类型、任务目录、数据库夹具、API 快照。
- Outputs: 翻译无活路径残留；润色与日报无回归。

## Non-goals

- 不重定义润色内容规则；该合同仍由 `release-reading-content` 拥有。
- 不删除共享调度器、worker 运行时或本轮重命名内部 `translation*` 符号。
- 不移除原文、GitHub 外链或 Release 详情入口。
- 不引入多语言产品设置或新的翻译替代品。
- 不删除润色行、润色投影或非翻译审计。
- 不改变日报自然日窗口、生成时刻或格式。
- 不保留翻译成本审计、翻译尝试历史或翻译旧事实的只读查询。

## Verification

### VER-TR-001 阅读面二态

- Method: Storybook 与浏览器验收 Release 卡片、Release 详情、公告卡片、公告详情与公开 Release 页面。
- covers: `REQ-TR-001`
- Pass condition: 只出现原文/润色两个 lane；默认润色；原文一次操作可达；无翻译触发、加载、错误、重试或空态。

### VER-TR-002 停止翻译生成

- Method: 以模型调用 spy 运行 release sync、feed 可见窗口请求、手动重试、通知适配器与调度器。
- covers: `REQ-TR-002`
- Pass condition: 翻译工作项、请求、批次与 provider 调用均为零；润色工作正常创建与完成。

### VER-TR-003 公开 API 分阶段

- Method: 阶段 A 与阶段 B 的 HTTP contract 测试，覆盖 feed、详情、公开 Release、hydration、搜索与通用请求接口。
- covers: `REQ-TR-003`
- Pass condition: 阶段 A `translated` 恒为 `null`、`content=translated` 为空、旧端点 `410`；阶段 B 字段与端点不存在；润色请求行为不变。

### VER-TR-004 数据删除边界

- Method: 含翻译与润色混合行的 PostgreSQL 夹具执行阶段 B 迁移，并重复执行。
- covers: `REQ-TR-004`
- Pass condition: 翻译工作、投影、请求关联、遗留表内翻译行与搜索投影归零；润色行、润色工作/请求/尝试/审计完整；一次性导出存在且未入库；已发布迁移未修改。

### VER-TR-005 管理端退役

- Method: 管理端接口与页面验收，覆盖任务目录、worker board、公开仓库计数、AI records 与运行参数。
- covers: `REQ-TR-005`
- Pass condition: 无翻译任务类型、面板、计数、筛选、详情或重试入口；共享调度器与润色参数正常。

### VER-TR-006 搜索与通知

- Method: 搜索查询与通知接口验收，覆盖原文、润色与翻译历史投影。
- covers: `REQ-TR-006`
- Pass condition: 无 `matched_lane=translated`；翻译搜索文档已清除；通知翻译端点 `410` 或不存在；收件箱读取原文正常。

### VER-TR-007 润色唯一中文入口

- Method: 以包含破坏性变更、迁移步骤、安全公告与多版本区别的 Release/公告夹具验证润色与日报。
- covers: `REQ-TR-007`
- Pass condition: 必要信息完整保留；原文一键可达；日报不读取翻译且无回归。

### VER-TR-008 发布顺序与回滚

- Method: 阶段 A 回滚验收、阶段 B 授权检查与访问日志检查。
- covers: `REQ-TR-008`
- Pass condition: 阶段 A 可回滚且翻译历史完整；阶段 B 有明确授权记录；无翻译/润色双写；日志检查完成。

### VER-TR-009 文档与生命周期

- Method: `bin/spec_contract_check.py`、spec catalog 生命周期检查与 Markdown 链接检查。
- covers: `REQ-TR-009`
- Pass condition: 新 spec 结构通过；词表与 ADR 存在；相关文档无现行翻译承诺；catalog 无失效后继。

### VER-TR-010 无残留

- Method: 源码与生成类型 grep、任务目录快照、测试清单与数据库夹具。
- covers: `REQ-TR-010`
- Pass condition: 活路径翻译命中仅限允许清单；TS 类型与任务目录无翻译；润色、日报与公开 API 测试通过。

## Interfaces & Contracts

| Interface | Kind | Scope | Change | Contract | Owner | Consumers |
| --- | --- | --- | --- | --- | --- | --- |
| 阅读 lane 控件与正文状态机 | Web UI | external | Modify | 本文件 + `release-feed-smart-tabs` | frontend | readers |
| `/api/feed`、Release/公告详情、公开 Release API | HTTP API | external | Modify | 本文件 + `public-release-endpoints` | backend | web, public integrators |
| 通用内容请求与翻译旧端点 | HTTP API | external | Modify | 本文件 + `global-translation-and-polish` | backend | web, API-key callers |
| 管理任务、AI records 与公开仓库计数 | HTTP API + Admin UI | internal | Modify | 本文件 | backend | admin |
| 全局内容与遗留翻译表 | DB schema | internal | Modify | 本文件 + ADR 0027 | backend | scheduler, worker, admin read |
| 搜索投影与 lane 响应 | DB + HTTP API | internal | Modify | 本文件 + `command-palette-search` | backend | web |
| 词表、spec catalog 与公开文档 | Docs | internal | Modify | 本文件 | maintainers | maintainers, integrators |

## Related ADRs

- [ADR 0007: 全局翻译与润色工作模型](../../adr/0007-global-translation-and-polish-work-model.md)
- [ADR 0027: 退役翻译能力并保留润色阅读](../../adr/0027-retire-translation-capability.md)

## Visual Evidence

- None（需求阶段不产出视觉证据；阶段 A 的 UI 退役必须补齐 Storybook 与浏览器证据）

## References

- [IMPLEMENTATION.md](./IMPLEMENTATION.md)
- [HISTORY.md](./HISTORY.md)
- [Release 阅读内容与变更依据](../release-reading-content/SPEC.md)
- [全局翻译与润色工作模型](../global-translation-and-polish/SPEC.md)
- [PostgreSQL 全局内容处理运行时](../postgres-content-processing/SPEC.md)
- [公开仓库 Release 外链与 API](../public-release-endpoints/SPEC.md)
