# 管理员任务中心的队列深度历史

本主题给任务中心顶部的队列深度补上时间维度：按消费组与队列来源每分钟记录一次队列采样，并把顶部视图改成固定的六格网格，每格保留当前五段数字与图例，并新增历史填充折线。上游决定见 [ADR 0032](../../adr/0032-admin-job-queue-depth-history.md)。

本主题不修改 [admin-job-consumer-groups](../admin-job-consumer-groups/SPEC.md) 定义的消费组、队列来源与 `GET /api/admin/jobs/overview` 契约；它只新增采样存储、历史读取接口与顶部呈现。

## 术语边界

- **队列采样**（本主题）：某一采样时刻按消费组与队列来源记录的一组队列深度数值，存储于 `queue_depth_samples`。见 [GLOSSARY 队列采样](../../../GLOSSARY.md)。
- **即时队列深度**：`GET /api/admin/jobs/overview` 打开页面时现算的那份数字。它与队列采样不同源，最多相差一个采样间隔；任何界面都必须让使用者看出这一点，不得把即时值写成采样点。
- **合计**：全部消费组折叠成的一行。它是唯一的聚合行，键为 `total`，由服务端写入采样表，不由客户端求和。

## 背景 / 问题陈述

- `overview` 是即时聚合：打开页面才计算，进程内没有历史，因此只能看到“现在堵成什么样”，看不出“在恶化还是在消化”。
- 顶部视图是单列清单（合计行 + 五个消费组逐行），每次要点分段下钻都得先扫一遍文字，无法形成稳定的位置记忆。
- 既有的 `octorill_queue_depth{executor}` 指标维度是执行器、采集默认关闭，无法回答“哪个消费组在涨”。

## 目标 / 非目标

### Goals

- 记录每分钟一次的队列采样，保留七天，并在任务中心按消费组展示历史曲线。
- 顶部改为固定网格：第一格合计，其余按消费组声明顺序排列；每个消费组在自己的格子里位置固定。
- 历史与即时值在界面上明确区分来源。

### Non-goals

- 不做时间点下钻（点曲线上某一刻跳到“那个时刻的任务列表”）：列表只有即时状态口径，引入历史状态口径是另一个主题。
- 不改消费组声明、队列来源集合与 `overview` 的响应结构。
- 不把采样写成 Prometheus 指标，也不要求开启 metrics listener。
- 不新增可配置的采样间隔或保留期。

## 范围（Scope）

### In scope

- 迁移：`migrations_pg/0034_queue_depth_samples.sql`。
- 后端：`src/postgres_queue_history.rs`（采样、保留期清理、历史读取）、`src/postgres_admin_jobs.rs`（队列视图字段对同 crate 可见）、`src/admin_job_groups.rs`（新增合计行声明）、`src/postgres_server.rs`（路由与采样循环装配）。
- 前端：`web/src/admin/queueDepthModel.ts`（分段与折叠口径）、`web/src/admin/JobQueueOverview.tsx`（六格网格、共享游标与折线）、`web/src/admin/JobQueuePanel.tsx`（历史请求、窗口状态与共享游标）、`web/src/api.ts`。
- 演示与证据：demo fixtures/transport、Storybook story、Playwright 用例。

### Out of scope

- 其他管理页面（仪表盘、LLM 调度页）的历史图表。
- 采样数据的导出、归档与跨部署汇总。

## 需求（Requirements）

### MUST

