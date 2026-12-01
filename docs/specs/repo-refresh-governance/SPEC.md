# 仓库治理页与账号级同步观测

## Context and Scope

PostgreSQL 是 OctoRill 的唯一运行时权威（ADR 0023）。仓库刷新由每个活跃账号的 `sync.releases` 定时任务覆盖其全部可见仓库；单仓刷新与 webhook 推送走 `sync.repo_release`。两条路径共享同一份本地 Release 缓存，也应共享同一份逐仓同步账本。

历史实现用 `sync.subscriptions` 的全局预算选仓与冻结闭环批次表达“系统刷新压力”。该模型只存在于已退役的 SQLite 运行时，其物化快照在 PostgreSQL 切换后不再有写入者，页面读取的是迁移时刻的冻结行。ADR 0026 决定不迁移它：账号级全量同步已经是仓库新鲜度的唯一真相，再造一层预算调度会产生两套互相矛盾的调度事实。

本主题因此只拥有两件事：**刷新池的口径**，以及**从逐仓同步账本派生的管理读面**。

## 目标 / 非目标

### Goals

- `/admin/repos` 作为“仓库治理”唯一展示入口，展示刷新池规模、老化分布、同步覆盖率与逐仓失败。
- 固定“刷新池”语义，与账号级同步实际读取的仓库集合一致：`public.user_release_visible_repos` 为合格用户返回的全部行；disabled 或 paused 用户整池排除。
- 固定治理优先级排序，页面展示与公开指标共用同一顺序。
- 逐仓同步账本 `repo_release_sync_state` 是新鲜度的唯一来源；成功与失败互不覆盖，匿名预算延后不写账本。
- 页面与 API 不展示、不计算 system budget、闭环批次或选择窗口。

### Non-goals

- 不重建预算选仓：不存在“每 `N` 分钟选 `B` 个仓库”的调度器；账号级同步按用户覆盖全池。
- 不承诺全池刷新 SLA；覆盖率是观测值，不是强制的完成承诺。
- 不在治理读路径请求 GitHub、运行快照重建或写入账本。
- 不把仓库老化信息塞回 `/admin` 主仪表盘。
- 不改变交互刷新与 webhook 刷新本身的抓取行为；它们只负责把结果写进账本。

## 术语与接口

- **刷新池**: 账号级 Release 同步实际读取的去重仓库集合，口径见 REQ-RRG-001。它与用户列表的 `repo_total` 不是同一集合。
- **治理优先级**: 池内仓库的稳定排序，见 REQ-RRG-002。
- **逐仓同步账本**: `public.repo_release_sync_state`，每个 `repo_id` 一行的最近尝试与最近成功事实，见 REQ-RRG-003。
- **目标周期**: `admin_runtime_settings.sync_auto_fetch_interval_minutes`，账号同步的调度间隔，也是老化倍数的分母。
- **老化倍数**: `age_minutes / 目标周期`，表示某仓库落后多少个同步周期。
- **同步覆盖率**: 老化倍数不超过 2 的仓库占池内仓库的比例。
- Interface: `GET /api/admin/repos/overview`、`GET /api/admin/repos`、`/admin/repos` 路由、`public.repo_release_sync_state` 表、`GET /api/admin/jobs/sync/runtime-config` 的 `sync_auto_fetch_interval_minutes`。

## In scope / Out of scope

### In scope

- 逐仓账本写入：账号级 `sync.releases` 与单仓 `sync.repo_release` 共用同一 upsert 语义。
- 刷新池派生查询，供治理页与公开指标共用；用户列表 `repo_total` 的口径仍由 `admin-panel-user-management` 拥有。
- 老化分桶、压力与覆盖率定义。
- admin HTTP APIs：`GET /api/admin/repos/overview`、`GET /api/admin/repos`。
- web admin：`/admin/repos` 路由、导航项、summary 卡片、活动图、明细列表、Storybook fallback 与视觉证据。
- 闲置账号暂停、`/account/paused` 自助恢复与管理员状态筛选。
- Dashboard 手动刷新新鲜度审计（REQ-RRG-010）。

### Out of scope

- Release 抓取、凭据轮换与匿名读取预算（`postgresql-runtime`）。
- 公开指标 HTTP 缓存、ETag、限流与 CORS（`public-metrics-api`）。
- 公开 release 仓库登记页的职责边界。
- 退役 SQLite 治理表与写入路径的删除（`sqlite-runtime-retirement`）。

## Requirements

