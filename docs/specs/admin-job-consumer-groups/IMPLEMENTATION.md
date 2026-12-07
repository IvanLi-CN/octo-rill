# 实现状态（管理员任务中心的消费组划分与队列视图）

## 当前状态

- Lifecycle: active
- Implementation: 进行中；消费组划分、`overview` 队列深度与前端队列视图已落地于 PR #470（草稿，head `e04e56d7`）；会话实体与限流（M4）、`awaiting_session`（M5）未开始，资格记录与工厂重编排由后续主题承接。
- Created: 2026-12-07
- Last: 2026-12-07
- Summary: M1/M2/M6/M7 已实现，M8 部分完成（Storybook story、demo fixtures、端到端用例；视觉证据与 Storybook 交互套件执行受阻）；M3/M4/M5 未开始。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 交付清单（Delivery checklist）

- [x] M1：`admin_job_groups.rs` 增加消费组声明，消费循环与观测分组共用该声明。
- [x] M2：`job_tasks` 按消费组起独立 claim 循环，每组恰好一条；不读任何设置作循环数（`repo_release_worker_concurrency` 保持其在 `sync.releases` 任务内部的 in-flight 上限含义）。
- [ ] M3（移至任务工厂主题）：`content_work_items` 停止写入 `retry_expires_at` / `deferred_provider` / `blocked_config`；本主题只保留语义收敛与历史行兼容（工厂尚未接管失败工作，提前停写会让失败工作永久滞留）。
- [ ] M4：会话实体与 LLM 调度器限流落地，`llm_calls` 关联会话，`llm/status` 的等待与并发改由会话表提供。
- [ ] M5：`awaiting_session` 状态与释放并发名额的语义落地（任务与内容工作项两侧都扩展该状态，领取条件叠加“退避窗已到 + 仍存在空槽”）。
- [x] M6：`GET /api/admin/jobs/overview` 按消费组与来源分组返回计数。
- [x] M7：任务中心顶部替换为五段队列深度视图，删除原三张 KPI 卡，分段可下钻。
- [ ] M8：Storybook 交互套件执行与视觉证据补齐（story、demo fixtures 与端到端用例已落地）。
- [ ] M9：失败资格记录与任务工厂重编排（后续主题，不在本主题交付）。

## 验证结果

- `cargo clippy --all-targets`：无警告。
- `cargo test --bin octo-rill -- admin_job_groups:: postgres_worker:: postgres_admin_jobs::`：`34 passed; 0 failed`（PR #470 head `e04e56d7`；同一总数，但 `every_consumer_group_runs_one_loop_with_a_non_empty_claim_list` 已取代旧的循环数用例）。
- `cd web && bun run lint`：exit 0（仅既有存量警告）；`bunx tsc -b`：通过；`bun run storybook:build`：成功。
- `python3 bin/spec_contract_check.py --path docs/specs/admin-job-consumer-groups/SPEC.md`：`requirements=19 verifications=17`。
- `bash ./scripts/check-spec-lifecycle.sh`：`spec-lifecycle: ok`。
- 未执行：PG 集成用例（需 `postgres-tests` 工作流环境）；`bun run test:storybook` 在本机对每个带标签的 story 文件都报 `No test suite found`（含 13 个与本次改动无关的既有文件），原因未定位。
- 视觉证据：未产出；本机无可用浏览器采集通道。

## 变更记录

- 2026-12-07：创建主题，冻结需求与接口契约。
- 2026-12-07：沿用“消费组”而非 `lane` 作为分组术语；`lane` 在仓库中已指阅读模式与入队方式。
- 2026-12-07：M1/M2/M6 落地于 PR #470（草稿）；待办总数与遗留类型不计入分组深度，因为它们不属于任何消费组。
- 2026-12-07：按两位 reviewer 的结论修订契约——日报欠账改为由资格查询提供并计入待编排、`task_group` 取值补全入队方式别名、逐组写明循环数来源、来源 key 固定为上表六个字符串、补齐三项验收、`brief.daily_slot` 的执行事实更正、`llm/status` 纳入范围。
- 2026-12-07：复审发现 `release` 组把 `repo_release_worker_concurrency` 当循环数用会把该旋钮原本的 in-flight 预算乘成 N²；改为每组恰好一条循环，队列视图不再携带 `concurrency` 字段（实现侧同步于 PR #470 `e04e56d7`）。
- 2026-12-07：第三轮复审把契约对齐到 `e04e56d7`——消费组定义去掉组级并发额度、`consumer_group` 下钻参数写入接口契约、`retry_after_at` 明确仍作为手动重试冷却门槛写入、补齐四条 MUST 的验收覆盖，交付记录里的实现 head 与证据从 `f80e15b2` 改为 `e04e56d7`。
- 2026-12-07：实现 M4/M5 前发现两处契约空白并补齐：等待会话的可见性必须在内容工作项一侧也有落点（否则回填路径的等待不可见），且 `next_retry_at` 继续作为“最早可领取”门控；M3 的停写移到任务工厂主题。