- REQ-QH-001：采样由运行时自己写入，每分钟一次；间隔与保留期都是概念本身的属性，不读取任何设置。
- REQ-QH-002：采样按 `(bucket_start, consumer_group)` 幂等写入；同一分钟被重复采样不产生重复点。
- REQ-QH-003：某一消费组的任一来源查询失败时，该组这一次不写入采样；不得以部分和或 0 代替。合计行只要存在可读的组就写入。
- REQ-QH-004：来源未报告的分段（`awaiting_plan` / `awaiting_session` / `blocked`）在采样中保持 `null`，读取端不得把 `null` 解释为 0，也不得为它画零值曲线。
- REQ-QH-005：采样与清理失败只记录日志并继续，不得影响任务领取、执行或 `overview` 的响应。
- REQ-QH-006：`GET /api/admin/jobs/queue-history` 只接受 `window=24h|7d`，其他取值按未知窗口失败关闭（400），不得静默退回默认窗口。
- REQ-QH-007：合计行是服务端写入的采样，而不是客户端对消费组求和；任一组 `failed_24h` 未知时合计的该字段为 `null`。
- REQ-QH-008：任务中心顶部必须以固定网格呈现：第一格为合计，其余按 `admin_job_groups.rs` 的消费组声明顺序；每个格子保留当前五段数字与图例；图例数字即分段的下钻入口。
- REQ-QH-009：界面上必须同时呈现即时分段与历史曲线，并说明两者不同源、最多相差一个采样间隔。
- REQ-QH-011：同一面板内的所有历史曲线必须共用一条纵向游标；光标位置按各图自身的采样点解析，不得用跨组的扁平索引定位。详情浮层只出现在指针所在的那张图——六张同时展开会遮住曲线，且指针离开后必须全部清空。
- REQ-QH-012：任一消费组不可读时，合计行的工作分段记为未知；一组都不可读时该时间片不写入任何行。
- REQ-QH-010：切换 24 小时 / 7 天窗口只重新请求历史，不重新请求即时队列深度。

### SHOULD

- 每格默认折叠来源明细，展开后显示各来源的计数。
- 历史不可用与“尚无采样”使用不同文案。

## 接口契约（Interfaces & Contracts）

### `GET /api/admin/jobs/queue-history`（新增）

查询参数 `window`：`24h`（默认）或 `7d`。未知取值返回 `400 {"code": "unknown_window"}`。

```json
{
  "window": "24h",
  "bucket_seconds": 60,
  "generated_at": "2026-12-12T09:07:42Z",
  "samples": [
    {
      "bucket_start": "2026-12-12T09:07:00Z",
      "consumer_group": "polish",
      "awaiting_plan": null,
      "queued": 3,
      "running": 1,
      "awaiting_session": 2,
      "blocked": 1,
      "failed_24h": 0,
      "oldest_wait_seconds": 320
    }
  ]
}
```

- `samples` 按 `bucket_start` 升序；同一样本时刻的多个消费组相邻。
- `consumer_group` 取值是消费组 key 或 `total`（合计行）。
- `bucket_seconds` 是该窗口实际提供的步长：`24h` 为 60 秒（与写入节奏一致），`7d` 为 300 秒。客户端不得自行推断或插值。
- `7d` 由服务端按 5 分钟折叠：每个桶取该区间内最后一条样本。七天按分钟是每组 10080 点，没有图表能画，也不该让一次请求下载；折叠只减点，不改语义。落在区间内的未知值仍为 `null`，不补 0。

### 数据与存储（internal / 新增）

- `public.queue_depth_samples(bucket_start, consumer_group, awaiting_plan, queued, running, awaiting_session, blocked, failed_24h, oldest_wait_seconds, sampled_at)`，主键 `(bucket_start, consumer_group)`，索引支持按时间倒序读取与按时间删除。
- 保留期七天，由采样循环每小时顺带删除过期行。

## 观测呈现

- 网格在中等及以上宽度为三列两行；窄屏单列，顺序不变（合计在最前）。
- 每格自上而下：标题与徽标、即时五段数字与图例、历史填充折线（每段一条，不堆叠）。比例条已移除：历史图承担比例，图例承担数字与下钻。来源明细不在格内，见详情页。
- 分段颜色与任务中心既有状态色一致；历史曲线使用同一颜色族。

## 验收

每条验收标注证据级别：**unit** 为纯函数测试，**db** 为在一次性 PostgreSQL 上验证 SQL 语义，**e2e** 为浏览器驱动真实界面，**code** 为没有自动化用例、只由实现结构保证。本仓库没有管理端 HTTP 测试脚手架；接口的状态码映射是 handler 里一个 `else` 分支，因此 `unit` 条目不再另设 HTTP 用例，映射本身按 `code` 记账。

