# 实现状态（Release 日报内容格式 V2 与历史快照修复）

## 当前状态

- Lifecycle: active
- Implementation: V2 格式、统一结构化阅读消费、历史刷新与 PostgreSQL 原生生成引擎已接入；内容合同（结构、canonical 校验、润色 prompt）由 `src/brief_content.rs` 单点持有，生成引擎为 `src/postgres_brief.rs`。
- Created: 2026-04-16
- Last: 2026-12-07
- Summary: 日报生成迁入 PostgreSQL 运行时：自然日窗口按 payload/快照/用户偏好解析，release 要点复用 `polishing` 投影，`## 获星与关注` 常驻并补空态，快照与 memberships 同事务写入；整篇润色走 `brief_polishing` 全局 pipeline。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## 内容规则实现缺口

日报窗口、快照和历史重算继续由本主题维护；Release 正文的差异分析、ready 消费、状态区分、来源行移除与机器材料边界已由 [统一阅读内容实现状态](../release-reading-content/IMPLEMENTATION.md) 接入，集成验证仍以该主题验收为准。

日报生成不再依赖不可达的 `src/ai.rs`：V2 结构、canonical 校验、空态与润色规则在 `src/brief_content.rs`，两条引擎（legacy 与 PostgreSQL）共用同一实现；`src/ai.rs` 仍保留 SQLite 侧的快照写入与历史重算代码，其退役由 [sqlite-runtime-retirement](../sqlite-runtime-retirement/SPEC.md) 拥有。

实现口径：

- `brief.refresh_content` 的候选扫描按 `created_at` 递增、单批最多 `REPAIR_BATCH × REPAIR_SCAN_FACTOR` 行，并以 `migrations_pg/0029_brief_refresh_cursor.sql` 的游标跨运行前进：一轮走到表尾后从头重开，被修复预算截断的一页只推进到本批已处理末行，不跳过未处理行。整轮耗时与候选表规模成正比（每次 lane 批 100 行候选、最多修复 25 条）。`created_at` 作游标键的原因是不会被原位刷新改变；`brief.history_recompute` 无游标，其候选谓词本身会把已处理行移出集合。
- Release 的旧形态摘要变体（`smart`，payload 无 `reading`）已按 [ADR 0030](../../adr/0030-release-reading-v2-only.md) 退役：运行时不再写它，且未终态的存量工作项由 recovery loop 的全局扫描置为 `superseded`（领取谓词本身也拒绝该变体，因此不依赖扫描时点），读侧不再回退到它。日报只按 V2 消费：原文未陈述变化的 Release 输出最简发布记录（无子要点、无处理标签），原文陈述了变化但结果无法消费时保留「阅读内容格式不兼容」。公告的 `smart` 是公告侧当前唯一产物，不随之退役。

## 文档更新（Docs to Update）

- `docs/product.md`: 日报内容结构改为 `项目更新 + 获星与关注`
- `docs/product.md`: 日报 release 要点默认中文倾向、release_smart 复用与 AI 失败兜底口径
- `docs/product.md`: related GitHub URL 的裸地址存储与共享 Markdown 紧凑展示规则
- `web/src/components/Markdown.tsx`: GitHub PR / Issue / commit / release / compare 裸链接压缩与行号片段
- `web/src/components/Markdown.stories.tsx`: 共享 Markdown autodocs 与裸链接交互覆盖
- `docs/specs/README.md`: 登记本 spec，收口后写入 PR 号与状态
- `docs/specs/release-daily-brief-v2/SPEC.md`: 同步实现状态、视觉证据、release_smart 复用语义与验证结果

## 计划资产（Plan assets）

- Directory: `docs/specs/release-daily-brief-v2/assets/`
- In-plan references: `![...](./assets/<file>.png)`
- Visual evidence source: Storybook docs / canvas

## 资产晋升（Asset promotion）

None

## 实现里程碑（Milestones / Delivery checklist）