### REQ-RRG-001 刷新池

- 系统 MUST 以 `repo_id` 去重计算池，成员为 `public.user_release_visible_repos` 为合格用户返回的全部行；该视图已按 `(user, repo)` 折叠 starred / owned / following 关系，来源取舍以视图为准，本需求不重述视图内部条件。
- `users.is_disabled <> 0` 或 `users.paused_at IS NOT NULL` 的用户 MUST 整池排除。
- `watcher_user_count` MUST 按 `repo_id` 去重后的用户数。
- `watcher_repo_total_sum` MUST 对池内每个 `(user, repo)` 累加其命中的来源数，来源集合为 `starred_repos` 行、`user_repo_associations` 中 `is_following <> 0` 的行、`include_own_releases <> 0` 时纳入的 `owned_repo_star_baselines` 行；同一用户以 starred 与 owned/followed 出现时计 2，视图外的来源行计 0。
- `repo_total` 不在本口径内，仍按 `admin-panel-user-management` 的“有效关注池”定义计算；本主题不再改写该口径，两者可以不同。
- Inputs: `user_release_visible_repos`、视图所依据的三类来源表与 `users` 的状态列。
- Outputs: 去重仓库集合，以及每个仓库的 `watcher_user_count`、`watcher_repo_total_sum`、`cached_stargazer_count`。

### REQ-RRG-002 治理优先级

- 排序 MUST 为 `watcher_user_count DESC`、`watcher_repo_total_sum ASC`、`cached_stargazer_count DESC`（`NULL` 排在已知值之后）、`repo_full_name ASC`、`repo_id ASC`。
- `watcher_user_count` MUST 按用户去重；`watcher_repo_total_sum` MUST 按关系来源累加。
- `cached_stargazer_count` MUST 取本地 best-effort 缓存（`starred_repos.repo_stargazer_count` 与 `owned_repo_star_baselines.repo_stargazer_count` 中的最大已知值），允许过时。
- Inputs: REQ-RRG-001 的派生集合。
- Outputs: 稳定且可复现的 `priority_rank`。

### REQ-RRG-003 逐仓同步账本

- 每次真实上游读取 MUST 以 `repo_id` 为键 upsert `public.repo_release_sync_state`；账号级与单仓路径 MUST 共用同一写入语义。
- 成功（含 304 未修改）MUST 更新 `last_success_at` 与 `last_attempt_at`，保存 `etag` / `last_modified`（无新值时保留旧值），并清除 `last_error_text` 与 `backoff_until`。
- 失败 MUST 更新 `last_attempt_at` 与 `last_error_text`，可保留或写入 `backoff_until`；MUST NOT 改写 `last_success_at`。

- 匿名 GitHub 预算延后 MUST NOT 写账本：MUST NOT 改写 `last_attempt_at`、`last_error_text`、`backoff_until` 或 `last_success_at`；该仓库保持上一次已知事实。只经历过延后的仓库因此仍无账本行，按 REQ-RRG-004 恒为 `missing` 且不计入覆盖率分子；延后本身不产生账本事实，也不进入 REQ-RRG-010 的逐仓审计（该审计只覆盖 Dashboard 任务），只在任务汇总中体现。
- `last_attempt_status` MUST 由 `last_attempt_at` 与 `last_error_text` 派生：无尝试为 `null`，无错误为 `succeeded`，有错误为 `failed`。
- 后续读取 MUST 使用已保存的 `etag` / `last_modified` 发起条件请求。
- Inputs: 单仓读取结果；成功或失败。
- Outputs: 可直接驱动页面与公开指标的新鲜度事实。

### REQ-RRG-004 老化分桶、压力与覆盖率

- 老化 MUST 以 `now - last_success_at` 的分钟数分桶：`≤30` 为 `fresh`、`≤360` 为 `warm`、`≤1440` 为 `aging`、`>1440` 为 `stale`、无 `last_success_at` 为 `missing`。
- 目标周期 MUST 取自 `sync_auto_fetch_interval_minutes` 并夹取到 1–120 分钟；缺失、不可读或越界时 MUST 按默认 60 分钟计算，且 MUST NOT 让读请求失败。
- 压力输出 `pressure_windows` MUST 是以目标周期为单位的平均老化倍数：单仓按 `min(4, age_minutes / 目标周期)` 计算，`missing` 仓库不参与，取值 0.0–4.0（`1.0` 表示落后一个目标周期）。
- 覆盖率 MUST 定义为 `age ≤ 2 × 目标周期` 的仓库数除以池内仓库数。
- 池为空时 `coverage_ratio` 与 `pressure_windows` MUST 为 `0.0`；池内全部为 `missing` 时 `pressure_windows` MUST 为 `0.0`。
- 页面图例、API 分桶与公开指标 MUST 使用同一组阈值。
- Inputs: REQ-RRG-001 的集合与 REQ-RRG-003 的账本。
- Outputs: 逐仓 `age_bucket`、`pressure_windows`、`coverage_ratio`；分桶计数由页面按 `grid_cells` 自行汇总，不在本需求输出。

