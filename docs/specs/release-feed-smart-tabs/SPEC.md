# Release Feed 三 Tabs 与润色版本变化卡片

> 翻译能力已退役：三 tabs 阅读模型由 [翻译能力退役与二态阅读模型](../translation-retirement/SPEC.md) 取代为 `原文 / 润色` 二态；本文件中所有翻译 tab、翻译触发、翻译加载/错误/重试状态与三态 selector 描述均由该主题取代，`REQ-SMART-READING`/`VER-SMART-READING` 已收敛为二态；润色卡片交互与二态内容状态机要求继续有效。

Release 正文价值、变更依据、来源链接与机器材料边界由 [Release 阅读内容与变更依据](../release-reading-content/SPEC.md) 统一维护。本主题继续维护阅读模式与卡片交互；无正文的紧凑条目不等于把已有变化藏入折叠区，历史交付不代表 global 内容链路已经满足领域规则。

## 背景 / 问题陈述

当前 Dashboard release feed 只有“原文 / 翻译”二选一，且中文内容本质上仍是直译，无法帮助用户快速理解“这个版本到底改了什么”。

对于大量 GitHub Release，正文可能为空、只有一句模板话术、或者只有链接；这类内容即使翻译出来，也不足以承担版本变化导读。我们需要把 feed 卡片升级为一个更适合快速浏览版本变化的阅读面：优先展示润色后的中文要点，必要时再按需分析 compare diff；若仍无法提炼出有效版本信息，则保留版本号与元信息的最简发布记录。

## 目标 / 非目标

### Goals

- Release feed 卡片改为 `原文 / 翻译 / 润色` 三 tabs。
- 顶部新增页面级默认显示模式控制器（原文 / 翻译 / 润色），用于决定当前 release feed 的全局默认阅读 lane，并持久化到浏览器。
- AI 可用时页面级默认显示模式优先为 `润色`；缺数据时进入可见区即自动生成。
- 新 release 在 sync 流程完成后，`润色` 需像 `翻译` 一样走后台预生成，优先命中缓存而不是等首次可见时才补算。
- `润色` 内容专门服务于“帮助快速理解版本变化”，按事实组织简洁正文或要点；标题已承载全部有效信息时可以省略正文，不为凑列表而重复内容。
- 润色工作流遵循：`正文有价值 -> 直接生成`，`正文无价值 -> 分析适合的 compare diff`，`仍无有效变更信息 -> 保留最简发布记录`。
- 新增独立的 `release_smart` 调度/缓存语义，与现有 release 翻译缓存隔离。
- 卡片内 lane selector 改为 icon-only，但保留 tooltip 与可访问标签。
- 当 `润色` 正在生成或已排队但尚无内容时，卡片 `润色` lane 内容区显示**润色占位**，不回退原文；`原文` lane 不受影响，始终可立即阅读。加载反馈仍通过对应 option 的呼吸态表达。
- 错误态表面的出现与消失按表面各自规定：任何**润色**求值一旦发起（手动 `重试润色` 或自动补救），详情、公告详情与 feed 卡片都必须换成**润色占位**；求值结束后再按终态结算。
- Release detail 弹窗补齐 `原文 / 润色` 二态阅读模式，打开时默认选中 `润色`，并复用 `release_smart/feed_card` 缓存与请求链路。
- 为 UI 改动保留稳定的 Storybook 场景、视觉证据和回归测试。

### Non-goals

- 不为历史全量 release 做 smart 预热。
- 不重构 `ai_translations` 的全局唯一键结构。
- 不持久化完整 raw compare diff。

## 范围（Scope）

### In scope

- Dashboard release card header tabs 与卡片正文状态机。
- Dashboard 顶部页面级 lane selector、`localStorage` 持久化与“立即切全页”切换语义。
- `release_smart` 的请求校验、缓存映射、批处理解析与 `/api/feed` smart lane。
- release body -> diff fallback -> insufficient 紧凑条目的 LLM 工作流。
- compare diff 的按需精简 payload builder。
- 翻译 / 润色 lane 的原文回退展示与 option 呼吸态。
- 无正文的最简发布记录样式。
- Release detail 弹窗的 `原文 / 润色` 二态 segmented control、默认 `润色` 状态、smart 缺失按需生成与润色占位 / 原文状态行。
- 本地 SQLite 运行时稳定性修复，避免 smart/translation 后台任务把桌面预览拖进 `database is locked` 自锁状态。
- Storybook 状态覆盖、Playwright 回归、spec visual evidence。

