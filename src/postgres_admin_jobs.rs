//! PostgreSQL reads for the administrator job center.
//!
//! The legacy SQLite runtime in `api.rs` and `jobs.rs` remains the behavioural
//! reference for this surface. The overview reports the six KPI counters, the
//! task list keeps its `task_group` filter, exact total and pagination
//! contract, and `/api/admin/jobs/events` is a real SSE stream. This module
//! implements the same contract directly against the PostgreSQL pool.

use std::{
    collections::{BTreeSet, HashMap},
    convert::Infallible,
    path::Path,
    time::Duration,
};

use async_stream::stream;
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use tokio::time::sleep;
use tower_sessions::Session;
use tracing::warn;

use crate::{
    admin_job_groups::{self, AdminJobTaskLane},
    jobs::{STATUS_CANCELED, STATUS_FAILED, STATUS_QUEUED, STATUS_RUNNING, STATUS_SUCCEEDED},
    postgres_server::{PostgresServerState, require_admin},
    postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
};

const DEFAULT_PAGE_SIZE: i64 = 20;
const MAX_PAGE_SIZE: i64 = 100;
const STREAM_POLL_INTERVAL: Duration = Duration::from_millis(500);
const STREAM_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(8);
/// TEXT-timestamp event sources are sampled every 4th job-event tick (2s).
const STREAM_TEXT_SOURCE_TICK_INTERVAL: u64 = 4;
const STREAM_BATCH_LIMIT: i64 = 200;
const SYNC_SUBSCRIPTION_EVENT_LIMIT: usize = 20;

/// `result_json` is JSON text written by the job center. Only a value that
/// PostgreSQL can parse as JSONB, and whose `skipped` member is a valid
/// boolean, counts as skipped; anything else degrades to `false`.
const SKIPPED_EXPRESSION: &str = r#"CASE
    WHEN pg_input_is_valid(result_json, 'jsonb')
     AND jsonb_typeof(result_json::jsonb -> 'skipped') = 'boolean'
    THEN (result_json::jsonb -> 'skipped')::boolean
    WHEN pg_input_is_valid(result_json, 'jsonb')
     AND pg_input_is_valid(result_json::jsonb ->> 'skipped', 'boolean')
    THEN (result_json::jsonb ->> 'skipped')::boolean
    ELSE FALSE
END"#;

/// Whether the user's local schedule has reached today's generation time.
///
/// The scheduler enqueues the slot when the user's clock reaches `local_time`;
/// before that the brief is not due yet, so the user is not owed one
/// (REQ-OBS-007). `key_date_for_now` always yields yesterday, so the window end
/// alone cannot express this.
fn brief_is_due(preferences: &crate::briefs::DailyBriefPreferences, now: DateTime<Utc>) -> bool {
    let Ok(reference_local) =
        crate::briefs::convert_daily_brief_utc_to_local(&preferences.time_zone, now)
    else {
        return false;
    };
    let Ok(scheduled_local) = crate::briefs::resolve_daily_brief_local_datetime(
        &preferences.time_zone,
        chrono::NaiveDateTime::new(reference_local.date_naive(), preferences.local_time),
    ) else {
        return false;
    };
    scheduled_local.with_timezone(&Utc) <= now
}

fn database_error(error: sqlx::Error, operation: &'static str) -> Response {
    warn!(%error, operation, "PostgreSQL job center read failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"code": "database_error"})),
    )
        .into_response()
}

fn require_admin_response(status: StatusCode) -> Response {
    (status, Json(json!({"code": "admin_required"}))).into_response()
}

// ---------------------------------------------------------------- overview

fn legacy_task_types() -> Vec<&'static str> {
    admin_job_groups::LEGACY_TASK_TYPES
        .iter()
        .map(|legacy| legacy.task_type)
        .collect()
}

pub(super) async fn overview(
    State(state): State<PostgresServerState>,
    session: Session,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    let since = Utc::now() - chrono::Duration::hours(24);
    let pool = &state.runtime.pool;
    // Keep the four counters as separate statements: the per-status 24h windows
    // can then use the partial `(status, finished_at)` index, which a single
    // aggregate over `FILTER` clauses can never do.
    let counts = async {
        let queued = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.job_tasks
             WHERE status = 'queued' AND task_type <> ALL($1)",
        )
        .bind(legacy_task_types())
        .fetch_one(pool)
        .await?;
        let running = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.job_tasks
             WHERE status = 'running' AND task_type <> ALL($1)",
        )
        .bind(legacy_task_types())
        .fetch_one(pool)
        .await?;
        let failed_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.job_tasks
             WHERE status = 'failed' AND finished_at IS NOT NULL AND finished_at >= $1
               AND task_type <> ALL($2)",
        )
        .bind(since)
        .bind(legacy_task_types())
        .fetch_one(pool)
        .await?;
        let succeeded_24h = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM public.job_tasks
             WHERE status = 'succeeded' AND finished_at IS NOT NULL AND finished_at >= $1
               AND task_type <> ALL($2)",
        )
        .bind(since)
        .bind(legacy_task_types())
        .fetch_one(pool)
        .await?;
        Ok::<_, sqlx::Error>((queued, running, failed_24h, succeeded_24h))
    }
    .await;
    match counts {
        Ok((queued, running, failed_24h, succeeded_24h)) => {
            let now = Utc::now();
            let queues = collect_queue_view(pool, &state, since, now).await;
            Json(json!({
                "queued": queued,
                "running": running,
                "failed_24h": failed_24h,
                "succeeded_24h": succeeded_24h,
                "generated_at": now.to_rfc3339(),
                "queues": queues,
            }))
            .into_response()
        }
        Err(error) => database_error(error, "admin jobs overview"),
    }
}

/// One queue-depth source for a single consumer group.
#[derive(Debug, Serialize)]
pub(crate) struct AdminJobQueueSource {
    pub(crate) source: &'static str,
    /// `ok` or `unavailable`. An unavailable source's counts are meaningless:
    /// readers must not treat them as "no work".
    pub(crate) state: &'static str,
    /// Set once a task factory can report eligible-but-unplanned work.
    pub(crate) awaiting_plan: Option<i64>,
    pub(crate) queued: i64,
    pub(crate) running: i64,
    /// Set once the runtime produces that state.
    pub(crate) awaiting_session: Option<i64>,
    pub(crate) blocked: Option<i64>,
}

impl AdminJobQueueSource {
    fn ok(source: &'static str) -> Self {
        Self {
            source,
            state: "ok",
            awaiting_plan: None,
            queued: 0,
            running: 0,
            awaiting_session: None,
            blocked: None,
        }
    }

    fn unavailable(source: &'static str) -> Self {
        Self {
            state: "unavailable",
            ..Self::ok(source)
        }
    }
}

/// Queue depth for one consumer group, in the shape the job center renders.
#[derive(Debug, Serialize)]
pub(crate) struct AdminJobQueueView {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) oldest_wait_seconds: Option<i64>,
    pub(crate) failed_24h: Option<i64>,
    pub(crate) sources: Vec<AdminJobQueueSource>,
}

/// Job-task depth per consumer group.
#[derive(Debug, Default, Clone)]
struct ConsumerGroupTaskCounts {
    queued: i64,
    running: i64,
    awaiting_session: i64,
    oldest_queued: Option<DateTime<Utc>>,
}

const STAR_EPOCH_STATUS_SQL: &str = "SELECT status, COUNT(*)::bigint FROM public.star_sync_epochs \
     WHERE status IN ('queued', 'running') GROUP BY status";
const RELEASE_WORK_ITEM_STATUS_SQL: &str = "SELECT w.status, COUNT(*)::bigint \
     FROM public.repo_release_work_items w \
     WHERE w.status IN ('pending', 'running', 'deferred') \
       AND ( \
         w.status <> 'running' \
         OR w.runtime_owner_id IS NULL \
         OR NOT EXISTS ( \
           SELECT 1 FROM public.job_tasks t \
           WHERE t.id = w.runtime_owner_id AND t.status = 'running' \
         ) \
       ) \
     GROUP BY w.status";
const CONTENT_WORK_STATUS_SQL: &str = "SELECT status, COUNT(*)::bigint FROM public.content_work_items \
     WHERE pipeline IN ('polishing', 'brief_polishing') \
       AND status IN ('queued', 'running', 'awaiting_session', 'blocked_config', 'deferred_provider') \
     GROUP BY status";

/// Asset the queue view for every declared consumer group.
///
/// Each source keeps its own availability: a failing side query must not turn
/// the whole view into zeros.
pub(crate) async fn collect_queue_view(
    pool: &PgPool,
    state: &PostgresServerState,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Vec<AdminJobQueueView> {
    let job_tasks = load_group_task_counts(pool).await;
    let failures = load_group_24h_failures(pool, since).await;
    let epochs = load_status_counts(pool, STAR_EPOCH_STATUS_SQL).await;
    let release_items = load_status_counts(pool, RELEASE_WORK_ITEM_STATUS_SQL).await;
    let backoff = load_repo_release_backoff(pool).await;
    let content = load_status_counts(pool, CONTENT_WORK_STATUS_SQL).await;
    let brief_backlog = load_brief_backlog(
        pool,
        state.auth_ext.default_daily_brief_time_zone.as_str(),
        state.auth_ext.default_daily_brief_local_time,
        now,
    )
    .await;
    let job_tasks_ok = job_tasks.is_ok();

    let mut views = Vec::new();
    for group in admin_job_groups::consumer_groups() {
        let counts = job_tasks
            .as_ref()
            .ok()
            .and_then(|map| map.get(group.key))
            .cloned()
            .unwrap_or_default();
        // A failed aggregate is unavailable (REQ-OBS-005); a successful one that
        // has no row for this group means zero failures, which is a real value.
        let failed_24h = failures
            .as_ref()
            .ok()
            .map(|map| map.get(group.key).copied().unwrap_or(0));
        let mut sources = Vec::new();
        if job_tasks_ok {
            let mut job_source = AdminJobQueueSource::ok("job_tasks");
            job_source.queued = counts.queued;
            job_source.running = counts.running;
            // The runtime parks a task here when no model session could be
            // granted, so this source can report the state for real.
            job_source.awaiting_session = Some(counts.awaiting_session);
            sources.push(job_source);
        } else {
            sources.push(AdminJobQueueSource::unavailable("job_tasks"));
        }
        match group.key {
            "star" => sources.push(status_source(
                "star_sync_epochs",
                &epochs,
                "queued",
                "running",
                &[],
                None,
            )),
            "release" => {
                sources.push(status_source(
                    "repo_release_work_items",
                    &release_items,
                    // `deferred` is the ledger's only waiting state: the runtime
                    // never writes `pending`, and a deferred row waits for the
                    // upstream budget rather than for a claim slot.
                    "deferred",
                    "running",
                    &[],
                    None,
                ));
                sources.push(backoff_source(&backoff));
            }
            "brief" => sources.push(backlog_source(&brief_backlog)),
            "polish" => sources.push(status_source(
                "content_work_items",
                &content,
                "queued",
                "running",
                // A configuration or provider block is not runnable work: it
                // waits on a condition, not on a claim slot.
                &["blocked_config", "deferred_provider"],
                Some("awaiting_session"),
            )),
            _ => {}
        }
        views.push(AdminJobQueueView {
            key: group.key,
            label: group.label,
            oldest_wait_seconds: counts
                .oldest_queued
                .map(|oldest| (now - oldest).num_seconds().max(0)),
            failed_24h,
            sources,
        });
    }
    views
}

fn status_source(
    source: &'static str,
    counts: &Result<HashMap<String, i64>, sqlx::Error>,
    queued_key: &str,
    running_key: &str,
    blocked_keys: &[&str],
    awaiting_session_key: Option<&str>,
) -> AdminJobQueueSource {
    let Ok(counts) = counts else {
        return AdminJobQueueSource::unavailable(source);
    };
    let mut entry = AdminJobQueueSource::ok(source);
    entry.queued = counts.get(queued_key).copied().unwrap_or(0);
    entry.running = counts.get(running_key).copied().unwrap_or(0);
    if !blocked_keys.is_empty() {
        entry.blocked = Some(
            blocked_keys
                .iter()
                .map(|key| counts.get(*key).copied().unwrap_or(0))
                .sum(),
        );
    }
    if let Some(key) = awaiting_session_key {
        entry.awaiting_session = Some(counts.get(key).copied().unwrap_or(0));
    }
    entry
}

fn backoff_source(backoff: &Result<i64, sqlx::Error>) -> AdminJobQueueSource {
    match backoff {
        Ok(total) => {
            // Repositories inside a durable backoff window: their refresh work
            // is known and waiting, which is what "queued" means here.
            let mut entry = AdminJobQueueSource::ok("repo_release_backoff");
            entry.queued = *total;
            entry
        }
        Err(_) => AdminJobQueueSource::unavailable("repo_release_backoff"),
    }
}

fn backlog_source(backlog: &Result<i64, sqlx::Error>) -> AdminJobQueueSource {
    match backlog {
        Ok(total) => {
            // Users who are owed a brief are eligible work no task has been planned
            // for yet, which is what the awaiting-plan segment means.
            let mut entry = AdminJobQueueSource::ok("briefs_backlog");
            entry.awaiting_plan = Some(*total);
            entry
        }
        Err(_) => AdminJobQueueSource::unavailable("briefs_backlog"),
    }
}

async fn load_group_task_counts(
    pool: &PgPool,
) -> Result<HashMap<&'static str, ConsumerGroupTaskCounts>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, String, i64, Option<DateTime<Utc>>)>(
        "SELECT task_type, status, COUNT(*)::bigint, MIN(created_at)
         FROM public.job_tasks
         WHERE status IN ('queued', 'running', 'awaiting_session')
         GROUP BY task_type, status",
    )
    .fetch_all(pool)
    .await?;
    Ok(merge_group_task_counts(rows))
}