### REQ-RRG-005 概览读契约

- `GET /api/admin/repos/overview` MUST 只读本地表并返回：
  - `summary`：`dedup_repo_count`、`pressure_windows`、`last_account_sync_at`；
  - `account_sync`：`interval_minutes`（本次压力与覆盖率实际使用的有效目标周期，配置缺失或不可读时为 60）、`active_users`、`running`、`coverage_ratio`；
  - `grid_cells`：每个仓库的 `repo_id`、`age_bucket`、`age_minutes`、`last_attempt_status`；无 `last_success_at` 时 `age_minutes` MUST 为 `null`。
- 响应 MUST NOT 包含 system budget、闭环批次、选择窗口、紧迫值或任何由 `repo_refresh_governance_*` 派生的字段。
- `active_users` MUST 是刷新池非空的未禁用、未暂停用户数；`running` MUST 是 `task_type='sync.releases' AND status='running'` 的任务数。
- `last_account_sync_at` MUST 取最近一次 `source='scheduler'` 且成功的 `sync.releases` 任务完成时间；不存在时 MUST 返回 `null`。
- `grid_cells` MUST 按 REQ-RRG-002 的顺序返回池内全部仓库。
- Inputs: 刷新池、逐仓账本、`job_tasks`。
- Outputs: 页面首屏所需的单一响应。

### REQ-RRG-006 明细读契约

- `GET /api/admin/repos` MUST 支持 `page`、`page_size`、`query`（仓库全名子串，忽略大小写）与 `aging`（`all` / `stale` / `missing`），并返回 `items`、`total`、`page`、`page_size`。
- `page` MUST 默认 1 且不得小于 1；`page_size` MUST 默认 100，并限制在 1–500；越界值 MUST 被夹到边界而不是报错。
- `items` MUST 包含 `repo_id`、`repo_full_name`、`watcher_user_count`、`watcher_repo_total_sum`、`cached_stargazer_count`、`priority_rank`、`age_minutes`、`age_bucket`、`last_success_at`、`last_attempt_at`、`last_attempt_status`、`last_attempt_error`；无 `last_success_at` 时 `age_minutes` MUST 为 `null`。
- `total` MUST 是满足筛选条件的全量计数，与当前页记录数无关。
- 默认顺序 MUST 为 `missing` 优先，其后 `age_minutes DESC`，再 `priority_rank ASC`。
- 响应 MUST NOT 返回目标窗口选项，也 MUST NOT 接受窗口或紧迫值筛选。
- Inputs: 请求参数。
- Outputs: 与筛选条件一致的全量计数与当前页记录。

### REQ-RRG-007 治理页

- `/admin/repos` MUST 只展示 REQ-RRG-005 与 REQ-RRG-006 的字段。
- summary 固定三卡：去重仓库数、平均压力（老化倍数，`summary.pressure_windows`）、最近账号同步。
- 页面 MUST 以一行文字说明账号同步周期与覆盖率，取代已退役的闭环批次区块。
- 活动图每格一个仓库，顺序按 REQ-RRG-002，颜色按 REQ-RRG-004 分桶；最近一次尝试失败 MUST 同时以格子角标与明细 badge 暴露。
- 页面 MUST NOT 出现“系统预算”“闭环批次”“选择窗口”“目标窗口 W*”等已退役术语。
- 桌面与窄屏 MUST 都保持可读，不退化为不可滚动的密集表格。
- Inputs: 上述两个读接口。
- Outputs: 只读治理视图。

### REQ-RRG-008 闲置账号暂停