### Out of scope

- 历史 release 数据回填任务。
- 后台数据模型新增新的 terminal status 列举。
- 原始 GitHub diff 存档与下载能力。

## 接口契约（Interfaces & Contracts）

### `/api/feed` release item 扩展

- 现有 `translated` lane 按 [翻译能力退役与二态阅读模型](../translation-retirement/SPEC.md) 分阶段退役：阶段 A 恒为 `null`，阶段 B 删除；本文件不再把 translated 作为兼容目标。
- 新增 `smart` lane：
  - `status` 允许 `ready | missing | disabled | error | insufficient`
  - `title` 为可选中文标题；为空时前端回退原始 title
  - `summary` 为可读的 Markdown 正文或要点，不作为日报反向解析事实的唯一结构
- `auto_translate` 用于前端决定是否自动排队/保留旧结果。

### 润色/生成请求语义

- 新 kind：`release_smart`
- 遗留请求 variant 为 `feed_card`，entity_type 为 `release_smart`；global Release 阅读使用 `smart_public`（公开原文）或 `smart_authorized`（授权差异）变体，不能把两者与遗留缓存、响应映射混作同一合同。
- global Release smart 当前声明的 target slots 为 `title_zh` + `summary_md`，实际响应与持久化映射必须遵循全局输出合同；下文 body-first JSON 描述遗留推理语义，不能通过额外返回未声明的 `valuable` 字段就认为 global 已具备相同能力。

### `/api/releases/{id}/detail` release detail 扩展

- 现有 `translated` 字段按 [翻译能力退役与二态阅读模型](../translation-retirement/SPEC.md) 分阶段退役：阶段 A 恒为 `null`，阶段 B 删除。
- 新增 additive 字段 `smart`，结构与 `/api/feed` 的 smart lane 语义一致：
  - `status` 允许 `ready | missing | disabled | error | insufficient`
  - `title` 为可选中文标题；为空时前端回退原始 release 标题
  - `summary` 为可读 Markdown 正文或要点；缺失或生成中时详情弹窗继续展示原文正文
  - `auto_translate` 继续用于判断是否允许自动补算或重试
- 详情弹窗的 smart cache 判定使用 `release_smart/feed_card` source hash，不新增 entity_type、kind 或数据库迁移。

### Smart terminal mapping（遗留适配）

- 底层继续使用 `missing` terminal state 表示“无有效版本信息”。
- `error_text` 使用稳定 reason code：`no_valuable_version_info`。
- `/api/feed` 把 `missing + no_valuable_version_info` 暴露为 `smart.status = insufficient`。

## 润色工作流

### 1. Body-first

- 输入：repo、release 标题/标签、规范化后的 release body。
- LLM 输出固定 JSON：

```json
{
  "valuable": true,
  "title_zh": "...",
  "summary_bullets": ["...", "..."]
}
```

- 目标：判断正文是否足以支撑“快速理解版本变化”的中文要点卡片。
- 若正文只有模板、链接、空话或无实际改动说明，则返回 `valuable=false`。

### 2. Diff fallback

- 仅在正文被判定为 `valuable=false` 时触发。
- compare base 必须适合该 Release 的发布系列、通道与提交关系，不得机械采用同仓库按发布时间相邻的 tag；没有合适且可用的比较范围时，不推断变化，也不把拉取失败判成 `insufficient`。
- 程序生成精简 diff payload，包含：
  - compare range
  - commits subject 摘要
  - changed files 概览
  - 受限 patch excerpts
- 默认跳过 binary / lockfile / minified / generated 噪声文件。
- GitHub OAuth 登录默认申请 `public_repo`；对于历史旧 token 触发的 public compare scope 错误，后端需先回退匿名 compare 再决定终态，避免把可恢复的公共仓库错误直接暴露成失败卡片。
- 若 GitHub compare 拉取失败（鉴权 / 限流 / 网络 / 404），smart lane 进入 `error`，允许重试。

### 3. 最简发布记录

- 当 body 与 diff 都无法提供有价值的版本变化说明时：
  - smart lane 状态变为 `insufficient`
  - 卡片保留版本号与元信息的紧凑条目，不创建隐藏可读内容的折叠区
  - 不再渲染正文区与 tabs
  - 保留 repo / version / 时间 / GitHub 跳转
  - 若该卡片已有 reaction 数据，底部 reaction footer 仍保留

