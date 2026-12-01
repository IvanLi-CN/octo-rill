# HTTP / Job contract

## `GET /api/me`

Response shape:

```json
{
  "user": {
    "id": "usr_xxx",
    "github_user_id": 30215105,
    "login": "IvanLi-CN",
    "name": "Ivan Li",
    "avatar_url": null,
    "email": null,
    "is_admin": true
  },
  "access_sync": {
    "task_id": "task_xxx",
    "task_type": "sync.access_refresh",
    "event_path": "/api/tasks/task_xxx/events",
    "reason": "first_visit"
  }
}
```

Notes:

- `access_sync.reason` uses `first_visit | inactive_over_1h | reused_inflight | none`.
- `task_id / task_type / event_path` are `null` when `reason=none`.
- `GET /api/me` decides whether to create or reuse `sync.access_refresh` by comparing the pre-touch `last_active_at` against the fixed 1-hour access window.

## `GET /api/admin/jobs/sync/runtime-config`

Response shape:

```json
{
  "sync_auto_fetch_interval_minutes": 10,
  "sync_auto_fetch_effective_at": "2026-04-27T08:30:00Z",
  "retry_recent_failures_interval_minutes": 10,
  "repo_release_worker_concurrency": 5,
  "recent_sync_tasks": [
    {
      "id": "task_xxx",
      "status": "succeeded",
      "source": "api.me",
      "duration_ms": 630000,
      "created_at": "2026-04-27T08:20:00Z",
      "started_at": "2026-04-27T08:20:02Z",
      "finished_at": "2026-04-27T08:30:30Z"
    }
  ]
}
```

Notes:

- `sync_auto_fetch_interval_minutes` is global, admin-only, and clamped by validation to `1-120`, defaulting to `60`; it controls the account-level `sync.releases` and `sync.notifications` cadence and is the aging divisor on `/admin/repos`. Star cadence is defined by [star-sync-reconciliation](../../star-sync-reconciliation/contracts/http-apis.md).
- `sync_auto_fetch_effective_at` is nullable when no pending interval change exists; otherwise it is the next strictly-later UTC epoch-aligned boundary.
- `retry_recent_failures_interval_minutes` is global, admin-only, and clamped by validation to `1-120`, defaulting to `10`.
- `repo_release_worker_concurrency` is global, admin-only, clamped by validation to `1-32`, and defaults to `5`.
- `repo_release_worker_concurrency` controls active shared repo release worker slots only; it does not change the account sync cadence.
- `recent_sync_tasks` returns the newest five tasks in the current sync group (`sync.releases` and `sync.notifications` under the PostgreSQL runtime; `sync.subscriptions` in imported history is excluded). Skipped tasks are included and expose `skipped: true` so the settings list can label them.
- `duration_ms` is `finished_at - created_at` for each listed task and `null` while the task has no `finished_at`.

## `PATCH /api/admin/jobs/sync/runtime-config`

Status: the PostgreSQL runtime serves both `GET` and `PATCH` for this path; `PATCH` writes the submitted settings in one `UPDATE` and returns the same shape as `GET`. `repo_refresh_system_budget_per_window` is still accepted for compatibility but has no scheduling consumer and is removed with the retirement batch.

Request shape:

```json
{
  "sync_auto_fetch_interval_minutes": 10,
  "retry_recent_failures_interval_minutes": 10,
  "repo_release_worker_concurrency": 16
}
```

`sync_auto_fetch_interval_minutes` is optional. Omit it when changing retry, daily brief, webhook, worker, or freshness settings so the pending sync effective time is preserved.

Behavior:

- `sync_auto_fetch_interval_minutes` must be between `1` and `120`.
- When present, `sync_auto_fetch_interval_minutes` becomes effective only at the returned `sync_auto_fetch_effective_at` boundary; the scheduler does not catch up before it.
- `retry_recent_failures_interval_minutes`, when present, must be between `1` and `120`.
- `repo_release_worker_concurrency`, when present, must be between `1` and `32`.
- All fields present in one PATCH must be persisted atomically in one database transaction; omitted fields remain unchanged, and a failed write leaves the entire patch unapplied.
- The successful response's setting fields are read from that same transaction, so the submitted values and `sync_auto_fetch_effective_at` cannot be mixed with a concurrent PATCH.
- If lock contention on the settings row stays unresolved after bounded retries, the response is HTTP `503` with `error.code = "database_busy"` and `Retry-After: 1`.
- The response uses the same shape as `GET /api/admin/jobs/sync/runtime-config`.
- Task detail links reuse `GET /api/admin/jobs/realtime/{task_id}`.
- Response shape matches the admin realtime task detail contract used by Admin Jobs.

