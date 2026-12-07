# 数据库契约

## users

新增字段：

- `daily_brief_time_zone TEXT NULL`
  - 语义：用户保存的 IANA 时区，例如 `Asia/Shanghai`

兼容字段：

- `daily_brief_local_time TEXT NULL`
  - 仅作为旧数据迁移 / 兼容种子值保留；不再是 owner-facing 配置真相源
- `daily_brief_utc_time TEXT NOT NULL`
  - 仅作为旧数据迁移种子值；新逻辑不再把它作为长期真相源。

## admin_runtime_settings

- `daily_brief_schedule_local_time TEXT NOT NULL DEFAULT '06:00'`
  - 语义：管理员统一配置的自动出报本地整点，格式固定 `HH:00`

## briefs

表语义升级为 brief snapshot，字段：

- `id TEXT PRIMARY KEY`
  - 由引擎按 `<user_id>:<key_date>` 派生，同一 `(user_id, date)` 原位刷新，`id` 与 `created_at` 保持不变。
- `user_id TEXT NOT NULL`
- `date TEXT NOT NULL`
  - snapshot 的 key date：自然日窗口 `[key_date 00:00 本地, key_date+1 00:00 本地)` 的键，同时作为展示日期。
- `window_start_utc TEXT NULL`
- `window_end_utc TEXT NULL`
- `effective_time_zone TEXT NULL`
- `effective_local_boundary TEXT NULL`
- `generation_source TEXT NOT NULL DEFAULT 'legacy'`
  - 词表定义在 `src/briefs.rs::generation_source`，并由 `migrations_pg/0028_brief_generation_source.sql` 的 CHECK（`NOT VALID`）约束新写入：
    `legacy | scheduled | manual | history_recompute | history_recompute_failed | content_refresh | content_refresh_failed | postgres_deterministic`。
  - `postgres_deterministic` 只由已退役的占位执行器写入，保留可读并等待修复批次改写；本运行时不再产生该值。
  - `content_refresh_failed` 与 `history_recompute_failed` 是失败标记：前者由 `brief.refresh_content`（以及 `brief.generate` 的失败路径）写入，并由 `retry.recent_failures` 车道重新入队；后者由 `brief.history_recompute` 写入，由该车道自身的候选谓词在下一轮重新选中。
- `content_markdown TEXT NOT NULL`
- `created_at TEXT NOT NULL`
- `updated_at TEXT NOT NULL`

索引 / 约束：

- `UNIQUE(user_id, date)`（`idx_briefs_user_date_unique`）：一天一条快照，窗口或时区改变时原位刷新同一行，而不是新增第二条。
  `idx_briefs_user_window_unique` 已由 `migrations_pg/0028` 删除；它表达的是与 `briefs.date` 读模型键冲突的第二个唯一性契约。
- `idx_briefs_user_window_end_created_at`
- `idx_briefs_user_date_created_at`

## brief_release_memberships

显式记录 brief 与 release 的关联：

- `brief_id TEXT NOT NULL`
- `release_id INTEGER NOT NULL`
- `release_ts_utc TEXT NOT NULL`
- `ordinal INTEGER NOT NULL`
- `created_at TEXT NOT NULL`

约束：

- `PRIMARY KEY (brief_id, release_id)`
- `FOREIGN KEY (brief_id) REFERENCES briefs(id) ON DELETE CASCADE`
- `FOREIGN KEY (release_id) REFERENCES repo_releases(id) ON DELETE CASCADE`

索引：

- `idx_brief_release_memberships_release_id`
- `idx_brief_release_memberships_brief_ordinal`