/// Fold `(task_type, status, total, oldest_created_at)` rows into group depth.
///
/// A type outside every group is imported history: readable in the job center,
/// but never current queue depth.
fn merge_group_task_counts(
    rows: Vec<(String, String, i64, Option<DateTime<Utc>>)>,
) -> HashMap<&'static str, ConsumerGroupTaskCounts> {
    let mut counts: HashMap<&'static str, ConsumerGroupTaskCounts> = HashMap::new();
    for (task_type, status, total, oldest) in rows {
        let Some(group) = admin_job_groups::consumer_group_for_task_type(&task_type) else {
            continue;
        };
        let entry = counts.entry(group.key).or_default();
        match status.as_str() {
            "queued" => {
                entry.queued += total;
                entry.oldest_queued = match (entry.oldest_queued, oldest) {
                    (Some(current), Some(candidate)) => Some(current.min(candidate)),
                    (None, Some(candidate)) => Some(candidate),
                    (current, None) => current,
                };
            }
            "running" => entry.running += total,
            "awaiting_session" => entry.awaiting_session += total,
            _ => {}
        }
    }
    counts
}

async fn load_group_24h_failures(
    pool: &PgPool,
    since: DateTime<Utc>,
) -> Result<HashMap<&'static str, i64>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT task_type, COUNT(*)::bigint
         FROM public.job_tasks
         WHERE status = 'failed' AND finished_at IS NOT NULL AND finished_at >= $1
         GROUP BY task_type",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(merge_group_failures(rows))
}

fn merge_group_failures(rows: Vec<(String, i64)>) -> HashMap<&'static str, i64> {
    let mut failed: HashMap<&'static str, i64> = HashMap::new();
    for (task_type, total) in rows {
        let Some(group) = admin_job_groups::consumer_group_for_task_type(&task_type) else {
            continue;
        };
        *failed.entry(group.key).or_insert(0) += total;
    }
    failed
}

async fn load_status_counts(
    pool: &PgPool,
    sql: &'static str,
) -> Result<HashMap<String, i64>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, i64)>(sql)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

async fn load_repo_release_backoff(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint FROM public.repo_release_sync_state
         WHERE backoff_until IS NOT NULL
           AND pg_input_is_valid(backoff_until, 'timestamptz')
           AND backoff_until::timestamptz > now()",
    )
    .fetch_one(pool)
    .await
}