## `GET /api/admin/jobs/realtime?task_type=sync.subscriptions`

Behavior:

- Admin only.
- Returns the existing paginated task list shape, filtered to `sync.subscriptions`; the PostgreSQL runtime never writes this task type.
- Task-detail and direct history reads may use this filter; the subscription list itself uses `GET /api/admin/jobs/subscriptions/runs`.

## `GET /api/admin/jobs/subscriptions/runs`

Behavior:

- Admin only.
- Groups `sync.releases` and `sync.notifications` by the payload `schedule_key` into one item per scheduler run.
- A task without `schedule_key` (manual trigger) is its own item, keyed by task id.
- Normalizes imported `sync.subscriptions` rows into the same item shape and orders them together with the grouped runs, so the response is one continuous history rather than separate migration-era lists.
- Accepts `page` and `page_size` (`1-100`, default `20`) and returns `items`, `page`, `page_size`, `total`. Out-of-range values are clamped and the clamped values are echoed; an overflowing `page` returns `400` with `{"code":"bad_request"}`.
- Runs are ordered newest first by `created_at`, tie-broken by the run key (`schedule_key`, keyless task id, or imported task id) descending.
- Each item exposes `schedule_key`, `created_at`, `finished_at`, `status`, `users`, `releases`, `notifications`, and the grouped task rows.
- `created_at` is the earliest task `created_at`. `finished_at` is the latest task `finished_at` and is `null` while the run is `queued` or `running`.
- `users` for a grouped run is the number of distinct task `user_id`s. For an imported row it is `collect.total_users`, falling back to `star.total_users`, `social.total_users`, then `notifications.total_users`, or `0` when none is present.
- `status` for a grouped `sync.releases` / `sync.notifications` run is `running` while any task runs, `queued` while none run and at least one task is queued, `failed` when every task failed or was cancelled, `partial` when only some failed or were cancelled, otherwise `succeeded`.
- `status` for an imported `sync.subscriptions` row additionally yields `skipped` when `result_json.skipped=true`; otherwise it is `partial` when the task succeeded but `critical_events > 0`, `release.failed_repos > 0`, `social.failed_users > 0`, or `notifications.failed_users > 0`, and `failed` / `running` / `queued` follow the task status. Thus `partial` is not limited to task-level failures.
- `releases` aggregates `tasks`, `succeeded`, `failed`, `running`, `repositories`, `releases`, `failed_repositories`, and `degraded_tasks`; `notifications` aggregates `tasks`, `succeeded`, `failed`, `running`, and `notifications`. Grouped-run counters only accumulate from succeeded tasks; imported rows read the counters from `result_json` and always expose them. Imported `succeeded` and `skipped` rows both count in `succeeded`; an imported run reports `degraded_tasks=1` when `release.failed_repos > 0`.
- Task rows expose `id`, `task_type`, `status`, `user_id`, timestamps, and `error_message`; `user_id` is `null` for imported rows and `error_message` is nullable. Grouped-run task rows expose the per-task `repositories` / `releases` / `notifications` counters only when the task succeeded; imported task rows always expose them.

## `/admin/jobs/subscriptions`

Route behavior:

- Admin-only SPA route.
- Shows one continuous run history from `GET /api/admin/jobs/subscriptions/runs`, including normalized imported `sync.subscriptions` rows.
- `sync.releases` / `sync.notifications` task rows open the shared task detail drawer (`/admin/jobs/tasks/{task_id}?from=subscriptions`); `sync.subscriptions` task rows open `/admin/jobs/subscriptions/{task_id}`.
- Shares `GET/PATCH /api/admin/jobs/sync/runtime-config` with the scheduled tab for the settings button.
- The shared settings dialog makes the account-level sync interval the only editable subscription control; the scheduled task dialog shows a read-only summary and link, while `retry.recent_failures` remains separately editable.

## `/admin/jobs/subscriptions/{task_id}`

Route behavior:

- Admin-only SPA route for an imported `sync.subscriptions` task.
- Uses `GET /api/admin/jobs/realtime/{task_id}` for the workflow detail data.
- Renders a full-page workflow view with stage progress, worker/work-item summaries, failure causes, recent events, related child/LLM work, and the same runtime settings entry as the list page.

## `GET /api/tasks/{task_id}/events`

Behavior:

- Authenticated user only.
- Only the task owner (`job_tasks.requested_by`) can subscribe.
- Returns task events as SSE.

Event payload contract:

- `task.running`
  - Marks the task as accepted and actively running before the first business-stage progress event arrives.
  - Dashboard warmup UI should show `后台任务已启动 / 正在准备 Star 阶段` with `0/4` until `task.progress(stage=star_refreshed)` lands.