- 每日 03:15 按 `APP_DEFAULT_TIME_ZONE` 执行一次幂等维护，重启时补跑当天错过的轮次。
- `COALESCE(last_active_at, created_at) <= now - 30 days` 且未禁用、未暂停的账号 MUST 写入 `paused_at`；所有角色均适用。
- 登录不会解除暂停，也不更新暂停账号的 `last_active_at`。
- 暂停会话允许的接口面仅为 `GET /api/me`、`POST /api/me/resume` 与退出登录。
- `GET /api/me` 对暂停会话 MUST 返回 `account_status=paused` 与 `paused_at`，`access_sync=none`，且不触发业务数据、访问同步或活动时间写入。
- 主动恢复通过 `POST /api/me/resume` 清除 `paused_at`、更新 `last_active_at`，随后创建或复用 `sync.access_refresh`；入队失败 MUST NOT 回滚恢复状态。
- 状态优先级 MUST 为 `disabled > paused > enabled`；暂停账号的业务 API 与 API key 请求 MUST 返回 `403 account_paused`。
- Inputs: 用户活动时间、暂停请求、恢复请求。
- Outputs: 暂停状态、恢复状态与访问同步任务。

### REQ-RRG-009 读路径只读

- 治理读路径 MUST NOT 请求 GitHub、重建快照、写入账本或触发同步。
- 单仓失败 MUST NOT 让页面请求整体失败；账本缺行 MUST 表现为 `missing`，不是错误状态。
- Inputs: 上述两个读请求。
- Outputs: 与上游可用性无关的稳定响应。

### REQ-RRG-010 Dashboard 手动刷新新鲜度

- 只有 `POST /api/sync/all?return_mode=task_id` 创建的 `sync.access_refresh` 任务携带 Dashboard 自适应标记；其他访问同步继续使用共享缓存的 30 分钟默认窗口。
- Release 阶段开始时 MUST 冻结评估时刻、有效仓库数量、Release 队列数量、Release worker 并发、活跃 Dashboard 自适应任务数与管理员策略档位；每个仓库随后独立计算 1–30 分钟窗口。
- 压力 MUST 取 `(queued + running) / repo_release_worker_concurrency` 与活跃 Dashboard 任务数两者中的较高档位；压力只增加窗口，MUST NOT 减少有效关注仓库覆盖。
- `latest` / `balanced` / `capacity` MUST 使用固定的规模、共享人数与压力加权矩阵，结果钳制在 1–30 分钟。共享人数 MUST 取自 REQ-RRG-001 的 `watcher_user_count`，仓库不在池内时按 1 计算并记录 `watcher_count_missing`。
- 任务 `result_json.release_freshness_assessment`、`release_freshness_assessed` 事件与 `repo_release_watchers` 逐仓字段共同构成审计合同。
- 逐仓明细 MUST 按 watcher 状态（`pending` / `succeeded` / `failed` / `deferred`）白名单筛选并返回状态计数；`deferred` 表示匿名 GitHub 预算耗尽导致的延后，界面呈现为“已延后 / 预算延后”，不得渲染裸状态串或原因码。
- `release.releases` MUST 保留复用缓存后的兼容总量；`current_run_releases` 与抓取、写入、分页字段只统计本轮实际处理的 work item。
- Inputs: Dashboard 同步任务、队列与并发配置。
- Outputs: 逐仓窗口决策、任务级审计摘要与逐仓明细。

## Verification

### VER-RRG-001

- Method: 治理池种子套件 `scripts/pg_seed_admin_governance_test.py` 种入 starred、following、owned baseline、`include_own_releases=0`、disabled 与 paused 用户，并让同一用户对同一 repo 持有两种关系。
- covers: `REQ-RRG-001`
- Pass condition: 池只含视图应返回的去重仓库；`GET /api/admin/repos` 中该用户贡献的仓库 `watcher_user_count=1` 且 `watcher_repo_total_sum=2`；`repo_total` 口径由 `admin-panel-user-management` 的验收覆盖，本主题不断言。

### VER-RRG-002

- Method: 同一 fixture 上检查 `grid_cells` 与明细 `priority_rank`。
- covers: `REQ-RRG-002`
- Pass condition: 顺序严格按用户数、关系数、星标缓存、全名、`repo_id`；未知星标排在已知之后；重复查询顺序不变；`grid_cells` 的仓库序列与明细按 `priority_rank` 升序后的序列一致。

### VER-RRG-003

- Method: 账号级与单仓路径分别执行成功、失败、延后三种结果，再读取账本，并用上游桩记录第二次读取的 `If-None-Match` / `If-Modified-Since` 请求头。
- covers: `REQ-RRG-003`
- Pass condition: 成功写入 `last_success_at` 并清空错误与退避；失败只推进 `last_attempt_at` 并保留旧成功时间；延后四项（`last_attempt_at`、`last_error_text`、`backoff_until`、`last_success_at`）均不变；第二次读取携带条件请求头。

