# OctoRill

本词表统一 OctoRill 的阅读内容、产品视图与观测口径，区分读者需要理解的变化、支撑变化的事实与运行统计。

## Language

### 阅读内容

**原文（Original）**：发布者提供的标题与正文，是读者核对完整发布内容的阅读版本。
_Avoid_: 润色来源区、实现依据

**翻译（Translation）**：已退役的忠实中文阅读版本能力；不再生成、展示或构成阅读模式。
_Avoid_: 中文全文、翻译 lane（现行能力）

**润色（Polished reading）**：基于可核实事实组织的中文阅读版本，是产品唯一的中文阅读版本，帮助读者直接理解实际变化、影响、使用条件与必要操作。
_Avoid_: 智能摘要、原文美化、取证报告

**二态阅读模型（Two-lane reading model）**：Release 与公告只提供**原文**和**润色**两个阅读版本的模型。
_Avoid_: 三态、翻译/润色切换

**润色占位（Polish pending placeholder）**：**润色**求值期间的等待面板，只表达“正在生成”，面板本身不承载任何阅读内容，也不是任何阅读版本；详情与公告详情用它替换标题与正文，feed 卡片只替换 lane 内容。
_Avoid_: 加载中的原文、伪润色、空状态

**自动补救（Auto remediation）**：页面在**润色**结果缺失或可重试失败时自行发起的求值，无需读者操作。
_Avoid_: 自动重试（与**手动重试**混淆）

**手动重试（Manual retry）**：读者在**润色**错误态主动点击发起的求值。
_Avoid_: 重新生成（不区分触发方）

**变更要点（Change point）**：说明具体变化的可读事实；版本号、发布发生本身与贡献归属不构成变更要点。
_Avoid_: 发布通知、作者 / PR 流水账

**变更依据（Change evidence）**：支撑变更要点的发布说明、提交说明或代码差异等事实材料。
_Avoid_: 润色正文、实现依据

**核验材料（Verification material）**：用于核对发布制品或构建身份、通常无需逐字阅读的机器材料，例如构建指纹与制品清单。
_Avoid_: 内部维护、来源区

**无有效变更信息（Insufficient change information）**：已核查的发布说明与可用差异仍不足以形成变更要点的内容结论，不等于没有代码改动，也不等于处理尚未完成或失败。
_Avoid_: 尚未生成、润色失败、没有变化

**最简发布记录（Minimal release record）**：仅保留仓库、版本与必要元信息的发布条目，表达该版本已经发布，不包含变更要点。
_Avoid_: 折叠内容、伪摘要

**日报（Daily brief）**：按用户时区回顾一个本地自然日内项目发布与实际社交反馈的阅读视图。
_Avoid_: 完整时间线、变更审计报告

### 产品视图与观测

**性能监控看板（Monitoring dashboard）**：面向 OctoRill 运维与性能排查的运行时趋势视图，用于观察请求、资源竞争、任务积压和上游调用的变化。
_Avoid_: 管理仪表盘、公开指标 API

**管理仪表盘（Admin dashboard）**：面向管理员的业务运行总览，展示用户规模、活跃、任务状态与业务结果等统计。
_Avoid_: 性能监控看板

**计划任务（Plan task）**：入队方式（`AdminJobTaskLane`）为 `Scheduled`（由调度器按固定间隔或时间槽入队）的任务类型统称，代码中保留该值作为稳定标识符（列表筛选用 `task_group=scheduled`）。其中一部分类型也允许管理员在任务中心手动触发，参数范围由该类型的声明决定。
_Avoid_: 定时任务（仅指按时间触发的子集，不能覆盖可手动触发的类型）

**消费组（Consumer group）**：任务消费的划分单位：同一个消费组内，每种任务类型都由同一条消费循环处理，因此一个组的长任务不会阻塞其他组领取任务。它与既有的 `task_group` 列表筛选维度、以及阅读模式都是不同维度；按消费组筛选只是它的用途之一。
_Avoid_: lane（已指阅读模式与入队方式）、队列（指待办本身）

**队列采样（Queue sample）**：某一采样时刻按**消费组**与队列来源记录的一组队列深度数值，是队列深度历史的唯一来源；它记录采样那一刻的结果，与打开页面时即时读取的队列深度不同源，最多相差一个采样间隔。
_Avoid_: 快照（已指 SQLite 快照）、历史数据、时序指标

**任务工厂（Task factory）**：把目标状态编排成任务包的组件。它决定一次派发覆盖哪些工作，因此任务包的成员不必等于上一次派发的任务包，可以增减。
_Avoid_: 重试器、失败重跑