## 前端行为规格

- 顶部新增页面级默认显示模式控制器，仅作用于 `全部` / `Releases` 两个含 release feed 的顶层 tab。
- 页面级默认显示模式持久化到 `localStorage`：`octo-rill.dashboard.releaseDefaultLane`；默认值为 `润色`，AI disabled 或 lane 不可用时按既有保护回退到 `原文`。
- 页面级控制器切换时，当前已渲染的 release 卡片立即切到新 lane；切换后用户仍可通过单卡 selector 临时覆盖。
- 页面级控制器切换到 `翻译` / `润色` 时，需要沿用单卡 selector 的按需生成语义：对当前 feed 中仍为 `missing` 的卡片立即触发对应请求，避免整页切换后长期停留在原文回退态。
- 卡片内 selector 改为 icon-only；hover / focus 只通过产品内 tooltip 与 `aria-label` 暴露 `原文 / 翻译 / 润色`，触发器不能同时携带浏览器原生 `title`。
- 润色 / 翻译 lane 缺数据但仍会自动生成时，正文区继续显示原文；正在加载的 lane 只在 selector option 上显示呼吸态。
- sync 新写入的 release：后台同时预热 `翻译` 与 `润色` 两条 lane；smart 预热除了本次新增 release，还要补覆盖当前 feed 最近一屏的未完成 smart 卡片，避免老数据长期停留在 missing。
- subscription sync 的 smart 预热必须使用“本次新增 + 最近窗口”的并集；即使某个用户本轮没有新增命中的 release，也不能跳过其 recent smart preheat。
- 若 smart cache 命中的是可重试的瞬时错误（如 `runtime_lease_expired`、`database is locked`、历史旧 token 触发的 `repo scope required; re-login via GitHub OAuth`、上游聊天通道返回的 `AI returned 403 Forbidden: Chat upstream returned 403`、`error decoding response body`、AI/GitHub `error sending request for url`、`AI response missing content`、DNS/TLS/proxy/connection closed 这类传输失败或 `Chat upstream returned 500`），前端首屏预加载与后台预热都必须把它重新视作待生成，而不是把旧错误卡片直接钉死在界面上。
- Dashboard feed 对 `smart` lane 的 retryable `error` 采用“当前页面会话内一次性自动补救”语义：首屏加载、分页追加、feed 替换和 live update 合并后都会重扫当前已加载 release items，并按 `lane:item-key` 去重，只自动补救一次。
- `smart` lane 进入本页自动补救后，正文区改为居中的中性等待面与轻量 loading，文案统一为“刚发现这条结果还没准备好，正在自动重试，请稍候”；本次自动补救若仍返回 `error`，则立刻恢复现有 `润色失败` 错误块与 `重试润色` 按钮。
- 上游聊天通道 403 只在 release 翻译 / 润色链路中视为可恢复终态：feed/detail read model 可重新暴露为 `missing + auto_translate`，`retry.recent_failures` 可定时重排队；底层 AI 客户端单次调用仍快速失败，不扩大 403 的同请求重试预算。
- 当 `translation.scheduler.*` 或 `api.translate_*` 路径中的 LLM 调用返回 `AI response missing content` 时，共享 AI 客户端必须在**同一次请求内**把总尝试上限从 4 提升到 8；其他 source 与其他错误类型继续维持 4 次总尝试，不引入后台重排队。
- 若进程曾在 translation batch 建立后、真正执行前退出，导致遗留 `translation_batches.status=queued` 与 `translation_work_items.status=batched`，调度器下一次 tick 必须优先接手旧 batch 并继续执行，而不是让卡片长期停在 `润色中`。
- queued batch recovery 只能接手**已经陈旧的遗留 batch**；刚创建、尚未进入执行阶段的 fresh batch 不能被第二个 scheduler tick 抢占重放。
- 本地 SQLite 运行时必须允许 feed 首屏查询、心跳与可见区润色预加载并存；不能因为连接池过小而让润色预加载长时间饥饿，看起来像“没有自动生成”。
- 翻译 / 润色 tab 缺数据：用户首次切入该 tab 时，`missing` lane 仍允许按需补算；但若 lane 已明确是 `error + auto_translate=false`，tab 切换只能展示当前终态，不能偷偷再发一次无效重试请求。
- feed 卡片的 `润色` lane 内容区按以下顺序结算，命中即止：有可读润色内容（`ready` 的 reading 或 summary，或 `queued` / `running` / `deferred_provider` 下的既有 summary）时显示该内容；本地求值进行中（`isSmartGenerating`）或 read model 处于 `queued` / `running` / `deferred_provider` 且无可读内容时显示**润色占位**；`disabled` 显示润色不可用面板；`error` 且无求值在飞时显示 `润色失败` 错误块与 `重试润色`；其余状态（`missing`、`insufficient`、`not_applicable`、`cancelled`、`superseded` 等）回退原文。占位只替换 lane 内容，卡片标题与 `原文` lane 不受影响。
- feed 卡片 `重试润色` 双击只能产生一次有效请求；占位期间不渲染错误块与 action 按钮。
- 原文 tab 永远可立即阅读；若正文为空，仅显示无正文提示，不回退其它 lane 内容。
- 润色 ready 内容必须说明实际变化及必要条件，不得退化为原文直译；可读段落与列表都不应被消费者误判为缺失。
- Release detail 弹窗打开时默认选中 `润色`；当 smart ready 时显示润色标题和正文，当 smart missing 或可自动重试错误时触发 `/api/translate/results` 按需补算。
- 详情与公告详情的 `润色` lane 内容区（标题与正文）按以下顺序结算，命中即止：`smartResolving` 为真时整块替换为**润色占位**（即使 read model 已落 `error` 或 `ready`）；本地请求抛错时按 `润色失败` 错误块呈现，不论 read model 当前为何值；`incompatible` 仅详情弹窗显示格式不兼容错误块；read model 为 `error` 且本地未在求值时显示 `润色失败` 错误块与“查看原文”入口；有可读润色内容时显示润色内容；`queued` / `running` / `deferred_provider` / `blocked_config`（本地已结束等待）与 `missing` 显示原文，前者附带排队 / 处理中状态行、后者不附；其余状态（`ready` 但无可读内容、`not_applicable` / `cancelled` / `superseded`）经 `shouldFallbackToOriginal` 回退到 `原文` lane。`smartResolving` 期间、本地请求失败与错误终态都不在润色 lane 内显示原文。
- `disabled` 禁用润色入口；`insufficient` 与公告详情的 `incompatible` 沿用既有 `shouldFallbackToOriginal` 回退到 `原文` lane，不在润色 lane 内显示原文。
- 润色占位文案：feed 卡片自动补救为“刚发现这条结果还没准备好，正在自动重试，请稍候”；feed 卡片手动 `重试润色`、详情与公告详情（自动补救与手动重试）统一为“正在重新润色，请稍候”。
- Release detail 弹窗仍保留 `原文`、`润色` 两个明确入口；`GitHub` 与 `关闭` 动作保持在弹窗头部右侧，不被阅读模式切换遮挡。