/// Users whose local brief window has closed without a visible snapshot.
///
/// Visibility goes through `briefs::brief_snapshot_is_visible`, the same rule
/// the dashboard applies: a second SQL-side approximation would let the queue
/// view count rows the dashboard hides. A window that has not closed yet is not
/// a backlog, and never a disabled hour slot's business: those users are owed a
/// brief whether or not a slot is currently enabled.
async fn load_brief_backlog(
    pool: &PgPool,
    default_time_zone: &str,
    default_local_time: chrono::NaiveTime,
    now: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    let schedule = sqlx::query_scalar::<_, String>(
        "SELECT daily_brief_schedule_local_time FROM public.admin_runtime_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await?;
    let local_time = schedule
        .as_deref()
        .and_then(|raw| crate::briefs::parse_daily_brief_local_time(raw).ok())
        .unwrap_or(default_local_time);
    let users = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, daily_brief_time_zone FROM public.users
         WHERE is_disabled = 0 AND paused_at IS NULL
         ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    let mut due: Vec<(String, String, crate::briefs::DailyBriefPreferences)> = Vec::new();
    // Validating a zone scans 400 sample days and the resolved value depends
    // only on the stored string, so resolve each distinct value once.
    let mut zone_cache: HashMap<Option<String>, String> = HashMap::new();
    for (user_id, time_zone) in users {
        let preferences = crate::briefs::DailyBriefPreferences {
            local_time,
            time_zone: zone_cache
                .entry(time_zone.clone())
                .or_insert_with(|| {
                    crate::briefs::resolve_daily_brief_time_zone(
                        default_time_zone,
                        time_zone.as_deref(),
                    )
                })
                .clone(),
        };
        if !brief_is_due(&preferences, now) {
            continue;
        }
        let Ok(key_date) = crate::briefs::key_date_for_now(&preferences, now) else {
            continue;
        };
        due.push((user_id, key_date.to_string(), preferences));
    }
    if due.is_empty() {
        return Ok(0);
    }
    // One round trip for every due user: the overview is re-read on each SSE
    // refresh, so a per-user query would grow with the active user count.
    let user_ids: Vec<String> = due.iter().map(|(user_id, _, _)| user_id.clone()).collect();
    let mut dates: Vec<String> = due.iter().map(|(_, date, _)| date.clone()).collect();
    dates.sort_unstable();
    dates.dedup();
    type BriefRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let rows = sqlx::query_as::<_, BriefRow>(
        // `brief_snapshot_is_visible` parses RFC3339, and PostgreSQL's
        // timestamptz text (`2026-12-08 06:00:00+00`) is not RFC3339, so the
        // timestamps are rendered in that shape here. The imported application
        // schema (0015) stores these columns as text, so each one is cast
        // explicitly: `timestamptz::timestamptz` is identity on the fresh
        // 0009 shape, while text is parsed instead of hitting the missing
        // `timezone(unknown, text)` overload.
        r#"SELECT DISTINCT ON (user_id, date)
                  user_id, date,
                  to_char(window_start_utc::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US') || '+00:00',
                  to_char(window_end_utc::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US') || '+00:00',
                  effective_time_zone, effective_local_boundary, generation_source,
                  to_char(updated_at::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US') || '+00:00'
           FROM public.briefs
           WHERE user_id = ANY($1) AND date = ANY($2)
           ORDER BY user_id, date, updated_at::timestamptz DESC, id DESC"#,
    )
    .bind(&user_ids)
    .bind(&dates)
    .fetch_all(pool)
    .await?;
    let mut latest: HashMap<(String, String), BriefRow> = rows
        .into_iter()
        .map(|row| ((row.0.clone(), row.1.clone()), row))
        .collect();
    let mut owed = 0_i64;
    for (user_id, key_date_text, preferences) in due {
        let visible = latest
            .remove(&(user_id, key_date_text.clone()))
            .is_some_and(
                |(_, _, start, end, zone, boundary, generation_source, updated_at)| {
                    crate::briefs::brief_snapshot_is_visible(
                        &key_date_text,
                        start.as_deref(),
                        end.as_deref(),
                        zone.as_deref(),
                        boundary.as_deref(),
                        &generation_source,
                        &updated_at,
                        &preferences,
                        now,
                    )
                },
            );
        if !visible {
            owed += 1;
        }
    }
    Ok(owed)
}

// ------------------------------------------------------- plan task catalogue

/// One task type as the job center's plan-task column needs it.
#[derive(Debug, Serialize)]
pub(crate) struct PlanTaskTypeView {
    task_type: &'static str,
    label: &'static str,
    group_key: &'static str,
    group_label: &'static str,
    lane: &'static str,
    triggerable: bool,
    trigger_params: Vec<PlanTaskTriggerParamView>,
}

#[derive(Debug, Serialize)]
pub(super) struct PlanTaskTriggerParamView {
    name: &'static str,
    label: &'static str,
    kind: &'static str,
    min: Option<i64>,
    max: Option<i64>,
    default: Option<i64>,
}

/// Every runtime task type with its group, lane and trigger contract.
///
/// The web app renders labels and lane membership from this single projection:
/// a task type added on the server then appears without a second edit, which is
/// exactly what the frontend literals failed to do. The plan-task column keeps
/// the `scheduled` lane; the response stays complete so every other reader can
/// use it too.
pub(crate) fn task_catalogue() -> Vec<PlanTaskTypeView> {
    let mut items = Vec::new();
    for spec in crate::admin_job_groups::runtime_task_specs() {
        let Some(group) = crate::admin_job_groups::group_for_task_type(spec.task_type) else {
            continue;
        };
        let mut trigger_params = Vec::new();
        for param in spec.trigger_params {
            let crate::admin_job_groups::AdminJobTriggerParamKind::Integer { min, max, default } =
                &param.kind;
            trigger_params.push(PlanTaskTriggerParamView {
                name: param.name,
                label: param.label,
                kind: "integer",
                min: Some(*min),
                max: Some(*max),
                default: Some(*default),
            });
        }
        items.push(PlanTaskTypeView {
            task_type: spec.task_type,
            label: spec.label,
            group_key: group.key,
            group_label: group.label,
            lane: match spec.lane {
                crate::admin_job_groups::AdminJobTaskLane::Scheduled => "scheduled",
                crate::admin_job_groups::AdminJobTaskLane::UserSync => "user_sync",
                crate::admin_job_groups::AdminJobTaskLane::Realtime => "realtime",
            },
            triggerable: spec.triggerable,
            trigger_params,
        });
    }
    items
}

pub(super) async fn admin_plan_tasks(
    State(state): State<PostgresServerState>,
    session: Session,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    Json(json!({ "items": task_catalogue() })).into_response()
}

// ------------------------------------------------------------ task listing

#[derive(Debug, Deserialize)]
pub(super) struct RealtimeTasksQuery {
    status: Option<String>,
    task_type: Option<String>,
    exclude_task_type: Option<String>,
    task_group: Option<String>,
    /// Consumer group key, from the queue view's drill-down.
    consumer_group: Option<String>,
    /// Lower bound on `created_at`, in RFC 3339. The queue detail page sets it
    /// to the same 24h edge its counters use, so its list and its
    /// "近 24h 失败" number describe one interval.
    created_since: Option<DateTime<Utc>>,
    page: Option<i64>,
    page_size: Option<i64>,
}

#[derive(Debug)]
struct TaskFilters {
    status: String,
    task_type: String,
    exclude_task_type: String,
    task_group: String,
    consumer_group: String,
    created_since: Option<DateTime<Utc>>,
}

#[derive(Debug, FromRow)]
struct RealtimeTaskRow {
    id: String,
    task_type: String,
    status: String,
    source: String,
    skipped: bool,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    cancel_requested: bool,
    error_message: Option<String>,
    /// Present so a plan-task card can render structure the type cares about
    /// (`polish.backfill` shows its scan counters) without a second request.
    result_json: Option<String>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct RealtimeTaskItem {
    id: String,
    task_type: String,
    /// Resolved from the taxonomy so every row carries what it renders.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'static str>,
    task_group: Option<String>,
    legacy: bool,
    status: String,
    source: String,
    skipped: bool,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    cancel_requested: bool,
    error_message: Option<String>,
    /// Omitted when the task never wrote a result, which is the common case for
    /// queued and running rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    result_json: Option<String>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostics: Option<TaskDiagnostics>,
}

impl From<RealtimeTaskRow> for RealtimeTaskItem {
    fn from(row: RealtimeTaskRow) -> Self {
        let task_group =
            admin_job_groups::group_for_task_type(&row.task_type).map(|group| group.key.to_owned());
        let legacy = admin_job_groups::is_legacy_task_type(&row.task_type);
        Self {
            id: row.id,
            label: admin_job_groups::task_type_label(&row.task_type),
            task_type: row.task_type,
            task_group,
            legacy,
            status: row.status,
            source: row.source,
            skipped: row.skipped,
            requested_by: row.requested_by,
            parent_task_id: row.parent_task_id,
            cancel_requested: row.cancel_requested,
            error_message: row.error_message,
            result_json: row.result_json,
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            updated_at: row.updated_at,
            diagnostics: None,
        }
    }
}

pub(super) async fn realtime_tasks(
    State(state): State<PostgresServerState>,
    session: Session,
    Query(query): Query<RealtimeTasksQuery>,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let Some(offset) = page
        .checked_sub(1)
        .and_then(|value| value.checked_mul(page_size))
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": "bad_request", "message": "page is too large"})),
        )
            .into_response();
    };
    let filters = TaskFilters {
        status: query.status.unwrap_or_else(|| "all".to_owned()),
        task_type: query.task_type.unwrap_or_default(),
        exclude_task_type: query.exclude_task_type.unwrap_or_default(),
        task_group: query.task_group.unwrap_or_else(|| "all".to_owned()),
        consumer_group: query.consumer_group.unwrap_or_default(),
        created_since: query.created_since,
    };
    match load_realtime_tasks(&state.runtime.pool, &filters, page_size, offset).await {
        Ok((items, total)) => Json(json!({
            "items": items,
            "page": page,
            "page_size": page_size,
            "total": total,
        }))
        .into_response(),
        Err(error) => database_error(error, "admin realtime task list"),
    }
}

async fn load_realtime_tasks(
    pool: &PgPool,
    filters: &TaskFilters,
    page_size: i64,
    offset: i64,
) -> Result<(Vec<RealtimeTaskItem>, i64), sqlx::Error> {
    let mut count_query =
        QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM public.job_tasks WHERE 1 = 1");
    push_task_filters(&mut count_query, filters);
    let total = count_query
        .build_query_scalar::<i64>()
        .fetch_one(pool)
        .await?;

    let mut items_query = QueryBuilder::<Postgres>::new(format!(
        "SELECT id, task_type, status, source, {SKIPPED_EXPRESSION} AS skipped, \
         requested_by, parent_task_id, (cancel_requested <> 0) AS cancel_requested, \
         error_message, result_json, created_at, started_at, finished_at, updated_at \
         FROM public.job_tasks WHERE 1 = 1"
    ));
    push_task_filters(&mut items_query, filters);
    items_query.push(" ORDER BY created_at DESC, id DESC LIMIT ");
    items_query.push_bind(page_size);
    items_query.push(" OFFSET ");
    items_query.push_bind(offset);
    let rows = items_query
        .build_query_as::<RealtimeTaskRow>()
        .fetch_all(pool)
        .await?;
    let mut items = rows
        .into_iter()
        .map(RealtimeTaskItem::from)
        .collect::<Vec<_>>();
    attach_subscription_diagnostics(pool, &mut items).await?;
    Ok((items, total))
}

fn push_task_filters(query: &mut QueryBuilder<'_, Postgres>, filters: &TaskFilters) {
    if filters.status != "all" {
        query
            .push(" AND status = ")
            .push_bind(filters.status.clone());
    }
    if !filters.task_type.is_empty() {
        query
            .push(" AND task_type = ")
            .push_bind(filters.task_type.clone());
    }
    if !filters.exclude_task_type.is_empty() {
        query
            .push(" AND task_type <> ")
            .push_bind(filters.exclude_task_type.clone());
    }
    if let Some(task_types) = task_group_task_types(&filters.task_group) {
        push_in_list(query, " AND task_type IN ", task_types.into_iter());
    }
    if let Some(since) = filters.created_since {
        query.push(" AND created_at >= ").push_bind(since);
    }
    if !filters.consumer_group.is_empty() && filters.consumer_group != "all" {
        // An unknown group resolves to an empty list: fail closed rather than
        // listing work the caller did not ask for. This uses the full
        // declaration so a type without an executor is still listable while
        // the queue view counts it.
        let task_types = admin_job_groups::consumer_group_task_types(&filters.consumer_group);
        query
            .push(" AND task_type = ANY(")
            .push_bind(task_types)
            .push(")");
    }
}

/// Resolve a `task_group` query value to its task types.
///
/// Group keys come from [`admin_job_groups::ADMIN_JOB_TASK_GROUPS`]; the three
/// lane names remain accepted because the job center list tabs still use them.
/// `all`, an empty value and unknown values apply no filter.
fn task_group_task_types(task_group: &str) -> Option<Vec<&'static str>> {
    match task_group {
        "" | "all" => None,
        "scheduled" => {
            Some(admin_job_groups::lane_task_types(AdminJobTaskLane::Scheduled).collect())
        }
        "user_sync" => {
            Some(admin_job_groups::lane_task_types(AdminJobTaskLane::UserSync).collect())
        }
        "realtime" => Some(admin_job_groups::lane_task_types(AdminJobTaskLane::Realtime).collect()),
        "legacy" => Some(
            admin_job_groups::LEGACY_TASK_TYPES
                .iter()
                .map(|legacy| legacy.task_type)
                .collect(),
        ),
        group_key => admin_job_groups::find_group(group_key)
            .map(|group| group.task_types.iter().map(|spec| spec.task_type).collect()),
    }
}

fn push_in_list<'a>(
    query: &mut QueryBuilder<'_, Postgres>,
    clause: &'static str,
    values: impl Iterator<Item = &'a str>,
) {
    query.push(clause).push("(");
    let mut separated = query.separated(", ");
    for value in values {
        separated.push_bind(value.to_owned());
    }
    separated.push_unseparated(")");
}

// ----------------------------------------------------- subscription run view

/// Task types the PostgreSQL subscription lane writes per user.
///
/// The admin view groups these by `schedule_key`, keeps keyless (manual) tasks
/// as standalone runs, and normalizes imported `sync.subscriptions` rows into
/// the same run shape so the history never splits by migration era.
const SUBSCRIPTION_RUN_TASK_TYPES: [&str; 2] = [
    crate::postgres_tasks::TASK_SYNC_RELEASES,
    crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
];

#[derive(Debug, Deserialize)]
pub(crate) struct SubscriptionRunsQuery {
    page: Option<i64>,
    page_size: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
struct SubscriptionRunTaskItem {
    id: String,
    task_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'static str>,
    status: String,
    user_id: Option<String>,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repositories: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    releases: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notifications: Option<i64>,
}

#[derive(Debug, Default, Serialize)]
struct SubscriptionRunReleaseStats {
    tasks: i64,
    succeeded: i64,
    failed: i64,
    running: i64,
    repositories: i64,
    releases: i64,
    failed_repositories: i64,
    degraded_tasks: i64,
}

#[derive(Debug, Default, Serialize)]
struct SubscriptionRunNotificationStats {
    tasks: i64,
    succeeded: i64,
    failed: i64,
    running: i64,
    notifications: i64,
}

#[derive(Debug, Serialize)]
struct SubscriptionRunItem {
    schedule_key: String,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    status: &'static str,
    users: i64,
    releases: SubscriptionRunReleaseStats,
    notifications: SubscriptionRunNotificationStats,
    tasks: Vec<SubscriptionRunTaskItem>,
}

#[derive(Debug, Clone, FromRow)]
struct SubscriptionRunTaskRow {
    id: String,
    task_type: String,
    status: String,
    schedule_key: Option<String>,
    payload_json: Option<String>,
    result_json: Option<String>,
    error_message: Option<String>,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

pub(super) async fn subscription_runs(
    State(state): State<PostgresServerState>,
    session: Session,
    Query(query): Query<SubscriptionRunsQuery>,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let Some(offset) = page
        .checked_sub(1)
        .and_then(|value| value.checked_mul(page_size))
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": "bad_request", "message": "page is too large"})),
        )
            .into_response();
    };
    match load_subscription_runs(&state.runtime.pool, page_size, offset).await {
        Ok((items, total)) => Json(json!({
            "items": items,
            "page": page,
            "page_size": page_size,
            "total": total,
        }))
        .into_response(),
        Err(error) => database_error(error, "admin subscription runs"),
    }
}

async fn load_subscription_runs(
    pool: &PgPool,
    page_size: i64,
    offset: i64,
) -> Result<(Vec<SubscriptionRunItem>, i64), sqlx::Error> {
    let task_types = SUBSCRIPTION_RUN_TASK_TYPES.to_vec();
    let imported_task_type = crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS;
    let total = sqlx::query_scalar::<_, i64>(
        "SELECT \
             (SELECT COUNT(DISTINCT CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                 THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END) \
              FROM public.job_tasks WHERE task_type = ANY($1)) \
           + (SELECT COUNT(*) FROM public.job_tasks WHERE task_type = ANY($1) \
                AND (CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                      THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END) IS NULL) \
           + (SELECT COUNT(*) FROM public.job_tasks WHERE task_type = $2)",
    )
    .bind(&task_types)
    .bind(imported_task_type)
    .fetch_one(pool)
    .await?;
    let keys = sqlx::query_as::<_, (String, String, DateTime<Utc>)>(
      		"SELECT run_key, run_kind, run_created_at FROM ( \
       					 SELECT 'key'::text AS run_kind, schedule_key AS run_key, MIN(created_at) AS run_created_at \
             FROM ( \
                 SELECT CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                     THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END \
                     AS schedule_key, created_at \
                 FROM public.job_tasks WHERE task_type = ANY($1) \
             ) lane WHERE schedule_key IS NOT NULL \
             GROUP BY schedule_key \
             UNION ALL \
         			 SELECT 'task'::text AS run_kind, id AS run_key, created_at AS run_created_at \
             FROM public.job_tasks WHERE task_type = ANY($1) \
               AND (CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                     THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END) IS NULL \
             UNION ALL \
         			 SELECT 'task'::text AS run_kind, id AS run_key, created_at AS run_created_at \
             FROM public.job_tasks WHERE task_type = $2 \
         ) runs ORDER BY run_created_at DESC, run_key DESC \
         LIMIT $3 OFFSET $4",
    )
    .bind(&task_types)
    .bind(imported_task_type)
    .bind(page_size)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    if keys.is_empty() {
        return Ok((Vec::new(), total));
    }
    let key_list = keys
        .iter()
        .map(|(run_key, _, _)| run_key.clone())
        .collect::<Vec<_>>();
    let rows = sqlx::query_as::<_, SubscriptionRunTaskRow>(
        "SELECT id, task_type, status, error_message, created_at, finished_at, payload_json, \
             result_json, \
             CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                 THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END AS schedule_key \
         FROM public.job_tasks WHERE \
           (task_type = ANY($1) \
             AND CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                   THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END = ANY($2)) \
           OR (task_type = ANY($1) \
             AND (CASE WHEN pg_input_is_valid(payload_json, 'jsonb') \
                   THEN NULLIF(payload_json::jsonb ->> 'schedule_key', '') END) IS NULL \
             AND id = ANY($2)) \
           OR (task_type = $3 AND id = ANY($2)) \
         ORDER BY created_at ASC, id ASC",
    )
    .bind(&task_types)
    .bind(&key_list)
    .bind(imported_task_type)
    .fetch_all(pool)
    .await?;
    let mut by_key: HashMap<String, Vec<SubscriptionRunTaskRow>> = HashMap::new();
    for row in rows {
        let key = if row.task_type == imported_task_type || row.schedule_key.is_none() {
            format!("task:{}", row.id)
        } else {
            format!("key:{}", row.schedule_key.clone().unwrap_or_default())
        };
        by_key.entry(key).or_default().push(row);
    }
    let items = keys
        .into_iter()
        .filter_map(|(run_key, run_kind, created_at)| {
            let mut rows = by_key.remove(&format!("{run_kind}:{run_key}"))?;
            if rows
                .first()
                .map(|row| row.task_type == imported_task_type)
                .unwrap_or(false)
            {
                Some(summarize_imported_subscription_run(
                    run_key,
                    created_at,
                    rows.remove(0),
                ))
            } else {
                Some(summarize_subscription_run(run_key, created_at, rows))
            }
        })
        .collect();
    Ok((items, total))
}

fn subscription_task_failed(status: &str) -> bool {
    matches!(status, STATUS_FAILED | STATUS_CANCELED | "cancelled")
}

fn summarize_subscription_run(
    schedule_key: String,
    created_at: DateTime<Utc>,
    rows: Vec<SubscriptionRunTaskRow>,
) -> SubscriptionRunItem {
    let mut releases = SubscriptionRunReleaseStats::default();
    let mut notifications = SubscriptionRunNotificationStats::default();
    let mut users = BTreeSet::new();
    let mut tasks = Vec::with_capacity(rows.len());
    let mut finished_at: Option<DateTime<Utc>> = None;
    for row in rows {
        let payload = parse_json(row.payload_json.as_deref());
        let payload_object = payload.as_ref().and_then(Value::as_object);
        let result = parse_json(row.result_json.as_deref());
        let result_object = result.as_ref().and_then(Value::as_object);
        let user_id = json_get_string(payload_object, "user_id")
            .or_else(|| json_get_string(result_object, "user_id"));
        if let Some(user_id) = user_id.as_deref() {
            users.insert(user_id.to_owned());
        }
        let succeeded = row.status == STATUS_SUCCEEDED;
        let failed = subscription_task_failed(row.status.as_str());
        let running = matches!(row.status.as_str(), STATUS_QUEUED | STATUS_RUNNING);
        let mut task_repositories = None;
        let mut task_releases = None;
        let mut task_notifications = None;
        if let Some(value) = row.finished_at {
            finished_at = Some(finished_at.map_or(value, |current| current.max(value)));
        }
        if row.task_type == crate::postgres_tasks::TASK_SYNC_RELEASES {
            releases.tasks += 1;
            if succeeded {
                let repositories = json_get_i64(result_object, "repositories").unwrap_or(0);
                let release_count = json_get_i64(result_object, "releases").unwrap_or(0);
                releases.succeeded += 1;
                releases.repositories += repositories;
                releases.releases += release_count;
                releases.failed_repositories +=
                    json_get_i64(result_object, "failed_count").unwrap_or(0);
                if json_get_bool(result_object, "degraded").unwrap_or(false) {
                    releases.degraded_tasks += 1;
                }
                task_repositories = Some(repositories);
                task_releases = Some(release_count);
            } else if failed {
                releases.failed += 1;
            } else if running {
                releases.running += 1;
            }
        } else {
            notifications.tasks += 1;
            if succeeded {
                let count = json_get_i64(result_object, "notifications").unwrap_or(0);
                notifications.succeeded += 1;
                notifications.notifications += count;
                task_notifications = Some(count);
            } else if failed {
                notifications.failed += 1;
            } else if running {
                notifications.running += 1;
            }
        }
        tasks.push(SubscriptionRunTaskItem {
            id: row.id,
            label: admin_job_groups::task_type_label(&row.task_type),
            task_type: row.task_type,
            status: row.status,
            user_id,
            created_at: row.created_at,
            finished_at: row.finished_at,
            error_message: row.error_message,
            repositories: task_repositories,
            releases: task_releases,
            notifications: task_notifications,
        });
    }
    let status = subscription_run_status(&tasks);
    SubscriptionRunItem {
        schedule_key,
        created_at,
        finished_at: if matches!(status, STATUS_QUEUED | STATUS_RUNNING) {
            None
        } else {
            finished_at
        },
        status,
        users: i64::try_from(users.len()).unwrap_or(i64::MAX),
        releases,
        notifications,
        tasks,
    }
}

/// Normalize one imported `sync.subscriptions` row into the same run shape.
///
/// The SQLite-era executor aggregated every user into one task, so the row is
/// its own run. Mapping it here keeps `/admin/jobs/subscriptions` one continuous
/// history instead of splitting the dataset by migration era.
fn summarize_imported_subscription_run(
    run_key: String,
    created_at: DateTime<Utc>,
    row: SubscriptionRunTaskRow,
) -> SubscriptionRunItem {
    let payload = parse_json(row.payload_json.as_deref());
    let payload_object = payload.as_ref().and_then(Value::as_object);
    let result = parse_json(row.result_json.as_deref());
    let result_object = result.as_ref().and_then(Value::as_object);
    let collect = json_get_object(result_object, "collect");
    let star = json_get_object(result_object, "star");
    let release = json_get_object(result_object, "release");
    let social = json_get_object(result_object, "social");
    let notifications = json_get_object(result_object, "notifications");
    let skipped = json_get_bool(result_object, "skipped").unwrap_or(false);
    let repositories = json_get_i64(release, "succeeded_repos").unwrap_or(0);
    let failed_repositories = json_get_i64(release, "failed_repos").unwrap_or(0);
    let releases_written = json_get_i64(result_object, "releases_written").unwrap_or(0);
    let notification_count = json_get_i64(notifications, "notifications").unwrap_or(0);
    let critical_events = json_get_i64(result_object, "critical_events").unwrap_or(0);
    let social_failed = json_get_i64(social, "failed_users").unwrap_or(0);
    let notifications_failed = json_get_i64(notifications, "failed_users").unwrap_or(0);
    let failed = subscription_task_failed(row.status.as_str());
    let status = if skipped {
        "skipped"
    } else if row.status == STATUS_RUNNING {
        STATUS_RUNNING
    } else if row.status == STATUS_QUEUED {
        STATUS_QUEUED
    } else if failed {
        STATUS_FAILED
    } else if critical_events > 0
        || failed_repositories > 0
        || social_failed > 0
        || notifications_failed > 0
    {
        "partial"
    } else {
        STATUS_SUCCEEDED
    };
    let succeeded = i64::from(matches!(status, STATUS_SUCCEEDED | "partial" | "skipped"));
    let failed_task = i64::from(status == STATUS_FAILED);
    let running = i64::from(matches!(status, STATUS_QUEUED | STATUS_RUNNING));
    let user_id = json_get_string(payload_object, "user_id")
        .or_else(|| json_get_string(result_object, "user_id"));
    let schedule_key = json_get_string(payload_object, "schedule_key").unwrap_or(run_key);
    SubscriptionRunItem {
        schedule_key,
        created_at,
        finished_at: row.finished_at,
        status,
        users: json_get_i64(collect, "total_users")
            .or_else(|| json_get_i64(star, "total_users"))
            .or_else(|| json_get_i64(social, "total_users"))
            .or_else(|| json_get_i64(notifications, "total_users"))
            .unwrap_or(0),
        releases: SubscriptionRunReleaseStats {
            tasks: 1,
            succeeded,
            failed: failed_task,
            running,
            repositories,
            releases: releases_written,
            failed_repositories,
            degraded_tasks: i64::from(failed_repositories > 0),
        },
        notifications: SubscriptionRunNotificationStats {
            tasks: 1,
            succeeded,
            failed: failed_task,
            running,
            notifications: notification_count,
        },
        tasks: vec![SubscriptionRunTaskItem {
            id: row.id,
            label: admin_job_groups::task_type_label(&row.task_type),
            task_type: row.task_type,
            status: row.status,
            user_id,
            created_at: row.created_at,
            finished_at: row.finished_at,
            error_message: row.error_message,
            repositories: Some(repositories),
            releases: Some(releases_written),
            notifications: Some(notification_count),
        }],
    }
}

fn subscription_run_status(tasks: &[SubscriptionRunTaskItem]) -> &'static str {
    if tasks.iter().any(|task| task.status == STATUS_RUNNING) {
        return STATUS_RUNNING;
    }
    if tasks.iter().any(|task| task.status == STATUS_QUEUED) {
        return STATUS_QUEUED;
    }
    let failed = tasks
        .iter()
        .filter(|task| subscription_task_failed(task.status.as_str()))
        .count();
    if !tasks.is_empty() && failed == tasks.len() {
        return STATUS_FAILED;
    }
    if failed > 0 {
        return "partial";
    }
    STATUS_SUCCEEDED
}