- `task.progress`
  - `stage=star_refreshed`
  - `stage=release_attached`
  - `stage=release_summary`
  - `stage=social_summary`
  - `stage=notifications_summary`
- `task.completed`

## `POST /api/sync/all`

Behavior:

- Authenticated user only.
- `return_mode=task_id|sse` enqueues `sync.access_refresh`.
- `return_mode=sync` runs `sync.starred + sync.releases` inline.
- `sync.access_refresh` covers `Star + Release + social + Inbox`.
- `return_mode=sync` remains the legacy inline path; owner-facing Dashboard and scheduler flows use task-based sync so progress can be observed.

## `POST /api/sync/releases`

Behavior change:

- Still user-scoped.
- No longer performs per-user GitHub Release fan-out writes.
- Instead it attaches the current user's starred repos to the shared repo release queue and waits for shared outcomes.

Result shape:

```json
{
  "repos": 42,
  "releases": 133
}
```

Notes:

- `repos` is the number of visible starred repos attached to shared release demand.
- `releases` is the summed shared release count from the satisfied work items.

## `sync.access_refresh` task payload / result

Payload (`job_tasks.payload_json`):

```json
{
  "user_id": "usr_xxx"
}
```

Result (`job_tasks.result_json`):

```json
{
  "starred": {
    "repos": 42
  },
  "release": {
    "repos": 42,
    "releases": 133,
    "reused_running": 6,
    "reused_fresh": 19,
    "queued": 17,
    "failed": 0
  },
  "social": {
    "repo_stars": 48,
    "followers": 19,
    "events": 67
  },
  "social_error": null,
  "notifications": {
    "notifications": 192,
    "since": "2026-03-06T14:20:00Z"
  },
  "notifications_error": null
}
```

Notes:

- `social_error` and `notifications_error` are optional best-effort error strings.
- A transient social / Inbox failure does not fail `sync.access_refresh`; the task still completes with the successful Star / Release data it already collected.

## `sync.subscriptions` task payload / result

Payload (`job_tasks.payload_json`):

```json
{
  "trigger": "schedule",
  "schedule_key": "2026-03-06T14:30"
}
```

Result (`job_tasks.result_json`):

```json
{
  "skipped": false,
  "skip_reason": null,
  "star": {
    "total_users": 12,
    "succeeded_users": 11,
    "failed_users": 1,
    "total_repos": 340
  },
  "release": {
    "total_repos": 128,
    "succeeded_repos": 123,
    "failed_repos": 5,
    "candidate_failures": 7
  },
  "social": {
    "total_users": 11,
    "succeeded_users": 9,
    "failed_users": 2,
    "repo_stars": 48,
    "followers": 19,
    "events": 67
  },
  "notifications": {
    "total_users": 11,
    "succeeded_users": 10,
    "failed_users": 1,
    "notifications": 192
  },
  "releases_written": 1840,
  "critical_events": 6
}
```

Updated semantics:

- `release` summary now reflects linked shared repo release work items instead of inline repo fetch fan-out.
- `releases_written` now represents shared release rows observed from the satisfied repo work items.
- `social` summarizes post-release social activity refresh across all Star-succeeded users.
- `notifications` summarizes post-release Inbox refresh across all Star-succeeded users.
- `sync.subscriptions` still completes as a single task even when individual social / Inbox users fail; those failures are surfaced through `sync_subscription_events`, `recent_events`, and partial business outcome diagnostics.

## `GET /api/admin/jobs/realtime/{task_id}`

Response changes:

- `task_type=sync.subscriptions` remains under `diagnostics.sync_subscriptions`.
- `task_type=sync.access_refresh` now exposes `diagnostics.sync_access_refresh`, including task-log availability plus Star failure classification (`error_kind`, `error_stage`, `elapsed_ms`, `timeout_ms`, `http_status`, `error_chain` when available).

Notes:

- Existing admin diagnostics stay compatible while adding `social` / `notifications` sections for `sync.subscriptions`, and Star failure diagnostics for `sync.access_refresh`.
- When `result_json` is not available yet for a running `sync.subscriptions` task, `diagnostics.sync_subscriptions` is derived from the task's current `task.progress` events so the workflow detail can show live stage totals before completion.
- When `sync.access_refresh` fails before `star_refreshed`, the detail response should still expose the failure classification from `task.progress(stage=star_failed)` even though `result_json` is absent.

## `GET /api/admin/jobs/realtime/{task_id}/log`

Behavior:

- Admin only.
- Supported for `sync.subscriptions` and `sync.access_refresh`.
- Returns the task run log as downloadable `application/x-ndjson`.
- `404 not_found` when the task does not exist or has no log file.