## 验收标准（Acceptance Criteria）

- Given AI 可用且 release smart 结果缺失
  When 用户打开 release feed 且卡片进入可见区
  Then 页面级默认显示模式为 `润色`，卡片正文继续显示原文，`润色` option 显示呼吸态，并自动发起 `release_smart` 请求。

- Given 用户在 `全部` 或 `Releases` 顶部切换页面级默认显示模式
  When 用户选择 `原文` / `翻译` / `润色`
  Then 当前已渲染的 release 卡片会立即切换到对应 lane；若目标 lane 仍缺数据，则沿用单卡 selector 的按需生成逻辑，刷新页面后仍沿用同一默认值。

- Given sync 刚写入新的 release 且 AI 可用
  When 后台预热任务入队
  Then `翻译` 与 `润色` 两条 lane 都会按同一批 release ID 预生成；用户再次打开 feed 时优先命中 ready/terminal 缓存，而不是只预热翻译。

- Given smart lane 之前落过可重试的瞬时错误
  When 用户重新打开 feed 或再次触发 sync
  Then 系统会把该卡片重新纳入润色预热/预加载，而不是继续展示陈旧错误态。

- Given 当前页面已加载的 release smart lane 命中了 retryable `error`
  When Dashboard feed 完成首屏或分页合并后的自动补救扫描
  Then 本页会自动补救该 lane 一次，并在补救期间显示中性等待面，而不是继续展示 `润色失败` 终态。