- [x] M1: 新建 spec 并冻结日报 V2 / 历史修复 contract。
- [x] M2: 后端生成链路升级为 V2 正文，并补齐短链接 / fence 清洗 / 原位刷新。
- [x] M3: 内容刷新任务、admin diagnostics 与相关回归测试落地。
- [x] M4: Storybook、文档、视觉证据与快车道收口完成。
- [x] M5: 日报 summary / polish prompt 补齐默认简体中文契约；AI 不可用或 parse failed 时使用中文提示式 fallback，避免直接复用原始 release notes bullet。
- [x] M6: 日报 release 要点复用 `release_smart` 的 valuable / compare fallback 语义，低信息 release 不再补伪摘要。
- [x] M7: related links 改为裸 GitHub URL canonical contract；共享 Markdown 覆盖 compare、编码 ref、行号片段、自定义标题与长外链。
- [x] M8: 日报生成迁入 PostgreSQL 原生引擎（`src/postgres_brief.rs`）：窗口、真实数据源（`repo_releases` + `user_release_visible_repos`）、smart 投影复用、社交章节与空态、memberships 同事务写入；`brief.refresh_content` / `brief.history_recompute` 成为 PG 执行器与调度 lane；整篇润色接入 `brief_polishing` 全局 pipeline；`generation_source` 词表单点化并由迁移 CHECK 约束。
- [x] M9: Release 阅读内容收敛为 V2-only（[ADR 0030](../../adr/0030-release-reading-v2-only.md)）：admission 不再投旧形态摘要变体，未终态的存量工作由 recovery loop 的全局扫描回收，受众变体集合不再回退到它；“无有效变更信息”由发布文本的同一判据得出，不再挂处理标签。

## 验证结果

### Verification results

Rust（仓库自带门槛）：

- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test --bin octo-rill` → `1324 passed; 1 failed; 31 ignored`（变基到最新 `main` 后）。那一例失败是 legacy SQLite 计时类用例的满负载抖动（先后见 `sync::tests::social_activity_snapshot_preserves_committed_events_when_later_chunk_fails` 与 `search::tests::production_sized_fts_maintenance_benchmark`），单独重跑即通过，与本次改动无关。
- `TEST_PG_TASKS_URL=… TEST_PG_TRANSLATE_URL=… cargo test --bin octo-rill -- --ignored` → `31 passed; 0 failed`（含变基带入的 `main` 侧用例），含 `postgres_brief::tests::postgres_brief_generation_writes_window_social_and_memberships`（导入快照按存储 id 重建 memberships）与 `postgres_content::tests::postgres_brief_polish_admission_is_idempotent`。
- 读接受探针 `scripts/pg_read_acceptance_ci.py`（隔离 PostgreSQL 18）：`63 passed; 0 failed; 7 not_run`（7 条为 CI 同样标记为不可运行的 OAuth 路由）。
- 迁移阶梯：在隔离 PostgreSQL 18 上按序应用 `migrations_pg/0001…0029` 成功（29 条，最新版本 29）；`briefs_generation_source_check` 存在且 `convalidated = f`，`idx_briefs_user_window_unique` 已删除，`generation_source` 的八个词表取值全部写入成功而 `nonsense` 被该 CHECK 拒绝；四个 pipeline CHECK 与三个 `canonical_resource_type` CHECK 均放宽为含 `brief_polishing` / `brief`（`NOT VALID`）。

Web：

- `python3 scripts/generate_task_catalogue.py`（`--check` 一致）
- `cd web && bun run lint`
- `cd web && bun run build`
- `cd web && bun run storybook:build`
- 未在本机重跑 Playwright E2E 与 Storybook 交互测试：本改动不触及组件与故事（日报正文由后端数据驱动），`ci.yml` 已按既有流程拥有这些验证。

## 变更记录

- 2026-12-07: Release 阅读内容只保留 V2（[ADR 0030](../../adr/0030-release-reading-v2-only.md)）：停止新增旧形态摘要变体、读侧不再回退，日报的“无有效变更信息”改由发布文本判据得出。
- 2026-12-07: `brief.refresh_content` 改为游标扫描（`migrations_pg/0029_brief_refresh_cursor.sql`）：一轮走到表尾后从头重开，不再只覆盖最旧批次。
- 2026-12-06: 日报生成迁入 PostgreSQL 原生引擎；内容合同抽到 `src/brief_content.rs` 双引擎共用；`## 获星与关注` 常驻并补空态；窗口/数据源/memberships/`generation_source` 词表与修复车道按 [ADR 0029](../../adr/0029-postgres-native-daily-brief.md) 收敛。
- 2026-07-19: 日报 release 要点改为复用 `release_smart`，低信息 release 不再生成伪摘要，历史 brief refresh 继续原位修复。