// --------------------------------------------------- subscription diagnostics

#[derive(Debug, FromRow)]
struct SubscriptionTaskRow {
    id: String,
    status: String,
    payload_json: String,
    result_json: Option<String>,
    error_message: Option<String>,
    log_file_path: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
struct TaskProgressEventRow {
    task_id: String,
    id: String,
    payload_json: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct SubscriptionEventRow {
    id: String,
    task_id: String,
    stage: String,
    event_type: String,
    severity: String,
    recoverable: i64,
    attempt: i64,
    user_id: Option<String>,
    repo_id: Option<i64>,
    repo_full_name: Option<String>,
    payload_json: Option<String>,
    created_at: String,
}

const PROGRESS_STAGE_LITERAL: &str = "'collect', 'repo_collect', 'release_attached', \
     'release_progress', 'release_summary', 'social_progress', 'social_summary', \
     'notifications_progress', 'notifications_summary'";
const SUMMARY_STAGE_LITERAL: &str =
    "'collect', 'release_summary', 'social_summary', 'notifications_summary'";

#[derive(Debug, Serialize)]
struct TaskDiagnostics {
    business_outcome: BusinessOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    sync_access_refresh: Option<SyncAccessRefreshDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sync_subscriptions: Option<SyncSubscriptionsDiagnostics>,
}

#[derive(Debug, Serialize)]
struct SyncAccessRefreshDiagnostics {
    log_available: bool,
    log_download_path: Option<String>,
    star_repos: i64,
    release_repos: i64,
    releases: i64,
    current_run_releases: i64,
    fetched_count: i64,
    inserted_count: i64,
    updated_count: i64,
    unchanged_count: i64,
    pages_fetched: i64,
    reused_fresh_count: i64,
    reused_running_count: i64,
    release_freshness_assessment: Option<Value>,
    social_repo_stars: i64,
    social_followers: i64,
    social_events: i64,
    notifications: i64,
    social_error: Option<String>,
    notifications_error: Option<String>,
    failure: Option<Value>,
}

#[derive(Debug, Serialize)]
struct BusinessOutcome {
    code: String,
    label: String,
    message: String,
}

#[derive(Debug, Default, Serialize)]
struct CollectDiagnostics {
    total_users: i64,
}

#[derive(Debug, Default, Serialize)]
struct ReleaseDiagnostics {
    total_repos: i64,
    succeeded_repos: i64,
    failed_repos: i64,
    candidate_failures: i64,
    fetched_count: i64,
    inserted_count: i64,
    updated_count: i64,
    unchanged_count: i64,
    pages_fetched: i64,
}

#[derive(Debug, Serialize)]
struct GovernanceDiagnostics {
    window_minutes: i64,
    window_budget: i64,
    cycle_id: Option<String>,
    selection_window_index: Option<i64>,
    selected_repos: i64,
}

#[derive(Debug, Default, Serialize)]
struct SocialDiagnostics {
    total_users: i64,
    succeeded_users: i64,
    failed_users: i64,
    repo_stars: i64,
    followers: i64,
    events: i64,
}

#[derive(Debug, Default, Serialize)]
struct NotificationsDiagnostics {
    total_users: i64,
    succeeded_users: i64,
    failed_users: i64,
    notifications: i64,
}

#[derive(Debug, Clone, Serialize)]
struct SubscriptionEventItem {
    id: String,
    stage: String,
    event_type: String,
    severity: String,
    recoverable: bool,
    attempt: i64,
    user_id: Option<String>,
    repo_id: Option<i64>,
    repo_full_name: Option<String>,
    message: Option<String>,
    created_at: String,
}

#[derive(Debug, Serialize)]
struct SyncSubscriptionsDiagnostics {
    trigger: Option<String>,
    schedule_key: Option<String>,
    skipped: bool,
    skip_reason: Option<String>,
    log_available: bool,
    log_download_path: Option<String>,
    collect: CollectDiagnostics,
    release: ReleaseDiagnostics,
    governance: Option<GovernanceDiagnostics>,
    social: SocialDiagnostics,
    notifications: NotificationsDiagnostics,
    releases_written: i64,
    critical_events: i64,
    recent_events: Vec<SubscriptionEventItem>,
}

async fn attach_subscription_diagnostics(
    pool: &PgPool,
    items: &mut [RealtimeTaskItem],
) -> Result<(), sqlx::Error> {
    let task_ids = items
        .iter()
        .filter(|item| item.task_type == TASK_SYNC_SUBSCRIPTIONS)
        .map(|item| item.id.clone())
        .collect::<Vec<_>>();
    if task_ids.is_empty() {
        return Ok(());
    }
    let tasks = sqlx::query_as::<_, SubscriptionTaskRow>(
        "SELECT id, status, payload_json, result_json, error_message, log_file_path \
         FROM public.job_tasks WHERE id = ANY($1)",
    )
    .bind(&task_ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.id.clone(), row))
    .collect::<HashMap<_, _>>();
    let mut progress_events = load_progress_events(pool, &task_ids).await?;
    let mut subscription_events = load_subscription_events(pool, &task_ids).await?;
    for item in items
        .iter_mut()
        .filter(|item| item.task_type == TASK_SYNC_SUBSCRIPTIONS)
    {
        let Some(task) = tasks.get(item.id.as_str()) else {
            continue;
        };
        let progress = progress_events.remove(item.id.as_str()).unwrap_or_default();
        let events = subscription_events
            .remove(item.id.as_str())
            .unwrap_or_default();
        item.diagnostics = Some(build_subscription_diagnostics(task, &progress, &events));
    }
    Ok(())
}

async fn load_progress_events(
    pool: &PgPool,
    task_ids: &[String],
) -> Result<HashMap<String, Vec<TaskProgressEventRow>>, sqlx::Error> {
    let query = format!(
        "WITH ranked AS (
           SELECT task_id, id, payload_json, created_at,
                  ROW_NUMBER() OVER (PARTITION BY task_id ORDER BY created_at DESC, id DESC) AS rn,
                  CASE WHEN pg_input_is_valid(payload_json, 'jsonb')
                       THEN payload_json::jsonb ->> 'stage' END AS stage
           FROM public.job_task_events
           WHERE task_id = ANY($1)
             AND event_type = 'task.progress'
             AND CASE WHEN pg_input_is_valid(payload_json, 'jsonb')
                      THEN payload_json::jsonb ->> 'stage' IN ({PROGRESS_STAGE_LITERAL})
                      ELSE FALSE END
         ), retained AS (
           SELECT task_id, id, payload_json, created_at FROM ranked WHERE rn <= $2
           UNION
           SELECT task_id, id, payload_json, created_at FROM (
             SELECT DISTINCT ON (task_id, stage) task_id, id, payload_json, created_at, stage
             FROM ranked
             WHERE stage IN ({SUMMARY_STAGE_LITERAL})
             ORDER BY task_id, stage, created_at DESC, id DESC
           ) summaries
         )
         SELECT task_id, id, payload_json, created_at
         FROM retained
         ORDER BY task_id ASC, created_at ASC, id ASC"
    );
    let rows = sqlx::query_as::<_, TaskProgressEventRow>(&query)
        .bind(task_ids)
        .bind(SYNC_SUBSCRIPTION_EVENT_LIMIT as i64)
        .fetch_all(pool)
        .await?;
    let mut grouped = HashMap::<String, Vec<TaskProgressEventRow>>::new();
    for row in rows {
        grouped.entry(row.task_id.clone()).or_default().push(row);
    }
    // The fill logic must be independent of the outer query plan.
    for events in grouped.values_mut() {
        events.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
    }
    Ok(grouped)
}