- Given 当前页面已加载的 release smart lane 命中了 `error decoding response body` 这类传输/响应解码瞬时错误
  When Dashboard feed 完成自动补救扫描
  Then 前端按 retryable 错误处理并调用 `/api/translate/results` 补救一次，而不是要求用户手动点击 `重试润色`。

- Given 翻译或润色 lane 之前落过上游聊天通道 403
  When 用户重新打开 feed/detail 或 `retry.recent_failures` 定时任务运行
  Then 该 lane 会被重新纳入前台按需生成或后台重排队，页面不继续展示陈旧的 `上游模型拒绝请求` 终态。

- Given feed 首次加载完成且当前页里仍有 missing 的 smart 卡片
  When 页面进入空闲态
  Then 前端会主动 prime 最近一批 smart 请求，而不是必须等主人滚动到每张卡片才开始生成。

- Given 首屏同时出现多张待整理的 release 卡片
  When 页面完成 feed 请求并自动触发润色预加载
  Then 卡片会先进入呼吸态 / `润色中`，随后持续回填结果；运行时不能长期卡在“还没有润色版本变化摘要”但实际上没有继续生成。

- Given 详情弹窗或公告详情的 `润色` lane 处于 `error`
  When 用户点击 `重试润色`
  Then 正文区立即换成润色占位，不显示原文，也不再显示 `润色失败` 错误块；请求结束前占位持续存在。

- Given 详情弹窗或公告详情的润色请求已经发起
  When 卡片级自动补救在此期间把同一条 lane 推到 `error`
  Then 正文区仍然保持润色占位，不因服务端错误终态把错误块顶回来。

- Given 详情弹窗或公告详情首次加载即以 `error + auto_translate=false` 返回
  When 用户打开弹窗
  Then 内容区显示 `润色失败` 错误块与“查看原文”入口，不在 `润色` lane 显示原文。

- Given 详情弹窗或公告详情首次加载即以可重试 `error` 返回
  When 自动补救随即发起
  Then 内容区直接显示**润色占位**，不在错误块与原文之间来回切换。

- Given 用户点击 `翻译` tab 且当前没有翻译结果
  When tab 切换完成
  Then 卡片正文区继续显示原文，`翻译` option 进入呼吸态，随后回填翻译结果。

- Given release 正文可直接说明版本变化
  When smart 生成完成
  Then 卡片展示简洁且有依据的中文正文或要点，不为补字数重复标题或版本，不拉 compare diff。

- Given release 正文没有有效内容，但 compare diff 能说明变化
  When smart 生成完成
  Then 卡片展示基于 diff digest 的中文要点。

- Given release 正文与 diff 都没有有效版本信息
  When smart 终态返回
  Then 卡片保留最简发布记录，不显示不存在的正文，也不创建内容折叠区。

- Given public release 之前因为旧 OAuth scope 落下 `repo scope required; re-login via GitHub OAuth` 错误
  When 用户重新打开 feed 或 sync 再次触发 smart 预热
  Then 系统会自动把它重新纳入生成，并优先尝试匿名 public compare，而不是继续展示旧错误卡片。

- Given 调度器曾在 batch 已入库、但实际执行前中断
  When 服务重启后下一个 translation scheduler tick 到来
  Then 旧的 queued batch 会被重新接手并继续执行，卡片不会永久停在 `润色中`。

- Given 一个 queued batch 刚被当前 worker 创建、但尚未进入执行阶段
  When 另一个 scheduler tick 紧接着运行
  Then 该 fresh queued batch 不会被当作遗留任务重复接手，避免同一批 work items 被并发重放。

- Given 某个翻译或润色 lane 已明确返回 `error + auto_translate=false`
  When 用户只是切换到对应 tab
  Then 前端不会把 tab 切换当成新的自动重试信号，也不会静默发出明知无效的请求。

- Given compare diff 拉取失败
  When smart 终态返回
  Then smart lane 为 `error`，而不是 `insufficient`。

- Given `release_smart` / `release_summary` / `release_detail` 的 translation 相关 LLM 调用连续收到 4 次 `200 + message.content=""`
  When 第 5-8 次中的任一次返回有效 `content`
  Then 同一次用户触发内的生成流程必须继续完成，不要求用户手动重试，也不引入后台重排队。

- Given translation 相关 LLM 调用连续收到 8 次 `200 + message.content=""`
  When 本次单请求内重试预算耗尽
  Then lane 仍按现有错误态收口，且 public error 语义不变。