- VER-QH-CADENCE（unit）：间隔与保留期是常量，不读取任何设置；样本归属于其所在分钟（`bucket_start` 截断秒与纳秒），所以两个实例在同一分钟写入同一主键。
- VER-QH-SAMPLE（db）：采样循环每分钟写入一行每消费组；同一分钟重复采样后行数不增加，数值取最后一次。
- VER-QH-UNAVAILABLE（unit）：某来源不可用时该组当分钟无采样；其余组与合计行照常写入。
- VER-QH-NULLS（unit + e2e）：未接入分段的采样值为 `null`，前端图例显示“未接入”，曲线不出现该段；采样里出现 `null` 时该点留空，不落为 0。
- VER-QH-PRUNE（db）：保留期之外的行被删除，保留期之内的行不受影响。
- VER-QH-WINDOW（unit）：`24h` 解析为 60 秒桶、`7d` 为 300 秒桶，且响应体自带 `window` 与 `bucket_seconds`；未知窗口（`30d`、`1h`、空串、大小写不符）一律解析为 `None`，不退回默认窗口。
- VER-QH-WINDOW-STATUS（code）：上述 `None` 在 handler 里唯一对应 400 `unknown_window`。
- VER-QH-FOLD（db）：同一 `7d` 窗口内同一消费组同一 5 分钟区间的多条样本折叠为一条，取最后一条；未知分段折叠后仍为 `null`。
- VER-QH-TOTAL-UNKNOWN（unit）：任一消费组不可读时，合计行的工作分段记为未知；一组都不可读时该时间片不写入任何行，而不是写入零值合计。
- VER-QH-ISOLATION（code）：采样与清理失败只记日志并继续（`queue depth sample write failed; continuing` / `prune failed; continuing`），且采样跑在自己的 tokio 任务里，不参与任务领取与 `overview` 响应路径。
- VER-QH-DUAL-SOURCE（e2e）：面板同时呈现即时分段与历史曲线，并明写“分段是打开页面时的即时值；曲线是队列采样历史……两者不同源，最多相差一个采样间隔”。
- VER-QH-CURSOR（unit + e2e）：光标位置按各图自身的采样点解析（某组缺一分钟不会让他组的曲线错位）；悬停任一张图时全部图表画出同一条纵向游标，但只有指针所在的那张显示详情浮层；指针移出后浮层与游标全部消失。
- VER-QH-GRID（e2e）：顶部渲染合计 + 全部消费组，顺序与声明一致；每格含当前分段与历史曲线。
- VER-QH-SOURCES（e2e）：切换窗口后只发出历史请求，不发出 `overview` 请求。

### 需求与验收对应

| 需求 | 验收 |
| - | - |
| REQ-QH-001 采样与保留期是概念属性 | VER-QH-CADENCE |
| REQ-QH-002 按 `(bucket_start, consumer_group)` 幂等写入 | VER-QH-CADENCE、VER-QH-SAMPLE |
| REQ-QH-003 来源失败则该组不写、合计行照写 | VER-QH-UNAVAILABLE |
| REQ-QH-004 未报告分段保持 `null`，读取端不得当 0 | VER-QH-NULLS |
| REQ-QH-005 采样与清理失败只记日志 | VER-QH-ISOLATION |
| REQ-QH-006 只接受 `24h`/`7d`，其他失败关闭 | VER-QH-WINDOW、VER-QH-WINDOW-STATUS |
| REQ-QH-007 合计行由服务端写入 | VER-QH-TOTAL-UNKNOWN、VER-QH-FOLD |
| REQ-QH-008 固定网格与声明顺序，图例即下钻入口 | VER-QH-GRID |
| REQ-QH-009 同时呈现即时与历史并说明不同源 | VER-QH-DUAL-SOURCE |
| REQ-QH-010 切窗口只重取历史 | VER-QH-SOURCES |
| REQ-QH-011 共用一条纵向游标，按各图采样点解析 | VER-QH-CURSOR |
| REQ-QH-012 任一组不可读则合计工作分段未知；一组不可读则不写行 | VER-QH-TOTAL-UNKNOWN |

## Related ADRs

- [ADR 0032: 队列深度历史在应用内采样，不复用 Prometheus](../../adr/0032-admin-job-queue-depth-history.md)
- [ADR 0020: 性能观测与业务统计、部署实例的边界](../../adr/0020-performance-observability-boundary.md)
- [ADR 0031: 任务消费组与内容工作项双轨](../../adr/0031-task-consumer-groups-and-factory-replanning.md)
