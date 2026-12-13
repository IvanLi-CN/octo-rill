# 实现状态（管理员任务中心的队列深度历史）

## 当前状态

- Lifecycle: active
- Implementation: 完成；采样写入与保留期清理、`queue-history` 接口、顶部六格网格与历史折线已落地。
- Created: 2026-12-12
- Last: 2026-12-12
- Summary: 队列采样每分钟一次、保留七天，按 `(bucket_start, consumer_group)` 幂等写入；合计行由服务端写入；界面同时呈现即时分段与历史曲线并标明两者不同源。
- Spec: [SPEC.md](./SPEC.md)
- ADR: [ADR 0032](../../adr/0032-admin-job-queue-depth-history.md)

## 交付清单（Delivery checklist）

- [x] 迁移 `0034_queue_depth_samples.sql`：采样表、主键 `(bucket_start, consumer_group)`、按时间倒序的读取索引。
- [x] 采样循环：60 秒一次，启动即采一次；每小时顺带删除超过七天的行；写入与清理失败只记日志。
- [x] 队列视图字段对采样模块可见，采样复用 `collect_queue_view`，不维护第二份口径。
- [x] `GET /api/admin/jobs/queue-history?window=24h|7d`，未知窗口返回 400。
- [x] 前端：`queueDepthModel.ts` 承载分段与折叠口径，`JobQueueOverview` 改为合计在前的固定网格，每格含历史填充折线。
- [x] demo fixtures/transport、Storybook story（含“历史不可用”）、Playwright 用例。

## 验证结果

- `cargo fmt --all --check`：无差异。
- `cargo clippy --all-targets --all-features`：无警告。
- `cargo test --bin octo-rill --all-features`：`1344 passed`；唯一失败项 `postgres_migrator_has_an_independent_baseline` 是本主题新增迁移导致的版本计数断言，已同步为 34 并复跑通过。
- 一次性 PostgreSQL 18.7 集群：迁移可重复执行；同分钟两次采样经 `ON CONFLICT` 后只留一行且取最后写入值；保留期边界删除只删超期行。
- `cd web && bun run lint`：exit 0；`bunx tsc -b`：通过。
- `bunx playwright test e2e/admin-jobs.spec.ts`：`39 passed`，另 1 项 flaky（`admin drills from LLM activity and model cards into shareable call filters`，本主题未改动该路径）。
- 视觉证据：[queue-depth-grid-1102px.png](../../visual-evidence/admin-job-queue-history/queue-depth-grid-1102px.png)（1102px 视口，三列两行，合计在首格，每格含当前分段条与采样曲线）。

## 变更记录

- 2026-12-12：创建主题。采样与即时值不同源是设计前提：曲线只画采样，右端点可能比即时值旧一个采样间隔，界面如实说明。
- 2026-12-12：合计行改为服务端采样的 `total` 组，而不是客户端求和——后者会在某个组来源失败时静默变小。
