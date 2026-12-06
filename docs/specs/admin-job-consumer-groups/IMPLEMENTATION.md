# 实现状态（管理员任务中心的消费组划分与队列视图）

## 当前状态

- Lifecycle: active
- Implementation: 进行中；后端消费组划分与 `overview` 队列视图已落地，前端仍待接入（PR #470）。
- Created: 2026-12-07
- Last: 2026-12-07
- Summary: M1/M2/M6 已实现；会话实体与限流（M4）、`awaiting_session`（M5）、顶部视图（M7）与 fixtures/Storybook/e2e（M8）未完成。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 交付清单（Delivery checklist）

- [x] M1：`admin_job_groups.rs` 增加消费组声明，消费循环与观测分组共用该声明。
- [x] M2：`job_tasks` 按消费组起独立 claim 循环，并发取自既有运行时设置。
- [ ] M3：`content_work_items` 停止写入重试语义字段；读取端兼容历史行。
- [ ] M4：会话实体与 LLM 调度器限流落地，`llm_calls` 关联会话。
- [ ] M5：`awaiting_session` 状态与释放并发名额的语义落地。
- [x] M6：`GET /api/admin/jobs/overview` 按消费组与来源分组返回计数。
- [ ] M7：任务中心顶部替换为五段队列深度视图，删除原三张 KPI 卡。
- [ ] M8：Storybook、demo fixtures、端到端用例与视觉证据补齐。

## 验证结果

- `cargo clippy --all-targets`：无警告。
- `cargo test --bin octo-rill -- admin_job_groups:: postgres_worker:: postgres_admin_jobs::`：`33 passed; 0 failed`。
- `cd web && bun run lint`：仅存量警告；`bunx tsc -b`：通过。
- 未执行：PG 集成用例（需 `postgres-tests` 工作流环境）。

## 变更记录

- 2026-12-07：创建主题，冻结需求与接口契约。
- 2026-12-07：沿用“消费组”而非 `lane` 作为分组术语；`lane` 在仓库中已指阅读模式与入队方式。
- 2026-12-07：M1/M2/M6 落地于 PR #470（草稿）；待办总数与遗留类型不计入分组深度，因为它们不属于任何消费组。