### VER-RRG-004

- Method: 固定时刻的账本行覆盖五个分桶边界，并分别验证有成功记录与全 `missing` 两种池。
- covers: `REQ-RRG-004`
- Pass condition: `30/360/1440` 分钟边界归桶正确；`missing` 不进入压力平均；`coverage_ratio` 按逐仓 `age` 直接复算一致；空池与全 `missing` 池的压力、覆盖率均为 0。

### VER-RRG-005

- Method: 请求 `/api/admin/repos/overview` 并检查 JSON 键集合。
- covers: `REQ-RRG-005`
- Pass condition: 字段集合与 REQ 一致；不含 `cycle`、`budget`、`target_window`、`urgency`、`band_label`、`system_attempt_status` 等退役键；`grid_cells` 条数等于 `dedup_repo_count`；`last_account_sync_at` 等于最近一次调度器成功账号同步的 `finished_at`，无成功任务时为 `null`。

### VER-RRG-006

- Method: 组合 `query`、`aging`、`page`、`page_size` 请求明细接口。
- covers: `REQ-RRG-006`
- Pass condition: `total` 与筛选条件的全量匹配数一致；分页无重复无遗漏；`page`/`page_size` 缺省值与越界夹取符合 REQ-RRG-006；`aging=stale` 只返回超 24 小时行，`aging=missing` 只返回无成功行；响应无窗口选项。

### VER-RRG-007

- Method: Storybook 画布与真实视口快照检查桌面与窄屏渲染。
- covers: `REQ-RRG-007`
- Pass condition: 三张 summary 卡、周期与覆盖率说明、活动图与图例齐备；页面不出现退役术语；失败角标与明细 badge 同时出现；窄屏无横向溢出。

### VER-RRG-008

- Method: 暂停维护任务与 `/account/paused` 恢复流程的接口级检查。
- covers: `REQ-RRG-008`
- Pass condition: 30 天阈值与幂等重跑正确；暂停会话只放行三个接口面；恢复后进入 `sync.access_refresh`，入队失败仍保持启用。

### VER-RRG-009

- Method: 注入上游失败并断开 GitHub 访问后请求两个治理接口。
- covers: `REQ-RRG-009`
- Pass condition: 两个接口均返回 200；无账本行的仓库落入 `missing`；日志中无上游调用记录。

### VER-RRG-010

- Method: 现有 `sync.access_refresh` 新鲜度审计测试与逐仓状态筛选测试。
- covers: `REQ-RRG-010`
- Pass condition: 三档策略窗口均在 1–30 分钟内；压力只放宽窗口；`deferred` 进入筛选与计数；任务摘要与逐仓明细一致。

## Visual Evidence

- source_type: `ui_demo`
  scenario: `paused account recovery idle state, light theme`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x900`
  viewport_strategy: `chrome-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  evidence_note: 证明暂停账号页在无演示控件或覆盖层的浅色桌面稳定 mock 场景中，复用应用画布，恢复、返回首页、退出登录、主题控件与页脚可同时清晰呈现。
  ![暂停账号恢复浅色桌面证据](./assets/paused-account-light-desktop.png)

