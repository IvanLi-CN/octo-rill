# DB contract

## `repo_releases` (new)

Shared repo-level release cache.

Key columns:

- `id TEXT PRIMARY KEY`
- `repo_id INTEGER NOT NULL`
- `release_id INTEGER NOT NULL UNIQUE`
- `node_id TEXT NULL`
- `tag_name TEXT NOT NULL`
- `name TEXT NULL`
- `body TEXT NULL`
- `html_url TEXT NOT NULL`
- `published_at TEXT NULL`
- `created_at TEXT NULL`
- `is_prerelease INTEGER NOT NULL DEFAULT 0`
- `is_draft INTEGER NOT NULL DEFAULT 0`
- `updated_at TEXT NOT NULL`
- reaction counters:
  - `react_plus1`
  - `react_laugh`
  - `react_heart`
  - `react_hooray`
  - `react_rocket`
  - `react_eyes`

Notes:

- Backfilled from historical user-scoped `releases` with `release_id` de-duplication, keeping the most recently updated row.
- Runtime reads now use `starred_repos + repo_releases`.

## `repo_release_work_items` (new)

Shared repo-level fetch queue.

Key columns:

- `id TEXT PRIMARY KEY`
- `repo_id INTEGER NOT NULL UNIQUE`
- `repo_full_name TEXT NOT NULL`
- `status TEXT NOT NULL`
- `request_origin TEXT NOT NULL`
- `priority INTEGER NOT NULL DEFAULT 0`
- `has_new_repo_watchers INTEGER NOT NULL DEFAULT 0`
- `deadline_at TEXT NOT NULL`
- `last_release_count INTEGER NOT NULL DEFAULT 0`
- `last_candidate_failures INTEGER NOT NULL DEFAULT 0`
- `last_success_at TEXT NULL`
- `error_text TEXT NULL`
- `created_at TEXT NOT NULL`
- `started_at TEXT NULL`
- `finished_at TEXT NULL`
- `updated_at TEXT NOT NULL`
- `runtime_owner_id TEXT NULL`
- `lease_heartbeat_at TEXT NULL`

Indexes:

- queue ordering index on `(status, priority DESC, has_new_repo_watchers DESC, deadline_at ASC, created_at ASC)`
- runtime lease index on `(status, runtime_owner_id, lease_heartbeat_at)`

Notes:

- One repo keeps one deduplicated work item.
- `priority=interactive` beats `priority=system`.
- Runtime lease columns follow the same single-process recovery model as `job_tasks`.

## `repo_release_watchers` (new)

Producer task to shared work-item fan-in table.

Key columns:

- `id TEXT PRIMARY KEY`
- `work_item_id TEXT NOT NULL` (`FK -> repo_release_work_items.id`)
- `task_id TEXT NOT NULL` (`FK -> job_tasks.id`)
- `user_id TEXT NULL` (`FK -> users.id`)
- `origin TEXT NOT NULL`
- `priority INTEGER NOT NULL DEFAULT 0`
- `reason TEXT NOT NULL`
- `is_new_repo INTEGER NOT NULL DEFAULT 0`
- `status TEXT NOT NULL DEFAULT 'pending'`
- `error_text TEXT NULL`
- `created_at TEXT NOT NULL`
- `updated_at TEXT NOT NULL`

Constraints / indexes:

- `UNIQUE(task_id, work_item_id)`
- task status index on `(task_id, status, created_at ASC)`
- work item status index on `(work_item_id, status, created_at ASC)`

Notes:

- `sync.access_refresh` and `sync.subscriptions` both use watchers to attach Release repo demand to shared work items. Star membership reconciliation is specified in [star-sync-reconciliation](../../star-sync-reconciliation/contracts/db.md).
- Watchers are marked `succeeded` immediately when an existing fresh cache is reusable.

## Live tables

### `admin_runtime_settings`

Additional global sync runtime setting:

- `sync_auto_fetch_interval_minutes INTEGER NOT NULL DEFAULT 60`
- `sync_auto_fetch_effective_at TEXT NULL`
- `repo_release_worker_concurrency INTEGER NOT NULL DEFAULT 5`

Notes:

- Valid range is `1-120`.
- The value controls the account-level release and notification sync cadence.
- It is also the aging divisor on `/admin/repos`; saves persist the next strictly-later UTC aligned boundary in `sync_auto_fetch_effective_at`.
- The setting is not user- or account-scoped. Star runtime settings are independent and live in [star-sync-reconciliation](../../star-sync-reconciliation/contracts/db.md).
- `repo_release_worker_concurrency` valid range is `1-32`.
- `repo_release_worker_concurrency` controls active shared repo release worker slots and must not affect scheduler cadence.

### `repo_release_sync_state`

Repo-level GitHub release request state.

Key columns:

- `repo_id INTEGER PRIMARY KEY`
- `etag TEXT NULL`
- `last_modified TEXT NULL`
- `last_success_at TEXT NULL`
- `last_attempt_at TEXT NULL`
- `last_not_modified_at TEXT NULL`
- `last_error_text TEXT NULL`
- `backoff_until TEXT NULL`
- `updated_at TEXT NOT NULL`

Notes:

- `etag` / `last_modified` are used for conditional release requests.
- `304 Not Modified` updates `last_success_at` / `last_not_modified_at` and satisfies waiting watchers.
- `last_success_at`, `last_attempt_at` and `last_error_text` drive the aging, pressure and coverage read model for `/admin/repos` and the public metrics API; deferrals write nothing here.
- retryable timeout/network failures may set `backoff_until` so one slow repo does not consume repeated worker slots in the same short window.

## Historical tables

### `repo_refresh_governance_*`

Retired with [sqlite-runtime-retirement](../../sqlite-runtime-retirement/SPEC.md). `repo_refresh_governance_snapshots`, `repo_refresh_governance_cycles`, `repo_refresh_governance_cycle_members` and `repo_refresh_governance_retention_state` have no writer in the PostgreSQL runtime; the legacy `/api/admin/repos` read path still queries them until the governance read model lands (see [repo-refresh-governance](../../repo-refresh-governance/IMPLEMENTATION.md)). Freshness reads derive from `repo_release_sync_state` above. Imported rows are historical evidence only and become unavailable once the deletion migration lands.

### `releases`

Status:

- retained for migration compatibility / historical data
- no longer part of runtime read or write paths for Release visibility

### `job_tasks`

Relevant task types:

- existing:
  - `sync.starred`
  - `sync.releases`
  - `sync.notifications`
  - `sync.all`
  - `sync.subscriptions`
- new:
  - `sync.access_refresh`

Notes:

- `sync.access_refresh` remains observable through existing `job_tasks` / `job_task_events`.
- Shared repo release fetching itself is stored in `repo_release_work_items`, not as additional `job_tasks`.

## Existing scheduler tables

### `scheduled_task_dispatch_state`

Unchanged responsibility:

- scheduler dedupe state for the account-level release/notification sync bucket and the other scheduled lanes

### `sync_subscription_events`

Unchanged responsibility:

- append-only key-event audit table for subscription sync runs
- `release` phase events now describe attachment / shared queue outcomes rather than user fan-out writes
- `social` / `notifications` phase failures and degradations are also written here so scheduled runs can expose partial-success diagnostics without failing the whole task