async fn load_subscription_events(
    pool: &PgPool,
    task_ids: &[String],
) -> Result<HashMap<String, Vec<SubscriptionEventItem>>, sqlx::Error> {
    let rows = sqlx::query_as::<_, SubscriptionEventRow>(
        "SELECT id, task_id, stage, event_type, severity, recoverable, attempt, user_id, \
         repo_id, repo_full_name, payload_json, created_at
         FROM (
           SELECT id, task_id, stage, event_type, severity, recoverable, attempt, user_id,
                  repo_id, repo_full_name, payload_json, created_at,
                  ROW_NUMBER() OVER (PARTITION BY task_id ORDER BY created_at DESC, id DESC) AS rn
           FROM public.sync_subscription_events
           WHERE task_id = ANY($1)
         ) ranked
         WHERE rn <= $2
         ORDER BY task_id ASC, created_at DESC, id DESC",
    )
    .bind(task_ids)
    .bind(SYNC_SUBSCRIPTION_EVENT_LIMIT as i64)
    .fetch_all(pool)
    .await?;
    let mut grouped = HashMap::<String, Vec<SubscriptionEventItem>>::new();
    for row in rows {
        let payload = parse_json(row.payload_json.as_deref());
        let item = SubscriptionEventItem {
            id: row.id,
            stage: row.stage,
            event_type: row.event_type,
            severity: row.severity,
            recoverable: row.recoverable != 0,
            attempt: row.attempt,
            user_id: row.user_id,
            repo_id: row.repo_id,
            repo_full_name: row.repo_full_name,
            message: json_get_string(payload.as_ref().and_then(Value::as_object), "message"),
            created_at: row.created_at,
        };
        grouped.entry(row.task_id).or_default().push(item);
    }
    Ok(grouped)
}

fn build_subscription_diagnostics(
    task: &SubscriptionTaskRow,
    progress: &[TaskProgressEventRow],
    recent_events: &[SubscriptionEventItem],
) -> TaskDiagnostics {
    let payload_value = parse_json(Some(task.payload_json.as_str()));
    let payload_object = payload_value.as_ref().and_then(Value::as_object);
    let result_value = parse_json(task.result_json.as_deref());
    let result_object = result_value.as_ref().and_then(Value::as_object);
    let collect_object = json_get_object(result_object, "collect");
    let legacy_star_object = json_get_object(result_object, "star");
    let release_object = json_get_object(result_object, "release");
    let governance_object = json_get_object(result_object, "governance");
    let social_object = json_get_object(result_object, "social");
    let notifications_object = json_get_object(result_object, "notifications");

    let skipped = json_get_bool(result_object, "skipped").unwrap_or(false);
    let skip_reason = json_get_string(result_object, "skip_reason");
    let trigger = json_get_string(payload_object, "trigger");
    let schedule_key = json_get_string(payload_object, "schedule_key");

    let collect = CollectDiagnostics {
        total_users: json_get_i64(collect_object, "total_users")
            .or_else(|| json_get_i64(legacy_star_object, "total_users"))
            .unwrap_or(0),
    };
    let release = ReleaseDiagnostics {
        total_repos: json_get_i64(release_object, "total_repos").unwrap_or(0),
        succeeded_repos: json_get_i64(release_object, "succeeded_repos").unwrap_or(0),
        failed_repos: json_get_i64(release_object, "failed_repos").unwrap_or(0),
        candidate_failures: json_get_i64(release_object, "candidate_failures").unwrap_or(0),
        fetched_count: json_get_i64(release_object, "fetched_count").unwrap_or(0),
        inserted_count: json_get_i64(release_object, "inserted_count").unwrap_or(0),
        updated_count: json_get_i64(release_object, "updated_count").unwrap_or(0),
        unchanged_count: json_get_i64(release_object, "unchanged_count").unwrap_or(0),
        pages_fetched: json_get_i64(release_object, "pages_fetched").unwrap_or(0),
    };
    let governance = governance_object.map(|object| GovernanceDiagnostics {
        window_minutes: json_get_i64(Some(object), "window_minutes").unwrap_or(0),
        window_budget: json_get_i64(Some(object), "window_budget").unwrap_or(0),
        cycle_id: json_get_string(Some(object), "cycle_id"),
        selection_window_index: json_get_i64(Some(object), "selection_window_index"),
        selected_repos: json_get_i64(Some(object), "selected_repos").unwrap_or(0),
    });
    let social = SocialDiagnostics {
        total_users: json_get_i64(social_object, "total_users").unwrap_or(0),
        succeeded_users: json_get_i64(social_object, "succeeded_users").unwrap_or(0),
        failed_users: json_get_i64(social_object, "failed_users").unwrap_or(0),
        repo_stars: json_get_i64(social_object, "repo_stars").unwrap_or(0),
        followers: json_get_i64(social_object, "followers").unwrap_or(0),
        events: json_get_i64(social_object, "events").unwrap_or(0),
    };
    let notifications = NotificationsDiagnostics {
        total_users: json_get_i64(notifications_object, "total_users").unwrap_or(0),
        succeeded_users: json_get_i64(notifications_object, "succeeded_users").unwrap_or(0),
        failed_users: json_get_i64(notifications_object, "failed_users").unwrap_or(0),
        notifications: json_get_i64(notifications_object, "notifications").unwrap_or(0),
    };
    let releases_written = json_get_i64(result_object, "releases_written").unwrap_or(0);
    let critical_events = json_get_i64(result_object, "critical_events").unwrap_or(0);
    let mut snapshot = SubscriptionSnapshot {
        collect,
        release,
        social,
        notifications,
        releases_written,
    };
    fill_from_progress_events(
        progress,
        ProgressFill {
            all: result_object.is_none(),
            collect: collect_object.is_none(),
            release: release_object.is_none(),
            social: social_object.is_none(),
            notifications: notifications_object.is_none(),
            releases_written: json_get_i64(result_object, "releases_written").is_none(),
        },
        &mut snapshot,
    );
    let SubscriptionSnapshot {
        collect,
        release,
        social,
        notifications,
        releases_written,
    } = snapshot;

    let log_available = task
        .log_file_path
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(Path::new)
        .is_some_and(Path::is_file);
    let log_download_path = log_available.then(|| {
        format!(
            "/api/admin/jobs/realtime/{}/log",
            urlencoding::encode(&task.id)
        )
    });

    let release_pending =
        (release.total_repos - release.succeeded_repos - release.failed_repos).max(0);
    let social_pending = (social.total_users - social.succeeded_users - social.failed_users).max(0);
    let notifications_pending =
        (notifications.total_users - notifications.succeeded_users - notifications.failed_users)
            .max(0);
    let outcome = if task.status == STATUS_FAILED {
        business_outcome(
            "failed",
            "业务失败",
            task.error_message
                .clone()
                .unwrap_or_else(|| "订阅同步任务执行失败。".to_owned()),
        )
    } else if skipped {
        business_outcome(
            "disabled",
            "已跳过",
            match skip_reason.as_deref() {
                Some("previous_run_active") => {
                    "上一轮订阅同步仍在执行，本轮仅记录跳过结果。".to_owned()
                }
                Some(other) => format!("本轮任务已跳过：{other}"),
                None => "本轮任务已跳过。".to_owned(),
            },
        )
    } else if task.status == STATUS_CANCELED {
        business_outcome("partial", "已取消", "任务在执行中被取消，结果可能不完整。")
    } else if task.status == STATUS_QUEUED || task.status == STATUS_RUNNING {
        business_outcome("unknown", "处理中", "任务正在执行中，结果尚未稳定。")
    } else if collect.total_users == 0
        && release.total_repos == 0
        && social.total_users == 0
        && notifications.total_users == 0
    {
        business_outcome("ok", "无需执行", "当前没有可同步的启用用户。")
    } else if release.total_repos > 0 && release.succeeded_repos == 0 && release.failed_repos > 0 {
        business_outcome(
            "failed",
            "业务失败",
            "Release 阶段全部失败，未能写入任何仓库结果。",
        )
    } else if release.failed_repos > 0
        || social.failed_users > 0
        || notifications.failed_users > 0
        || release_pending > 0
        || social_pending > 0
        || notifications_pending > 0
        || critical_events > 0
    {
        business_outcome(
            "partial",
            "部分完成",
            "任务已结束，但仍存在失败、剩余工作项或关键告警，请查看阶段摘要与最近关键事件。",
        )
    } else if release.total_repos == 0 {
        business_outcome("ok", "业务成功", "本轮没有需要抓取 Release 的仓库。")
    } else {
        business_outcome("ok", "业务成功", "订阅同步任务已完成。")
    };

    TaskDiagnostics {
        business_outcome: outcome,
        sync_access_refresh: None,
        sync_subscriptions: Some(SyncSubscriptionsDiagnostics {
            trigger,
            schedule_key,
            skipped,
            skip_reason,
            log_available,
            log_download_path,
            collect,
            release,
            governance,
            social,
            notifications,
            releases_written,
            critical_events,
            recent_events: recent_events.to_vec(),
        }),
    }
}