- source_type: `ui_demo`
  scenario: `paused account recovery idle state, light theme`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `393x852`
  viewport_strategy: `chrome-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  evidence_note: 证明暂停账号页在精确 `393x852` CSS px 浅色移动视口中没有 Demo 控件覆盖页脚，按钮、状态、主题控件与版本信息均清晰可读。
  ![暂停账号恢复浅色移动证据](./assets/paused-account-light-mobile.png)

- source_type: `ui_demo`
  scenario: `paused account recovery idle state, dark theme`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x900`
  viewport_strategy: `chrome-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  evidence_note: 证明暂停账号页在无演示控件或覆盖层的深色桌面稳定 mock 场景中，深色画布来自应用主题而非页面独立背景，恢复操作、主题控件与页脚均清晰可用。
  ![暂停账号恢复深色桌面证据](./assets/paused-account-dark-desktop.png)

- source_type: `ui_demo`
  scenario: `paused account recovery idle state, dark theme`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `393x852`
  viewport_strategy: `chrome-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  evidence_note: 证明暂停账号页在精确 `393x852` CSS px 深色移动视口中没有 Demo 控件覆盖页脚，恢复操作、主题控件与版本信息均清晰可读。
  ![暂停账号恢复深色移动证据](./assets/paused-account-dark-mobile.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-admin-jobs--subscription-sync-settings-freshness-help`
  state: `subscription sync freshness policy help, desktop browser viewport`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x900`
  viewport_strategy: `browser-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  evidence_binding_sha: `958e4eb68ccc6d7c0ee9f0bc5f0e193416f3c6fd`
  evidence_note: 证明正常 1440x900 浏览器视口中的订阅同步设置弹窗将标题、Dashboard 新鲜度与链路用时帮助触发器收紧为同一节奏，并展示三档策略、1–30 分钟边界及压力不跳过仓库的约束。
  ![订阅同步新鲜度策略桌面证据](./assets/subscription-sync-freshness-help-desktop.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-admin-jobs--subscription-sync-settings-freshness-help-mobile`
  state: `subscription sync freshness policy help, mobile browser viewport`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `393x852`
  viewport_strategy: `browser-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  evidence_binding_sha: `958e4eb68ccc6d7c0ee9f0bc5f0e193416f3c6fd`
  evidence_note: 证明正常 393x852 浏览器视口中，弹窗以内部滚动保留标题、关闭按钮、紧凑帮助触发器与完整策略 Tooltip，且浮层未发生裁切或横向溢出。
  ![订阅同步新鲜度策略移动证据](./assets/subscription-sync-freshness-help-mobile.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-task-type-detail--sync-access-refresh-freshness-audit`
  state: `adaptive dashboard release freshness audit, desktop browser viewport`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x900`
  viewport_strategy: `storybook-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  evidence_binding_sha: `68026dd100b38992e5e3480c77e6e4d41377a387`
  evidence_note: 证明正常 1440x900 浏览器视口首屏中，管理员任务详情的统计卡片按三列排列，并展示 balanced 策略、压力档位、窗口范围、本轮抓取与缓存复用统计。
  ![Dashboard Release 新鲜度桌面证据](./assets/dashboard-release-freshness-desktop.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-task-type-detail--sync-access-refresh-freshness-audit-mobile`
  state: `adaptive dashboard release freshness audit, mobile browser viewport`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `393x852`
  viewport_strategy: `storybook-viewport`
  margin_policy: `trim_only`
  evidence_surface: `page`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  evidence_binding_sha: `68026dd100b38992e5e3480c77e6e4d41377a387`
  evidence_note: 证明正常 393x852 CSS px 移动浏览器视口首屏中，统计卡片保持单列可读，并可继续滚动查看 Release 新鲜度审计区。
  ![Dashboard Release 新鲜度移动证据](./assets/dashboard-release-freshness-mobile.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-task-type-detail--sync-access-refresh-deferred-budget`
  state: `account-level deferred repositories, desktop component surface`
  target_program: `mock-only`
  capture_scope: `element`
  requested_viewport: `1440x900`
  viewport_strategy: `storybook-viewport`
  margin_policy: `require_margin`
  evidence_surface: `component`
  surface_selector: `[data-visual-evidence-surface]`
  target_selector: `[data-visual-evidence-target]`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  evidence_binding_sha: `05a425bf72622b9caa828c84ce7a74c737ef538b`
  evidence_note: 证明任务详情把账户级匿名预算延后的仓库渲染为“已延后 / 预算延后”，计数与逐仓原因清晰，原始 JSON 保持折叠。
  ![仓库刷新延后证据](./assets/repo-refresh-deferred-desktop.png)

## 关系 / Supersede

- supersedes:
  - `subscription-sync` 中“**不新增专门的 repo release 管理后台页面**”这一旧非目标
- related:
  - [subscription-sync](../subscription-sync/SPEC.md)
  - [admin-panel-user-management](../admin-panel-user-management/SPEC.md)
  - [public-metrics-api](../public-metrics-api/SPEC.md)
  - [postgresql-runtime](../postgresql-runtime/SPEC.md)
  - [sqlite-runtime-retirement](../sqlite-runtime-retirement/SPEC.md)

## Related ADRs

- [ADR 0023: PostgreSQL Runtime Authority](../../adr/0023-postgresql-runtime-authority.md)
- [ADR 0026: Account-Level Sync Owns Repository Freshness](../../adr/0026-account-sync-owns-repo-freshness.md)

## 参考

- `docs/product.md`
- `docs/solutions/backend/sqlite-wal-write-transactions.md`