**任务包（Task package）**：任务工厂一次编排产出、按目标状态派发的任务集合。
_Avoid_: 批次（易与持久化的内容批次混淆）

**会话（LLM session）**：任务内部与模型的一次连续交互。任务在开始时向 LLM 调度器申请会话，会话期间固定调度器给出的模型，不再更换；失败后是否重试、是否开启新会话，由该任务决定。
_Avoid_: 调用（调用是会话内的一次请求）、LLM 队列

**LLM 调度器（LLM scheduler）**：为任务申请到的会话给出模型，并按模型与并行会话数执行限流；它不持有等待派发的会话，也不代替任务决定是否重试。
_Avoid_: LLM 队列、模型队列

**公开治理指标（Public governance metrics）**：可向匿名客户端公开的仓库刷新治理汇总，包含去重仓库数、系统压力和刷新新鲜度。
_Avoid_: 性能指标、Prometheus 指标

### 活动图与预览

**活动图（Activity grid）**：以时间格表达采集记录或 LLM 调用发生的管理端视图，格子的颜色表达该时间片的结果分布。
_Avoid_: 热力图、监控图表

**格子（Activity cell）**：活动图中表达一个时间片或模型行与时间片交叉处结果的最小单元，是预览与激活动作的唯一锚点。
_Avoid_: 区块、点位、小方块

**浮窗预览（Hover preview）**：指针悬停在格子上时显示该格简要信息的临时浮层，指针离开活动图即自行消失。
_Avoid_: 提示框、弹窗、详情面板

**固定预览（Pinned preview）**：由点击或键盘激活固定在指定格子上的预览，在关闭、按 Esc 或点到外部之前不因指针离开而消失；指针进入其他格子时临时跟随，离开活动图后回到被固定的格子。
_Avoid_: 常驻弹窗、选中浮层

### 运行时与持久化

**活路径（Live path）**：从程序入口可达、生产实际执行的代码与模块。
_Avoid_: 主路径、当前代码

**退役运行时（Retired runtime）**：不再参与生产执行的旧运行时代码与其迁移资产，只保留历史价值。
_Avoid_: legacy 代码、老代码、旧逻辑

**旧事实（Legacy evidence）**：切换前留下的只读历史数据行，可被读取与展示来源，但不再接受新写入。
_Avoid_: legacy、旧数据、历史数据（未说明只读性）

**SQLite 快照（SQLite snapshot）**：一次性迁移输入与回滚产物，只读，不属于退役运行时。
_Avoid_: 旧库、备份库

### 发布与交付

**Release target（发布目标）**：owner 在单一字段中选择的发布意图，例如 `patch`、`minor`、`major` 或显式版本；不是 PR label。
_Avoid_: release label、bump label

**Trusted baseline（可信基线）**：发布策略认可的最高已发布 final 版本，用于解析下一个 canonical version。
_Avoid_: Cargo 版本、VERSION 当前值

**Canonical version（规范版本）**：由 release target 与 trusted baseline 解析出的完整版本，是 release identity 的数字部分。
_Avoid_: 目标版本、下一个版本

**Reservation（预留）**：在产生不可逆副作用前记录的发布身份声明，用于并发冲突与恢复。
_Avoid_: 锁、草稿 Release

**Version-only PR（仅版本 PR）**：只修改 `VERSION`、用于锁定 release identity 的 PR。
_Avoid_: 发布 PR、release branch

**Release identity（发布身份）**：canonical version、merge SHA、reservation 与 artifact digest 的组合。
_Avoid_: tag、版本号

**Release unit（发布单元）**：从上一个已发布 final source 到本次 merge 的变更范围。
_Avoid_: 发布批次、queue

**Artifact digest（制品摘要）**：构建产物不可变的内容摘要，用于 Deploy 与恢复复用同一产物。
_Avoid_: image tag、构建号

**Released（已发布）**：Release 记录与 artifact 已发布，但尚未确认部署。
_Avoid_: 已上线、已部署

**Deployed（已部署）**：owner 确认同一 artifact 已到达目标环境；本合同中为 owner attestation。
_Avoid_: 发布成功、Release 完成

**Recovery（恢复）**：对同一 release identity 的失败步骤重试，不重新计算版本或创建 successor。
_Avoid_: 重发、补发新版本

**Compatibility assessment（兼容性评估）**：对 public API 与 persistent state 的版本影响分类；是独立记录，不是 release target 或 gate。
_Avoid_: 版本选择、release label
