# 实现状态（管理员任务中心的消费组划分与队列视图）

## 当前状态

- Lifecycle: active
- Implementation: 进行中；消费组划分、`overview` 队列深度、前端队列视图、会话实体与模型限流（M4）、`awaiting_session`（M5）已落地于 PR #470（草稿，head `ff1424fd`）；视觉证据（M8）未产出，资格记录与工厂重编排由后续主题承接。
- Created: 2026-12-07
- Last: 2026-12-07
- Summary: M1/M2/M4/M5/M6/M7 已实现，M8 部分完成（Storybook story、demo fixtures、端到端用例；视觉证据与 Storybook 交互套件执行受阻）；M3 移至任务工厂主题。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 交付清单（Delivery checklist）

- [x] M1：`admin_job_groups.rs` 增加消费组声明，消费循环与观测分组共用该声明。
- [x] M2：`job_tasks` 按消费组起独立 claim 循环，每组恰好一条；不读任何设置作循环数（`repo_release_worker_concurrency` 保持其在 `sync.releases` 任务内部的 in-flight 上限含义）。
- [ ] M3（移至任务工厂主题）：`content_work_items` 停止写入 `retry_expires_at` / `deferred_provider` / `blocked_config`；本主题只保留语义收敛与历史行兼容（工厂尚未接管失败工作，提前停写会让失败工作永久滞留）。
- [x] M4：会话实体（`migrations_pg/0030_llm_sessions.sql`）与按模型计数的槽位授予落地，`llm_calls` 关联会话，`llm/status` 的等待、并行会话与可用槽位改由会话表提供。
- [x] M5：`awaiting_session` 在任务与内容工作项两侧落地，等待期间释放执行名额，领取条件为“退避窗已到 + 仍存在空槽”；遗弃会话由恢复循环回收。
- [x] M6：`GET /api/admin/jobs/overview` 按消费组与来源分组返回计数。
- [x] M7：任务中心顶部替换为五段队列深度视图，删除原三张 KPI 卡，分段可下钻。
- [ ] M8：Storybook 交互套件执行与视觉证据补齐（story、demo fixtures 与端到端用例已落地）。
- [ ] M9：失败资格记录与任务工厂重编排（后续主题，不在本主题交付）。

## 验证结果

- `cargo fmt --all --check`：无差异；`cargo clippy --all-targets --all-features`：无警告。
- `cargo test --locked --all-features --bin octo-rill`：`1309 passed; 0 failed`（含本主题新增的会话单测）。
- `cargo test --locked --all-features --bin octo-rill -- --ignored`（本机一次性 PostgreSQL 18.7 集群）：`31 passed; 0 failed`；其中会话授予/并发上限/遗弃回收/health fail closed 5 项、重写后的 `postgres_translate_complete_pins_the_session_model_and_audits_calls`、以及补过夹具的两个内容用例全部通过。
- `cd web && bun run lint`：exit 0；`bunx tsc -b`：通过；`bun run storybook:build`：成功；完整 Playwright 套件：`314 passed`（另 1 项单独复跑通过、8 项 flaky、7 项 skipped）。
- `python3 bin/spec_contract_check.py --path docs/specs/admin-job-consumer-groups/SPEC.md`：`requirements=19 verifications=17`。
- `bash ./scripts/check-spec-lifecycle.sh`：`spec-lifecycle: ok`。
- CI（`workflow_dispatch`，head `ff1424fd`）：`postgres-tests.yml` 的 `PostgreSQL 18 Tests` success（含 seed 套件）；`ci.yml` 的 `Frontend E2E` success、`Backend Tests` success、两个 `Worktree Bootstrap Smoke` success；仅 `Lint & Checks` 失败于**仓库设置漂移**（`main` 分支保护缺 `Review Policy Gate`、`strict_required_status_checks_policy=false`），与代码无关，未自行修改分支保护。
- `bun run test:storybook` 在本机对每个带标签的 story 文件都报 `No test suite found`（含 13 个与本次改动无关的既有文件），原因未定位。
- 视觉证据：未产出。阻塞项有两处：`snapshot_local_image.ts` 在本机未安装（`~/.agents/skills/ui-visual-evidence/scripts` 只有 `trim_whitespace.ts` 与 `compare_visual_evidence.ts`），无法产出 `视觉证据` 合同要求的绝对 `snapshot_path`；且 `JobQueueOverview.stories.tsx` 尚未声明 `data-visual-evidence-surface` / `data-visual-evidence-target`，组件证据需先由 `$storybook-stories` 补齐该表面契约。浏览器采集通道本身可用（`ego-browser` 与 Playwright Chromium 均已安装），先前“无可用浏览器采集通道”的记录不准确。

## 变更记录

- 2026-12-07：创建主题，冻结需求与接口契约。
- 2026-12-07：沿用“消费组”而非 `lane` 作为分组术语；`lane` 在仓库中已指阅读模式与入队方式。
- 2026-12-07：M1/M2/M6 落地于 PR #470（草稿）；待办总数与遗留类型不计入分组深度，因为它们不属于任何消费组。
- 2026-12-07：按 reviewer 结论修正两处——claim 白名单与已注册执行器取交集（`release.reading_backfill` / `retry.recent_failures` 只参与观测，不被领取后判失败）；单飞守卫把 `awaiting_session` 计入在途，scheduler 派发的单飞任务在等槽位期间不会被同一 lane 重复入队（`translation.generate` 由 API 直接入队，不经过该守卫）。
- 2026-12-07：按两位 reviewer 的结论修订契约——日报欠账改为由资格查询提供并计入待编排、`task_group` 取值补全入队方式别名、逐组写明循环数来源、来源 key 固定为上表六个字符串、补齐三项验收、`brief.daily_slot` 的执行事实更正、`llm/status` 纳入范围。
- 2026-12-07：复审发现 `release` 组把 `repo_release_worker_concurrency` 当循环数用会把该旋钮原本的 in-flight 预算乘成 N²；改为每组恰好一条循环，队列视图不再携带 `concurrency` 字段（实现侧同步于 PR #470 `e04e56d7`）。
- 2026-12-07：第三轮复审把契约对齐到 `e04e56d7`——消费组定义去掉组级并发额度、`consumer_group` 下钻参数写入接口契约、`retry_after_at` 明确仍作为手动重试冷却门槛写入、补齐四条 MUST 的验收覆盖，交付记录里的实现 head 与证据从 `f80e15b2` 改为 `e04e56d7`。
- 2026-12-07：实现 M4/M5 前发现两处契约空白并补齐：等待会话的可见性必须在内容工作项一侧也有落点（否则回填路径的等待不可见），且 `next_retry_at` 继续作为“最早可领取”门控；M3 的停写移到任务工厂主题。
- 2026-12-07：M4/M5 落地于 PR #470（head `2efeea3f`）——新增 `llm_sessions` 并在会话内固定模型，两个执行路径都在会话内运行、按模型计数限流，`awaiting_session` 两侧可见且可回收；同时把 `postgresql-runtime` REQ-PGR-010 的“调用内候选切换与 8 次上限”改写为会话语义，该主题取代其相应条款。
- 2026-12-07：修正两处端到端失败（均为队列视图遗留，非会话语义引入）：下钻筛选原先存在组件本地 state，而本页导航会经 pending 组件重挂载，状态随之丢失——改为 `RealtimeRouteFilters` 路由状态（`rt_status` / `consumer_group`），下钻、状态下拉与清除 chip 共用；另一处把“无『等待』徽标”断言限定到 badge 容器，避开队列视图的“最老等待”文案（head `ff1424fd`）。