- Given 用户在 `润色失败` 卡片上点击 `重试润色`
  When 本次 smart 终态实际返回 `insufficient`
  Then 卡片直接收敛为最简发布记录，不额外冒出全局 boot error。

- Given 用户在 `润色失败` 卡片上点击 `重试润色`
  When 请求仍在进行中，或请求已返回 `queued` / `running` 但尚无内容
  Then `润色` lane 内容区立即换成润色占位，不含原文，也不再显示 `润色失败` 错误块；双击只产生一次有效请求。

- Given feed 卡片处于 `queued` / `running` 且没有可读内容
  When 用户切回 `原文` tab
  Then 原文照常可读，占位只作用于 `润色` lane。

- Given 同一 release 同时存在历史 translated 缓存与当前 smart 结果
  When feed 刷新
  Then 翻译缓存按 [翻译能力退役与二态阅读模型](../translation-retirement/SPEC.md) 阶段 A 返回 `null`，不得覆盖或阻塞 smart 结果。

- Given Release detail 同时存在历史 translated 缓存与 smart 结果
  When 用户打开 Release 详情弹窗
  Then 弹窗默认选中 `润色` 并展示 smart 内容；切换 `原文` / `润色` 不会遮挡 GitHub 与关闭动作，历史 translated 缓存按阶段 A 返回 `null`。

- Given Release detail 的 smart 结果缺失
  When 弹窗默认进入 `润色`
  Then `润色` 选项显示生成中，本地求值期间内容区显示润色占位；本地已结束等待时，服务端排队 / 处理中显示原文与状态行，`missing` 只显示原文不附状态行。

## 非功能性要求 / 质量门槛

- Rust：补 smart prompt/parser/diff fallback/read-model 单测。
- Web：通过 `bun run build` 与 `bun run storybook:build`。
- E2E：扩展 `web/e2e/release-detail.spec.ts` 覆盖三 tabs 与 insufficient 卡片。
- UI-affecting 变更必须补 Storybook 稳定场景，并提供视觉证据。
- 本地开发运行时不得因为单进程内多个 SQLite pool 连接相互争抢写锁而频繁出现 `database is locked`；对桌面预览场景，SQLite 访问应串行化，保证 smart 生成与后台 worker 同时开启时页面仍可稳定打开。

## Requirements

- REQ-SMART-READING: `原文 / 润色` 二态必须保持各自含义；润色内容与消费必须满足 [统一阅读内容合同](../release-reading-content/SPEC.md)，仅对有价值机器材料提供内容折叠，不按测试 / CI 标签隐藏可读变化。
- REQ-SMART-INSUFFICIENT: body 与可用 diff 仍不足以说明变化时保留最简发布记录，不补伪摘要；处理尚未完成或失败不得映射为无有效变更信息。

## Verification

- VER-SMART-READING: covers: REQ-SMART-READING。以二态阅读场景验证原文仍可核对完整信息，润色直接呈现有效变化和必要条件，没有额外来源区，高价值内容不在折叠区。
- VER-SMART-INSUFFICIENT: covers: REQ-SMART-INSUFFICIENT。分别检查已核查但无信息、排队、compare 失败与有效段落，只有无信息结论进入最简发布记录，且不出现伪摘要或内容折叠。

## Related ADRs

None