/// Mirror the live `sync.access_refresh` result shape: the composite writes
/// `starred` / `releases` / `notifications` sections plus the task-level
/// freshness assessment, which the admin detail renders.
fn build_access_refresh_diagnostics(
    row: &RealtimeTaskDetailRow,
    events: &[TaskEventItem],
) -> TaskDiagnostics {
    let result_value = parse_json(row.result_json.as_deref());
    let result_object = result_value.as_ref().and_then(Value::as_object);
    let starred_object = json_get_object(result_object, "starred")
        .or_else(|| json_get_object(result_object, "star"));
    let releases_object = json_get_object(result_object, "releases")
        .or_else(|| json_get_object(result_object, "release"));
    let notifications_object = json_get_object(result_object, "notifications");
    let release_freshness_assessment = result_object
        .and_then(|object| object.get("release_freshness_assessment").cloned())
        .or_else(|| {
            events.iter().find_map(|event| {
                let payload = parse_json(Some(event.payload_json.as_str()))?;
                let object = payload.as_object()?;
                (json_get_string(Some(object), "stage").as_deref()
                    == Some("release_freshness_assessed"))
                .then(|| object.get("assessment").cloned())
                .flatten()
            })
        });
    let log_available = row
        .log_file_path
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(Path::new)
        .is_some_and(Path::is_file);
    let log_download_path = log_available.then(|| {
        format!(
            "/api/admin/jobs/realtime/{}/log",
            urlencoding::encode(&row.id)
        )
    });
    let diagnostics = SyncAccessRefreshDiagnostics {
        log_available,
        log_download_path,
        star_repos: json_get_i64(starred_object, "repos").unwrap_or(0),
        release_repos: json_get_i64(releases_object, "repositories")
            .or_else(|| json_get_i64(releases_object, "repos"))
            .unwrap_or(0),
        releases: json_get_i64(releases_object, "releases").unwrap_or(0),
        current_run_releases: json_get_i64(releases_object, "current_run_releases")
            .or_else(|| json_get_i64(result_object, "current_run_releases"))
            .unwrap_or(0),
        fetched_count: json_get_i64(releases_object, "fetched_count").unwrap_or(0),
        inserted_count: json_get_i64(releases_object, "inserted_count").unwrap_or(0),
        updated_count: json_get_i64(releases_object, "updated_count").unwrap_or(0),
        unchanged_count: json_get_i64(releases_object, "unchanged_count").unwrap_or(0),
        pages_fetched: json_get_i64(releases_object, "pages_fetched").unwrap_or(0),
        reused_fresh_count: json_get_i64(releases_object, "reused_fresh_count")
            .or_else(|| json_get_i64(result_object, "reused_fresh_count"))
            .unwrap_or(0),
        reused_running_count: json_get_i64(releases_object, "reused_running_count")
            .or_else(|| json_get_i64(result_object, "reused_running_count"))
            .unwrap_or(0),
        release_freshness_assessment,
        social_repo_stars: 0,
        social_followers: 0,
        social_events: 0,
        notifications: json_get_i64(notifications_object, "notifications").unwrap_or(0),
        social_error: json_get_string(result_object, "social_error"),
        notifications_error: json_get_string(result_object, "notifications_error"),
        failure: None,
    };
    let outcome = match row.status.as_str() {
        STATUS_FAILED => business_outcome(
            "failed",
            "访问同步失败",
            row.error_message
                .clone()
                .unwrap_or_else(|| "访问增量同步执行失败。".to_owned()),
        ),
        STATUS_CANCELED => {
            business_outcome("partial", "已取消", "访问增量同步已取消，结果可能不完整。")
        }
        STATUS_QUEUED | STATUS_RUNNING => business_outcome(
            "unknown",
            "处理中",
            "访问增量同步正在执行中，结果尚未稳定。",
        ),
        _ if diagnostics.social_error.is_some() || diagnostics.notifications_error.is_some() => {
            business_outcome(
                "partial",
                "部分成功",
                "Star / Release 已完成，但 social 或 Inbox 出现 best-effort 异常。",
            )
        }
        _ => business_outcome(
            "ok",
            "业务成功",
            "访问增量同步已完成 Star / Release / social / Inbox。",
        ),
    };
    TaskDiagnostics {
        business_outcome: outcome,
        sync_access_refresh: Some(diagnostics),
        sync_subscriptions: None,
    }
}

#[derive(Debug)]
struct SubscriptionSnapshot {
    collect: CollectDiagnostics,
    release: ReleaseDiagnostics,
    social: SocialDiagnostics,
    notifications: NotificationsDiagnostics,
    releases_written: i64,
}

#[derive(Debug, Clone, Copy)]
struct ProgressFill {
    all: bool,
    collect: bool,
    release: bool,
    social: bool,
    notifications: bool,
    releases_written: bool,
}

fn fill_from_progress_events(
    progress: &[TaskProgressEventRow],
    fill: ProgressFill,
    snapshot: &mut SubscriptionSnapshot,
) {
    for event in progress {
        if event.payload_json.is_empty() {
            continue;
        }
        let payload_value = parse_json(Some(event.payload_json.as_str()));
        let payload_object = payload_value.as_ref().and_then(Value::as_object);
        let Some(stage) = json_get_string(payload_object, "stage") else {
            continue;
        };
        let collect = &mut snapshot.collect;
        let release = &mut snapshot.release;
        let social = &mut snapshot.social;
        let notifications = &mut snapshot.notifications;
        let releases_written = &mut snapshot.releases_written;
        match stage.as_str() {
            "collect" => {
                if (fill.all || fill.collect)
                    && let Some(total_users) = json_get_i64(payload_object, "total_users")
                {
                    collect.total_users = total_users;
                }
            }
            "repo_collect" => {
                if (fill.all || fill.release)
                    && let Some(total_repos) = json_get_i64(payload_object, "total_repos")
                {
                    release.total_repos = total_repos;
                }
            }
            "release_attached" => {
                if fill.all || fill.release {
                    release.total_repos =
                        json_get_i64(payload_object, "repos").unwrap_or(release.total_repos);
                }
            }
            "release_progress" | "release_summary" => {
                if fill.all || fill.release {
                    release.total_repos =
                        json_get_i64(payload_object, "total_repos").unwrap_or(release.total_repos);
                    release.succeeded_repos = json_get_i64(payload_object, "succeeded_repos")
                        .unwrap_or(release.succeeded_repos);
                    release.failed_repos = json_get_i64(payload_object, "failed_repos")
                        .unwrap_or(release.failed_repos);
                    release.candidate_failures = json_get_i64(payload_object, "candidate_failures")
                        .unwrap_or(release.candidate_failures);
                    release.fetched_count = json_get_i64(payload_object, "fetched_count")
                        .unwrap_or(release.fetched_count);
                    release.inserted_count = json_get_i64(payload_object, "inserted_count")
                        .unwrap_or(release.inserted_count);
                    release.updated_count = json_get_i64(payload_object, "updated_count")
                        .unwrap_or(release.updated_count);
                    release.unchanged_count = json_get_i64(payload_object, "unchanged_count")
                        .unwrap_or(release.unchanged_count);
                    release.pages_fetched = json_get_i64(payload_object, "pages_fetched")
                        .unwrap_or(release.pages_fetched);
                }
                if fill.all || fill.releases_written {
                    *releases_written = json_get_i64(payload_object, "releases_written")
                        .unwrap_or(*releases_written);
                }
            }
            "social_progress" | "social_summary" => {
                if fill.all || fill.social {
                    social.total_users =
                        json_get_i64(payload_object, "total_users").unwrap_or(social.total_users);
                    social.succeeded_users = json_get_i64(payload_object, "succeeded_users")
                        .unwrap_or(social.succeeded_users);
                    social.failed_users =
                        json_get_i64(payload_object, "failed_users").unwrap_or(social.failed_users);
                    social.repo_stars =
                        json_get_i64(payload_object, "repo_stars").unwrap_or(social.repo_stars);
                    social.followers =
                        json_get_i64(payload_object, "followers").unwrap_or(social.followers);
                    social.events = json_get_i64(payload_object, "events").unwrap_or(social.events);
                }
            }
            "notifications_progress" | "notifications_summary" => {
                if fill.all || fill.notifications {
                    notifications.total_users = json_get_i64(payload_object, "total_users")
                        .unwrap_or(notifications.total_users);
                    notifications.succeeded_users = json_get_i64(payload_object, "succeeded_users")
                        .unwrap_or(notifications.succeeded_users);
                    notifications.failed_users = json_get_i64(payload_object, "failed_users")
                        .unwrap_or(notifications.failed_users);
                    notifications.notifications = json_get_i64(payload_object, "notifications")
                        .unwrap_or(notifications.notifications);
                }
            }
            _ => {}
        }
    }
}

fn business_outcome(code: &str, label: &str, message: impl Into<String>) -> BusinessOutcome {
    BusinessOutcome {
        code: code.to_owned(),
        label: label.to_owned(),
        message: message.into(),
    }
}

fn parse_json(raw: Option<&str>) -> Option<Value> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str(raw).ok()
}

fn json_value_to_i64(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    if let Some(number) = value.as_u64() {
        return i64::try_from(number).ok();
    }
    value
        .as_str()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<i64>().ok())
}

fn json_value_to_string(value: &Value) -> Option<String> {
    if let Some(raw) = value.as_str() {
        let trimmed = raw.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    (value.is_number() || value.is_boolean()).then(|| value.to_string())
}

fn json_value_to_bool(value: &Value) -> Option<bool> {
    if let Some(boolean) = value.as_bool() {
        return Some(boolean);
    }
    if let Some(number) = value.as_i64() {
        return Some(number != 0);
    }
    value.as_str().map(str::trim).and_then(|raw| match raw {
        "1" | "true" | "TRUE" => Some(true),
        "0" | "false" | "FALSE" => Some(false),
        _ => None,
    })
}

fn json_get_i64(object: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    object
        .and_then(|object| object.get(key))
        .and_then(json_value_to_i64)
}

fn json_get_string(object: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    object
        .and_then(|object| object.get(key))
        .and_then(json_value_to_string)
}

fn json_get_bool(object: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    object
        .and_then(|object| object.get(key))
        .and_then(json_value_to_bool)
}

fn json_get_object<'a>(
    object: Option<&'a Map<String, Value>>,
    key: &str,
) -> Option<&'a Map<String, Value>> {
    object
        .and_then(|object| object.get(key))
        .and_then(Value::as_object)
}

// ------------------------------------------------------------- task detail

const DETAIL_EVENT_LIMIT: i64 = 200;

#[derive(Debug, FromRow)]
struct RealtimeTaskDetailRow {
    id: String,
    task_type: String,
    status: String,
    source: String,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    cancel_requested: i64,
    error_message: Option<String>,
    payload_json: String,
    result_json: Option<String>,
    log_file_path: Option<String>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct RealtimeTaskDetailItem {
    id: String,
    task_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'static str>,
    task_group: Option<String>,
    legacy: bool,
    status: String,
    source: String,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    cancel_requested: bool,
    error_message: Option<String>,
    payload_json: String,
    result_json: Option<String>,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, FromRow)]
struct TaskEventItem {
    id: String,
    event_type: String,
    payload_json: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct TaskEventMeta {
    returned: i64,
    total: i64,
    limit: i64,
    truncated: bool,
}

#[derive(Debug, Serialize)]
struct RealtimeTaskDetailResponse {
    task: RealtimeTaskDetailItem,
    events: Vec<TaskEventItem>,
    event_meta: TaskEventMeta,
    diagnostics: Option<TaskDiagnostics>,
}

pub(super) async fn task_detail(
    State(state): State<PostgresServerState>,
    session: Session,
    AxumPath(task_id): AxumPath<String>,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    match load_task_detail(&state.runtime.pool, &task_id).await {
        Ok(Some(body)) => Json(body).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"code": "not_found", "message": "task not found"})),
        )
            .into_response(),
        Err(error) => database_error(error, "admin realtime task detail"),
    }
}

