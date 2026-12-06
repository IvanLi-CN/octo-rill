# 实现状态（管理员任务中心的消费组划分与队列视图）

## 当前状态

- Lifecycle: active
- Implementation: 未开始；本主题当前只有需求与契约，见 [SPEC.md](./SPEC.md)。
- Created: 2026-12-07
- Last: 2026-12-07
- Summary: 待实现；消费组划分、会话实体与限流、顶部队列视图三段均未落地。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 交付清单（Delivery checklist）

- [ ] M1：`admin_job_groups.rs` 增加消费组声明，消费循环与观测分组共用该声明。
- [ ] M2：`job_tasks` 按消费组起独立 claim 循环，并发取自既有运行时设置。
- [ ] M3：`content_work_items` 停止写入重试语义字段；读取端兼容历史行。
- [ ] M4：会话实体与 LLM 调度器限流落地，`llm_calls` 关联会话。
- [ ] M5：`awaiting_session` 状态与释放并发名额的语义落地。
- [ ] M6：`GET /api/admin/jobs/overview` 按消费组与来源分组返回计数。
- [ ] M7：任务中心顶部替换为五段队列深度视图，删除原三张 KPI 卡。
- [ ] M8：Storybook、demo fixtures、端到端用例与视觉证据补齐。

## 验证结果

尚未执行。

## 变更记录

- 2026-12-07：创建主题，冻结需求与接口契约。
- 2026-12-07：沿用“消费组”而非 `lane` 作为分组术语；`lane` 在仓库中已指阅读模式与入队方式。