## Visual Evidence

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish PageDefaultLaneSwitching`
  state: `page-default-lane-switching`
  evidence_note: 验证顶部页面级默认显示模式切换器采用图标+文本，切到 `翻译` 后当前 release feed 立即统一切换，同时卡片内 selector 已收敛为 icon-only。

  ![页面级默认显示模式切换](./assets/release-page-default-lane-switching.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish Evidence/Desktop Dark Lane Selector`
  state: `desktop-dark-page-lane-selector-polish`
  evidence_note: 验证暗色桌面下页面级阅读模式切换器与管理员入口同高、同基线、低阴影，控件不再在顶部控制带里显得漂浮或抢焦点。

  ![暗色桌面阅读模式控件](./assets/dashboard-lane-selector-dark.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish Evidence/Tablet Header Inline`
  state: `tablet-page-lane-selector-alignment`
  evidence_note: 验证窄平板控制带中页面级阅读模式切换器与管理员入口保持同高、同基线，并与 tabs 控制带维持稳定间距。

  ![窄平板阅读模式控件对齐](./assets/dashboard-lane-selector-tablet.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartReadyBody`
  state: `smart-ready-body`
  evidence_note: 验证默认落在“润色” tab，且正文可直接生成版本变化要点而非直译。

  ![润色（正文直出）](./assets/release-smart-ready-body-focused.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartReadyBody`
  state: `release-card-lane-tooltip`
  evidence_note: 验证卡片内 icon-only selector 的 `润色` hover 只显示产品内 tooltip，且 `原文 / 翻译 / 润色` 触发器不再携带浏览器原生 `title`。

  ![Release 卡片 lane tooltip](./assets/release-card-lane-tooltip.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartReadyDiff`
  state: `smart-ready-diff`
  evidence_note: 验证 release body 无价值时，润色回退到 diff digest，并输出适合快速理解版本变化的中文要点。

  ![润色（diff 回退）](./assets/release-smart-ready-diff-focused.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartLoading`
  state: `smart-loading`
  evidence_note: 验证润色 lane 缺数据时正文继续显示原文，同时仅通过 selector option 的呼吸态表达加载状态，不再把正文区替换成空白加载面板；求值进行中的 `润色` lane 现改为润色占位，该截图仅记录占位引入前的形态。

  ![润色加载时保留原文](./assets/release-smart-loading-original-fallback.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartRetryActionLoading`
  state: `smart-retry-action-loading`
  evidence_note: 验证错误态卡片点击“重试润色”后按钮的旋转 loading 与请求期间禁用；本页现已在同一时刻换成润色占位，不再保留按钮旋转态，该截图仅记录历史形态。

  ![重试润色按钮加载中](./assets/release-smart-retry-action-loading-focused.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartUpstreamRetrying`
  state: `smart-polish-pending`
  evidence_note: 验证 retryable `润色失败` 在本页自动补救期间改为居中的润色占位（`润色结果准备中` + “刚发现这条结果还没准备好，正在自动重试，请稍候”），不再显示红色错误块、详情 disclosure 或手动重试按钮。该截图早于占位组件共享化，视觉与语义未变，`state` 标识随之收敛为 `smart-polish-pending`。

  ![润色自动补救等待态](./assets/release-smart-auto-retry-pending.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartInsufficient`
  state: `smart-insufficient`
  evidence_note: 验证 body 与 diff 都没有有效版本信息时，卡片保留无正文的最简发布记录，不再渲染 tabs 与正文区。

  ![最简发布记录](./assets/release-smart-insufficient-focused.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish ReleaseDetailSmartDefaultReady`
  state: `release-detail-smart-default-ready`
  evidence_note: 验证 Release 详情弹窗默认选中 `润色`，并优先展示 `release_smart/feed_card` 缓存，同时保留 GitHub 与关闭动作。

  ![Release 详情默认润色](./assets/release-detail-smart-default-ready.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish ReleaseDetailSmartLoadingOriginalFallback`
  state: `release-detail-smart-loading-original-fallback`
  evidence_note: 验证 Release 详情弹窗在服务端已排队 / 处理中、本地未在求值时显示 `润色中…`，正文保留原始 release notes 并附状态行；本地求值（含首次自动补救）期间按行为规格改显示**润色占位**，不再回退原文。

  ![Release 详情润色生成中保留原文](./assets/release-detail-smart-loading-original-fallback.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartFailureToastLocateCard`
  state: `smart-failure-toast-with-retry-and-locate`
  target_program: `mock-only`
  capture_scope: `element`
  viewport_strategy: `storybook-viewport`
  margin_policy: `require_margin`
  evidence_surface: `component`
  evidence_binding_sha: `118fdfe`
  evidence_note: 验证同一卡片润色失败 toast 同时提供“重试润色”和“定位到卡片”，重复失败仍只保留一条提示。

  ![润色失败 toast 操作](./assets/release-smart-failure-toast.png)

- source_type: `ui_demo`
  story_id_or_title: `ui_demo: ./demo/focus/repo/octo-demo/release-lab?demo=dashboard-repo-publish SmartFailureToastLocateCard`
  state: `smart-failure-card-with-local-retry`
  target_program: `mock-only`
  capture_scope: `element`
  viewport_strategy: `storybook-viewport`
  margin_policy: `require_margin`
  evidence_surface: `component`
  evidence_binding_sha: `118fdfe`
  evidence_note: 验证失败卡片自身仍保留“重试润色”，toast 的重试入口与卡片 lane 复用同一请求语义。

  ![润色失败卡片重试](./assets/release-smart-failure-card.png)