async fn load_task_detail(
    pool: &PgPool,
    task_id: &str,
) -> Result<Option<RealtimeTaskDetailResponse>, sqlx::Error> {
    let Some(row) = sqlx::query_as::<_, RealtimeTaskDetailRow>(
        "SELECT id, task_type, status, source, requested_by, parent_task_id, cancel_requested, \
         error_message, payload_json, result_json, log_file_path, created_at, started_at, \
         finished_at, updated_at \
         FROM public.job_tasks WHERE id = $1",
    )
    .bind(task_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let event_total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM public.job_task_events WHERE task_id = $1",
    )
    .bind(task_id)
    .fetch_one(pool)
    .await?;
    let events = sqlx::query_as::<_, TaskEventItem>(
        "SELECT id, event_type, payload_json, created_at \
         FROM public.job_task_events WHERE task_id = $1 \
         ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(task_id)
    .bind(DETAIL_EVENT_LIMIT)
    .fetch_all(pool)
    .await?;
    let returned = i64::try_from(events.len()).unwrap_or(DETAIL_EVENT_LIMIT);
    let event_total = event_total.max(returned);
    let event_meta = TaskEventMeta {
        returned,
        total: event_total,
        limit: DETAIL_EVENT_LIMIT,
        truncated: event_total > returned,
    };
    // Only the subscription task type has a legacy list/detail diagnostics
    // builder; the other task types keep the historical `null` payload.
    let diagnostics = if row.task_type == TASK_SYNC_SUBSCRIPTIONS {
        let ids = std::slice::from_ref(&row.id);
        let progress = load_progress_events(pool, ids)
            .await?
            .remove(&row.id)
            .unwrap_or_default();
        let subscription_events = load_subscription_events(pool, ids)
            .await?
            .remove(&row.id)
            .unwrap_or_default();
        let subscription_task = SubscriptionTaskRow {
            id: row.id.clone(),
            status: row.status.clone(),
            payload_json: row.payload_json.clone(),
            result_json: row.result_json.clone(),
            error_message: row.error_message.clone(),
            log_file_path: row.log_file_path.clone(),
        };
        Some(build_subscription_diagnostics(
            &subscription_task,
            &progress,
            &subscription_events,
        ))
    } else if row.task_type == "sync.access_refresh" {
        Some(build_access_refresh_diagnostics(&row, &events))
    } else {
        None
    };
    Ok(Some(RealtimeTaskDetailResponse {
        task: RealtimeTaskDetailItem {
            id: row.id,
            label: admin_job_groups::task_type_label(&row.task_type),
            task_group: admin_job_groups::group_for_task_type(&row.task_type)
                .map(|group| group.key.to_owned()),
            legacy: admin_job_groups::is_legacy_task_type(&row.task_type),
            task_type: row.task_type,
            status: row.status,
            source: row.source,
            requested_by: row.requested_by,
            parent_task_id: row.parent_task_id,
            cancel_requested: row.cancel_requested != 0,
            error_message: row.error_message,
            payload_json: row.payload_json,
            result_json: row.result_json,
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            updated_at: row.updated_at,
        },
        events,
        event_meta,
        diagnostics,
    }))
}

// -------------------------------------------------------------- SSE stream

#[derive(Debug, Clone)]
struct StreamCursor {
    at: DateTime<Utc>,
    id: String,
}

#[derive(Debug, Clone)]
struct StreamCursors {
    job: StreamCursor,
    llm: StreamCursor,
}

#[derive(Debug, FromRow)]
struct JobStreamRow {
    id: String,
    task_id: String,
    task_type: String,
    status: String,
    event_type: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct LlmStreamRow {
    id: String,
    call_id: String,
    status: String,
    source: String,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    event_type: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct JobStreamPayload {
    event_id: String,
    task_id: String,
    task_type: String,
    status: String,
    event_type: String,
    created_at: String,
}

#[derive(Debug, Serialize)]
struct LlmStreamPayload {
    event_id: String,
    call_id: String,
    status: String,
    source: String,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    event_type: String,
    created_at: String,
}

pub(super) async fn events_stream(
    State(state): State<PostgresServerState>,
    session: Session,
    headers: HeaderMap,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return require_admin_response(status);
    }
    let pool = state.runtime.pool.clone();
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let cursors = resolve_stream_cursors(&pool, last_event_id.as_deref()).await;
    let events = stream! {
        let _metrics_guard = crate::metrics::SseGuard::new("/api/admin/jobs/events");
        let StreamCursors {
            mut job,
            mut llm,
        } = cursors;
        // Complete the SSE handshake immediately so the client connection
        // state settles before the first read interval.
        yield Ok::<Event, Infallible>(Event::default().comment("stream-ready"));
        let mut tick: u64 = 0;
        loop {
            for row in load_job_event_batch(&pool, &job).await {
                job = StreamCursor { at: row.created_at, id: row.id.clone() };
                let payload = JobStreamPayload {
                    event_id: row.id.clone(),
                    task_id: row.task_id,
                    task_type: row.task_type,
                    status: row.status,
                    event_type: row.event_type,
                    created_at: row.created_at.to_rfc3339(),
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("job-{}", row.id))
                        .event("job.event")
                        .data(data),
                );
            }

            // The TEXT timestamp column behind the LLM event source cannot use
            // an index through the guarded timestamp cast the imported schema
            // needs, so each poll is a bounded sequential read. Sample it one
            // tick in `STREAM_TEXT_SOURCE_TICK_INTERVAL` instead of every
            // interval; the admin UI debounces refreshes far above that rate.
            if tick.is_multiple_of(STREAM_TEXT_SOURCE_TICK_INTERVAL) {
                for row in load_llm_event_batch(&pool, &llm).await {
                llm = StreamCursor { at: row.created_at, id: row.id.clone() };
                let payload = LlmStreamPayload {
                    event_id: row.id.clone(),
                    call_id: row.call_id,
                    status: row.status,
                    source: row.source,
                    requested_by: row.requested_by,
                    parent_task_id: row.parent_task_id,
                    event_type: row.event_type,
                    created_at: row.created_at.to_rfc3339(),
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("llm-{}", row.id))
                        .event("llm.call")
                        .data(data),
                );
            }
            }

            tick = tick.wrapping_add(1);
            sleep(STREAM_POLL_INTERVAL).await;
        }
    };

    Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(STREAM_KEEP_ALIVE_INTERVAL)
                .text("keep-alive"),
        )
        .into_response()
}

async fn resolve_stream_cursors(pool: &PgPool, last_event_id: Option<&str>) -> StreamCursors {
    let mut cursors = StreamCursors {
        job: max_job_cursor(pool).await.unwrap_or_else(now_cursor),
        llm: max_llm_cursor(pool).await.unwrap_or_else(now_cursor),
    };
    let Some(last_event_id) = last_event_id else {
        return cursors;
    };
    if let Some(event_id) = last_event_id.strip_prefix("job-")
        && let Some(cursor) = job_cursor_by_id(pool, event_id).await
    {
        cursors.job = cursor;
    } else if let Some(event_id) = last_event_id.strip_prefix("llm-")
        && let Some(cursor) = llm_cursor_by_id(pool, event_id).await
    {
        cursors.llm = cursor;
    }
    cursors
}

fn now_cursor() -> StreamCursor {
    StreamCursor {
        at: Utc::now(),
        id: String::new(),
    }
}

