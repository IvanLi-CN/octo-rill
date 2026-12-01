# 演进记录（仓库治理页与账号级同步观测）

## 生命周期

- Lifecycle: active
- Created: 2026-06-29
- Last: 2026-12-01

## 变更记录

- 2026-06-29: 新建 spec，正式把“仓库治理”从 `s8qkn` 的历史非目标中拆出，收口为独立后台一级页与 budgeted system refresh contract。
- 2026-06-29: 明确 `repo_total` 与 scheduler 共享“有效关注池”语义，替代 `n6zd8` 中 `starred ∪ owned baseline` 的旧宽口径说明。
- 2026-06-29: 后端新增 repo governance snapshots / cycles、budgeted system 选仓与 stargazer cache 排序键；前端新增 `/admin/repos` 治理页、共享 runtime budget 编辑入口，并补齐 Storybook 桌面/窄屏证据。
- 2026-06-29: 预算编辑入口进一步收口到任务中心“订阅同步设置”弹窗；`/admin/repos` 改为只读治理视图，移除重复预算编辑卡与定时任务设置中的重复预算项。
- 2026-06-29: 治理页补齐活动图 a11y 等价信息、概览/明细分离状态、深色语义色与预算 CTA 单跳自动展开；订阅同步设置弹窗同步收紧术语并提升触达可用性。
- 2026-06-29: 治理页进一步改为中文优先术语，补活动图 decoder，并把仓库明细收口成更易比较的排序/目标窗口/迫切值结构；订阅同步设置弹窗同步统一“Release 抓取并发”命名。
- 2026-06-29: 修复 `rebuild_repo_refresh_governance_snapshots` 在已有 `system_last_success_at` 的 repo 上把 `urgency_score` 绑定错位为 `NULL` 的问题；线上症状是 `sync.subscriptions` 每轮在 `upsert repo refresh governance snapshot` 阶段失败。新增最小回归测试覆盖“已存在 system success 的快照重建”路径。
- 2026-07-02: 将 system cycle 结算语义从“system 成功才完成”修正为“本轮 system 选中后的 release work item 尝试到达终态即完成”。该决策保留成功/失败事实，防止失败 repo 或被 interactive demand 复用的 repo 在同一 active cycle 中长期卡住闭环。
- 2026-07-02: 为历史 active cycle 增加自动 reconciliation：治理快照重建只根据 system 选中时间之后的终态 work item 补写 attempt 与 member completion，避免人工 SQL，也避免选中前旧成功被误算作当前轮完成。
- 2026-07-02: `/admin/repos` 解释面拆分实际刷新新鲜度、system 最近尝试、system 最近成功与目标窗口；10 分钟被明确为预算窗口和软目标推导单位，不再暗示全池必须 10 分钟完成。
- 2026-07-02: 仓库明细新增服务端全量目标窗口多选与迫切值范围筛选；前端搜索、老化、窗口和迫切值筛选统一为 300ms 防抖自动应用，并将老化状态三按钮收口为单个下拉选择后刷新 Storybook 视觉证据。
- 2026-07-02: 仓库明细筛选控件视觉继续收敛：目标窗口与迫切值仍打开各自面板，但触发器右侧补齐下拉箭头并保持浅色 outline。
- 2026-07-05: 将 `repo_refresh_governance_rebuild` 拆成 cleanup、500 行 snapshot upsert chunks、500 行 member reconciliation chunks、snapshot completion 与 cycle reconciliation 阶段，并在 telemetry 中记录 chunk count 与最大 chunk elapsed，避免全池重建长时间占用 SQLite writer。
- 2026-08-06: 治理重建与终态补账统一限制在 active cycle；完成 member 通过最多 500 行的 best-effort 短事务渐进清理，使用 SQLite 持久化状态跨 owner 与重启共享每分钟 50000 行预算；新建数据库在 WAL 前启用 incremental auto-vacuum，既有生产库仍需单独维护窗口转换。
- 2026-08-06: 交付闲置账号暂停：每日 03:15 按应用时区扫描并补跑遗漏维护轮次，暂停账号从有效关注池、后台候选和业务访问中排除。暂停会话保留 `GET /api/me` 自状态读取，不触发访问同步或活动时间写入；用户在 `/account/paused` 通过 `POST /api/me/resume` 恢复，访问同步入队失败不会回滚恢复结果。
- 2026-08-07: 暂停恢复页移除重复的页面背景层，复用应用画布并保留浅色、深色、跟随系统主题控件；稳定 `ui_demo` 以隐藏 Demo 控件的亮色与深色桌面、移动端状态完成证据覆盖。
- 2026-08-09: 交付 Dashboard Release 自适应新鲜度：新增三档管理员策略、1–30 分钟逐仓窗口、队列/活跃任务压力评估、共享快照缺失降级、watcher 与任务级审计字段，以及管理员任务详情分页决策接口；保留 `release.releases` 兼容总量并拆分本轮抓取/写入统计与复用缓存计数。
- 2026-08-10: 刷新 Dashboard Release 新鲜度 Storybook 证据，改用 1440x900 与 393x852 正常浏览器视口首屏，绑定三列桌面统计卡片布局的 UI 提交 SHA，并移除纵向拼接长图。
- 2026-08-10: 订阅同步设置弹窗将三个帮助触发器统一为紧凑的 32px 可访问点击区；Dashboard 手动刷新新鲜度新增三档策略 Tooltip，明确其适用范围、1–30 分钟边界与压力不跳过仓库的约束，并为移动视口补充高度约束和内部滚动。
- 2026-09-07: 统一订阅同步间隔与 Release 治理窗口；新增 `0076_subscription_governance_window.sql` 的历史周期回填、活动周期 `N+B` 快照、UTC 对齐生效边界、原 watcher 范围重试与动态 `W{n} · {minutes} 分钟` 文案。
- 2026-11-22: 补齐 `deferred` 延后状态的管理面：新鲜度逐仓明细支持 `status` 白名单筛选并返回 `status_counts`；`sync.access_refresh` 任务详情把 `deferred_repositories` 与延后 watcher 呈现为“已延后 / 预算延后”，并用 Storybook 交互与 Playwright E2E 覆盖渲染和筛选。
- 2026-11-30: 诊断确认治理账本在 PostgreSQL 切换时失去写入方：快照最后写入 `2026-11-21T19:40:15Z`，切换冻结 `19:40:34Z`，页面此后一直显示 1035 个仓库与闭环 300/1035，而同期活跃池为 844 且账号级同步持续成功。
- 2026-11-30: 记录 [ADR 0026](../../adr/0026-account-sync-owns-repo-freshness.md)：账号级同步拥有仓库新鲜度，逐仓账本 `repo_release_sync_state` 是唯一来源；不把预算选仓与冻结闭环迁移到 PostgreSQL。
- 2026-11-30: 原地修订本主题 SPEC：删除 Budget 调度与全量 cycle 需求，新增逐仓同步账本（`REQ-RRG-003`）与老化、压力、覆盖率定义（`REQ-RRG-004`）；概览与明细读契约删除闭环、选择窗口、目标窗口与紧迫值字段；补齐 `REQ-RRG-*` / `VER-RRG-*` 标识。
- 2026-11-30: 退役契约的视觉证据（`/admin/repos` 预算与 system attempt 截图、订阅同步设置预算弹窗）移出 SPEC 的 Visual Evidence；资产保留在 `assets/` 供历史查阅。新口径的页面证据尚未补充。
- 2026-11-30: 刷新池口径对齐 `user_release_visible_repos` 的折叠结果（starred、纳入的 owned、following）；`repo_total` 仍按 `admin-panel-user-management` 的“有效关注池”定义，本主题不改写该口径，两者可以不同。
- 2026-12-01: 落地账本与读模型：`postgres_repo_sync_ledger` 统一两条刷新路径的 `repo_release_sync_state` 写入；`postgres_repo_governance` 派生刷新池、治理优先级、老化、压力与覆盖率；`/api/admin/repos*`、公开指标与页面改用新读面。`migrations_pg/0025_drop_repo_refresh_governance.sql` 删除四张退役表与预算列，导入的治理行不再可查；SQLite 侧退役表删除仍由 `sqlite-runtime-retirement` 负责。
- 2026-12-01: 补齐后端遗留：`POST /api/me/resume` 改为先提交恢复再入队，入队失败返回 `access_sync_enqueue_failed` 且不回滚；`/api/admin/users` 支持 query/role/status 筛选、`repo_total`、`account_status` 与 guard 汇总；`PATCH /api/admin/jobs/sync/runtime-config` 落 PostgreSQL（一次 UPDATE + 下一边界生效）。
- 2026-12-01: 在 PostgreSQL 运行时就地实现 Dashboard 手动刷新的自适应新鲜度：`POST /api/sync/all?return_mode=task_id` 标记 `sync.access_refresh`，Release 阶段冻结评估时刻、有效仓库数、队列/并发/活跃任务压力与 `latest/balanced/capacity` 档位，按固定规模、共享人数与压力矩阵逐仓计算 1–30 分钟窗口，压力只放宽窗口；逐仓 `repo_release_watchers` 记录 fetch / reused_fresh / reused_running 决策、窗口与评估 JSON，任务结果与 `release_freshness_assessed` 事件保存汇总，管理员明细接口的状态筛选与计数读取这些行；延后仓库仍只记 `deferred` 且不写账本。