async fn max_job_cursor(pool: &PgPool) -> Option<StreamCursor> {
    sqlx::query_as::<_, (DateTime<Utc>, String)>(
        "SELECT created_at, id FROM public.job_task_events ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|(at, id)| StreamCursor { at, id })
}

async fn max_llm_cursor(pool: &PgPool) -> Option<StreamCursor> {
    sqlx::query_as::<_, (DateTime<Utc>, String)>(
        "SELECT CASE WHEN pg_input_is_valid(created_at::text, 'timestamptz')
                     THEN created_at::timestamptz END AS created_at, id
         FROM public.llm_call_events
         WHERE pg_input_is_valid(created_at::text, 'timestamptz')
         ORDER BY created_at::timestamptz DESC, id DESC
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|(at, id)| StreamCursor { at, id })
}

async fn job_cursor_by_id(pool: &PgPool, event_id: &str) -> Option<StreamCursor> {
    sqlx::query_as::<_, (DateTime<Utc>, String)>(
        "SELECT created_at, id FROM public.job_task_events WHERE id = $1",
    )
    .bind(event_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|(at, id)| StreamCursor { at, id })
}

async fn llm_cursor_by_id(pool: &PgPool, event_id: &str) -> Option<StreamCursor> {
    sqlx::query_as::<_, (DateTime<Utc>, String)>(
        "SELECT CASE WHEN pg_input_is_valid(created_at::text, 'timestamptz')
                     THEN created_at::timestamptz END AS created_at, id
         FROM public.llm_call_events WHERE id = $1",
    )
    .bind(event_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|(at, id)| StreamCursor { at, id })
}

async fn load_job_event_batch(pool: &PgPool, cursor: &StreamCursor) -> Vec<JobStreamRow> {
    sqlx::query_as::<_, JobStreamRow>(
        "SELECT e.id, e.task_id, t.task_type, t.status, e.event_type, e.created_at
         FROM public.job_task_events e
         JOIN public.job_tasks t ON t.id = e.task_id
         WHERE (e.created_at, e.id) > ($1, $2)
         ORDER BY e.created_at ASC, e.id ASC
         LIMIT $3",
    )
    .bind(cursor.at)
    .bind(cursor.id.as_str())
    .bind(STREAM_BATCH_LIMIT)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

async fn load_llm_event_batch(pool: &PgPool, cursor: &StreamCursor) -> Vec<LlmStreamRow> {
    sqlx::query_as::<_, LlmStreamRow>(
        "SELECT id, call_id, status, source, requested_by, parent_task_id, event_type,
                CASE WHEN pg_input_is_valid(created_at::text, 'timestamptz')
                     THEN created_at::timestamptz END AS created_at
         FROM public.llm_call_events
         WHERE (CASE WHEN pg_input_is_valid(created_at::text, 'timestamptz')
                     THEN created_at::timestamptz END, id) > ($1, $2)
         ORDER BY created_at::timestamptz ASC, id ASC
         LIMIT $3",
    )
    .bind(cursor.at)
    .bind(cursor.id.as_str())
    .bind(STREAM_BATCH_LIMIT)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The backlog reuses `brief_snapshot_is_visible`, whose parser is RFC3339
    /// only: the query must hand it that shape, or every generated snapshot
    /// counts as owed and the segment never drains.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_brief_backlog_drains_when_the_snapshot_is_visible() -> anyhow::Result<()> {
        let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
        let admin = sqlx::PgPool::connect(&admin_url).await?;
        let database = format!("brief_backlog_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = sqlx::PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY CHECK (id = 1), daily_brief_schedule_local_time text NOT NULL);
                CREATE TABLE public.users(id text PRIMARY KEY, is_disabled bigint NOT NULL, paused_at text, daily_brief_time_zone text);
                CREATE TABLE public.briefs(id text PRIMARY KEY, user_id text NOT NULL, date text NOT NULL, window_start_utc text, window_end_utc text, effective_time_zone text, effective_local_boundary text, generation_source text NOT NULL, content_markdown text NOT NULL, created_at text NOT NULL, updated_at text NOT NULL);
                INSERT INTO public.admin_runtime_settings(id, daily_brief_schedule_local_time) VALUES (1, '00:00');
                INSERT INTO public.users(id, is_disabled, paused_at, daily_brief_time_zone) VALUES ('u1', 0, NULL, 'UTC');
                "#,
            )
            .execute(&pool)
            .await?;
            let now = chrono::DateTime::parse_from_rfc3339("2026-12-07T12:00:00Z")?
                .with_timezone(&Utc);
            // The imported schema stores these timestamps as RFC3339 text.
            let now_text = now.to_rfc3339();
            let local_time = chrono::NaiveTime::from_hms_opt(0, 0, 0).expect("midnight");
            assert_eq!(
                load_brief_backlog(&pool, "UTC", local_time, now).await?,
                1,
                "a due user without a brief is owed one"
            );
            sqlx::query(
                "INSERT INTO public.briefs(id, user_id, date, window_start_utc, window_end_utc, effective_time_zone, effective_local_boundary, generation_source, content_markdown, created_at, updated_at) VALUES ('b1', 'u1', '2026-12-06', '2026-12-05T00:00:00Z', '2026-12-06T00:00:00Z', 'UTC', '2026-12-06', 'scheduled', 'x', $1, $1)",
            )
            .bind(now_text)
            .execute(&pool)
            .await?;
            assert_eq!(
                load_brief_backlog(&pool, "UTC", local_time, now).await?,
                0,
                "a generated, visible brief drains the backlog"
            );
            Ok(())
        }
        .await;
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(&admin)
            .await?;
        admin.close().await;
        result
    }

    #[test]
    fn brief_backlog_waits_for_the_local_generation_time() {
        let preferences = crate::briefs::DailyBriefPreferences {
            local_time: chrono::NaiveTime::from_hms_opt(6, 0, 0).expect("06:00"),
            time_zone: "Asia/Shanghai".to_owned(),
        };
        // 05:59 local: not due yet, so the user is not counted as owed.
        let before = chrono::DateTime::parse_from_rfc3339("2026-12-07T21:59:00Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        assert!(!brief_is_due(&preferences, before));
        // 06:00 local: due.
        let due = chrono::DateTime::parse_from_rfc3339("2026-12-07T22:00:00Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        assert!(brief_is_due(&preferences, due));
    }

    #[test]
    fn realtime_list_accepts_a_consumer_group_filter() {
        let query: RealtimeTasksQuery = serde_json::from_value(json!({"consumer_group": "polish"}))
            .expect("consumer group filter parses");
        assert_eq!(query.consumer_group.as_deref(), Some("polish"));

        let unfiltered: RealtimeTasksQuery =
            serde_json::from_value(json!({})).expect("an unfiltered query parses");
        assert!(unfiltered.consumer_group.is_none());
    }

    #[test]
    fn queue_view_groups_job_rows_and_drops_ungrouped_types() {
        let now = Utc::now();
        let rows = vec![
            (
                "sync.starred".to_owned(),
                "queued".to_owned(),
                2_i64,
                Some(now - chrono::Duration::seconds(30)),
            ),
            (
                "sync.notifications".to_owned(),
                "queued".to_owned(),
                1_i64,
                Some(now - chrono::Duration::seconds(90)),
            ),
            (
                "sync.starred".to_owned(),
                "running".to_owned(),
                1_i64,
                Some(now),
            ),
            (
                "sync.subscriptions".to_owned(),
                "queued".to_owned(),
                5_i64,
                Some(now),
            ),
        ];
        let counts = merge_group_task_counts(rows);
        let star = counts.get("star").expect("star group");
        assert_eq!(star.queued, 3);
        assert_eq!(star.running, 1);
        // The oldest queued row decides how long the group has been waiting.
        assert_eq!(
            star.oldest_queued,
            Some(now - chrono::Duration::seconds(90))
        );
        // An imported-only type contributes to no group at all.
        assert_eq!(counts.len(), 1);
    }

    #[test]
    fn queue_view_failures_are_grouped_and_ungrouped_types_are_dropped() {
        let rows = vec![
            ("brief.generate".to_owned(), 2_i64),
            ("sync.subscriptions".to_owned(), 7_i64),
        ];
        let failed = merge_group_failures(rows);
        assert_eq!(failed.get("brief").copied(), Some(2));
        assert_eq!(failed.len(), 1);
    }

    #[test]
    fn postgres_admin_jobs_task_group_keys_derive_from_group_table() {
        assert!(task_group_task_types("all").is_none());
        assert!(task_group_task_types("").is_none());
        assert!(task_group_task_types("unknown-group").is_none());

        let user_sync = task_group_task_types("user_sync").expect("user_sync lane");
        assert_eq!(user_sync, vec![crate::postgres_tasks::TASK_SYNC_STARRED]);

        let sync = task_group_task_types("sync").expect("sync group");
        assert!(sync.contains(&crate::postgres_tasks::TASK_SYNC_RELEASES));
        assert!(!sync.contains(&crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS));

        assert!(task_group_task_types("translation").is_none());
        let operations = task_group_task_types("operations").expect("operations group");
        assert!(operations.contains(&crate::postgres_tasks::TASK_POLISH_BACKFILL));
        assert!(operations.contains(&admin_job_groups::TASK_TRANSLATION_GENERATE));

        let legacy = task_group_task_types("legacy").expect("legacy filter");
        assert!(legacy.contains(&crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS));
        assert!(!legacy.contains(&admin_job_groups::TASK_TRANSLATION_GENERATE));
        assert!(
            !admin_job_groups::runtime_task_types()
                .any(|task_type| task_type.starts_with("translate."))
        );
    }

    #[test]
    fn plan_task_catalogue_covers_every_runtime_type() {
        let catalogue = task_catalogue();
        assert_eq!(
            catalogue.len(),
            admin_job_groups::runtime_task_specs().count()
        );
        assert!(catalogue.iter().all(|item| !item.label.is_empty()));
        assert_eq!(
            catalogue
                .iter()
                .filter(|item| item.lane == "scheduled")
                .count(),
            admin_job_groups::lane_task_types(admin_job_groups::AdminJobTaskLane::Scheduled)
                .count()
        );
        let polish = catalogue
            .iter()
            .find(|item| item.task_type == crate::postgres_tasks::TASK_POLISH_BACKFILL)
            .expect("polish backfill in catalogue");
        assert!(polish.triggerable);
        assert_eq!(polish.trigger_params.len(), 1);
    }

    #[test]
    fn postgres_admin_jobs_runtime_groups_exclude_legacy_history() {
        for task_type in admin_job_groups::runtime_task_types() {
            assert!(!admin_job_groups::is_legacy_task_type(task_type));
        }
        assert!(
            admin_job_groups::runtime_task_types()
                .any(|task_type| task_type == admin_job_groups::TASK_TRANSLATION_GENERATE)
        );
    }

    fn run_task_row(
        id: &str,
        task_type: &str,
        status: &str,
        payload: &str,
        result: Option<&str>,
        created_at: DateTime<Utc>,
        finished_at: Option<DateTime<Utc>>,
    ) -> SubscriptionRunTaskRow {
        SubscriptionRunTaskRow {
            id: id.to_owned(),
            task_type: task_type.to_owned(),
            status: status.to_owned(),
            schedule_key: Some("interval:10:1795485000".to_owned()),
            payload_json: Some(payload.to_owned()),
            result_json: result.map(ToOwned::to_owned),
            error_message: None,
            created_at,
            finished_at,
        }
    }

    fn run_timestamp(minute: u32) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&format!("2026-11-24T01:{minute:02}:00Z"))
            .expect("timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn subscription_run_groups_release_and_notification_totals_per_schedule_key() {
        let created = run_timestamp(50);
        let run = summarize_subscription_run(
            "interval:10:1795485000".to_owned(),
            created,
            vec![
                run_task_row(
                    "release-a",
                    crate::postgres_tasks::TASK_SYNC_RELEASES,
                    STATUS_SUCCEEDED,
                    r#"{"user_id":"user-a"}"#,
                    Some(
                        r#"{"repositories":433,"releases":13317,"failed_count":1,"degraded":true,"user_id":"user-a"}"#,
                    ),
                    created,
                    Some(run_timestamp(54)),
                ),
                run_task_row(
                    "notifications-a",
                    crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
                    STATUS_SUCCEEDED,
                    r#"{"user_id":"user-a"}"#,
                    Some(r#"{"notifications":139,"user_id":"user-a"}"#),
                    created,
                    Some(run_timestamp(53)),
                ),
                run_task_row(
                    "release-b",
                    crate::postgres_tasks::TASK_SYNC_RELEASES,
                    STATUS_FAILED,
                    r#"{"user_id":"user-b"}"#,
                    None,
                    created,
                    Some(run_timestamp(52)),
                ),
            ],
        );
        assert_eq!(run.status, "partial");
        assert_eq!(run.users, 2);
        assert_eq!(run.releases.tasks, 2);
        assert_eq!(run.releases.succeeded, 1);
        assert_eq!(run.releases.failed, 1);
        assert_eq!(run.releases.repositories, 433);
        assert_eq!(run.releases.releases, 13317);
        assert_eq!(run.releases.failed_repositories, 1);
        assert_eq!(run.releases.degraded_tasks, 1);
        assert_eq!(run.notifications.tasks, 1);
        assert_eq!(run.notifications.notifications, 139);
        assert_eq!(run.finished_at, Some(run_timestamp(54)));
    }

    #[test]
    fn subscription_run_status_prefers_pending_work_over_failures() {
        let mut queued = run_task_row(
            "release-a",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_QUEUED,
            r#"{"user_id":"user-a"}"#,
            None,
            run_timestamp(50),
            None,
        );
        let failed = run_task_row(
            "release-b",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_FAILED,
            r#"{"user_id":"user-b"}"#,
            None,
            run_timestamp(50),
            Some(run_timestamp(51)),
        );
        let run = summarize_subscription_run(
            "interval:10:1795485000".to_owned(),
            run_timestamp(50),
            vec![queued.clone(), failed.clone()],
        );
        assert_eq!(run.status, STATUS_QUEUED);
        assert_eq!(run.finished_at, None);

        queued.status = STATUS_RUNNING.to_owned();
        let run = summarize_subscription_run(
            "interval:10:1795485000".to_owned(),
            run_timestamp(50),
            vec![queued, failed],
        );
        assert_eq!(run.status, STATUS_RUNNING);
        assert_eq!(run.finished_at, None);
    }

    #[test]
    fn subscription_run_status_reports_all_failed_runs() {
        let run = summarize_subscription_run(
            "interval:10:1795485000".to_owned(),
            run_timestamp(50),
            vec![
                run_task_row(
                    "release-a",
                    crate::postgres_tasks::TASK_SYNC_RELEASES,
                    STATUS_FAILED,
                    r#"{"user_id":"user-a"}"#,
                    None,
                    run_timestamp(50),
                    Some(run_timestamp(51)),
                ),
                run_task_row(
                    "notifications-a",
                    crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
                    "cancelled",
                    r#"{"user_id":"user-a"}"#,
                    None,
                    run_timestamp(50),
                    Some(run_timestamp(51)),
                ),
            ],
        );
        assert_eq!(run.status, STATUS_FAILED);
    }

    #[test]
    fn imported_subscription_run_maps_into_the_same_run_shape() {
        let created = run_timestamp(30);
        let run = summarize_imported_subscription_run(
            "sub-1".to_owned(),
            created,
            SubscriptionRunTaskRow {
                id: "sub-1".to_owned(),
                task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS.to_owned(),
                status: STATUS_SUCCEEDED.to_owned(),
                schedule_key: Some("daily-06".to_owned()),
                payload_json: Some(
                    r#"{"trigger":"schedule","schedule_key":"daily-06"}"#.to_owned(),
                ),
                result_json: Some(
                    r#"{"collect":{"total_users":7},"release":{"succeeded_repos":3,"failed_repos":1},"social":{"failed_users":0},"notifications":{"failed_users":0,"notifications":12},"releases_written":30,"critical_events":1}"#
                        .to_owned(),
                ),
                error_message: None,
                created_at: created,
                finished_at: Some(run_timestamp(31)),
            },
        );
        assert_eq!(run.schedule_key, "daily-06");
        assert_eq!(run.status, "partial");
        assert_eq!(run.users, 7);
        assert_eq!(run.releases.repositories, 3);
        assert_eq!(run.releases.releases, 30);
        assert_eq!(run.releases.failed_repositories, 1);
        assert_eq!(run.releases.degraded_tasks, 1);
        assert_eq!(run.notifications.notifications, 12);
        assert_eq!(
            run.tasks[0].task_type,
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS
        );
        assert_eq!(run.tasks[0].repositories, Some(3));
        assert_eq!(run.finished_at, Some(run_timestamp(31)));
    }

    #[test]
    fn imported_skipped_subscription_run_keeps_skipped_status() {
        let created = run_timestamp(20);
        let run = summarize_imported_subscription_run(
            "sub-skipped".to_owned(),
            created,
            SubscriptionRunTaskRow {
                id: "sub-skipped".to_owned(),
                task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS.to_owned(),
                status: STATUS_SUCCEEDED.to_owned(),
                schedule_key: None,
                payload_json: Some(
                    r#"{"trigger":"schedule","schedule_key":"daily-07"}"#.to_owned(),
                ),
                result_json: Some(
                    r#"{"skipped":true,"skip_reason":"previous_run_active"}"#.to_owned(),
                ),
                error_message: None,
                created_at: created,
                finished_at: Some(created),
            },
        );
        assert_eq!(run.status, "skipped");
        assert_eq!(run.schedule_key, "daily-07");
    }

    #[test]
    fn imported_legacy_subscription_run_falls_back_to_star_users() {
        let created = run_timestamp(40);
        let run = summarize_imported_subscription_run(
            "sub-legacy".to_owned(),
            created,
            SubscriptionRunTaskRow {
                id: "sub-legacy".to_owned(),
                task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS.to_owned(),
                status: STATUS_SUCCEEDED.to_owned(),
                schedule_key: Some("2026-03-08T11:30".to_owned()),
                payload_json: Some(
                    r#"{"trigger":"schedule","schedule_key":"2026-03-08T11:30"}"#.to_owned(),
                ),
                result_json: Some(
                    r#"{"star":{"total_users":1,"succeeded_users":1,"failed_users":0,"total_repos":201},"release":{"succeeded_repos":201,"failed_repos":0},"releases_written":21961,"critical_events":0}"#
                        .to_owned(),
                ),
                error_message: None,
                created_at: created,
                finished_at: Some(run_timestamp(41)),
            },
        );
        assert_eq!(run.status, "succeeded");
        assert_eq!(run.users, 1);
        assert_eq!(run.releases.repositories, 201);
        assert_eq!(run.releases.releases, 21961);
    }
}
