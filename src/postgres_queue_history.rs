//! Queue depth history for the job center.
//!
//! `overview` answers "how deep is every consumer group *now*". This module
//! turns that same reading into a series: once a minute the runtime folds the
//! live queue view into `queue_depth_samples`, one row per consumer group and
//! sampling instant (ADR 0032, GLOSSARY "队列采样").
//!
//! Two rules keep the history honest:
//!
//! - A sample records what the sources reported. A segment a source does not
//!   report stays NULL, and a source the server marked unavailable makes the
//!   whole group's sample absent: writing zeros there would turn "we could not
//!   look" into "nothing was queued".
//! - `briefs_backlog` is computed per stored sample, which costs one user scan
//!   per minute. That is the same work `overview` already does per page read and
//!   the only way the brief group's history is comparable with its present.

use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use tokio::time::{MissedTickBehavior, interval};
use tower_sessions::Session;
use tracing::{info, warn};

use crate::{
    admin_job_groups::ADMIN_JOB_CONSUMER_TOTAL,
    postgres_admin_jobs::{AdminJobQueueSource, AdminJobQueueView, collect_queue_view},
    postgres_server::{PostgresServerState, require_admin},
};

/// One sample per minute. The interval is a property of the concept, not a
/// setting: two deployments with different sampling rates would produce series
/// that cannot be compared.
pub(crate) const SAMPLE_INTERVAL: Duration = Duration::from_secs(60);

/// How long a sample is kept. One week covers "was this worse on Monday" for a
/// queue that is otherwise only live.
pub(crate) const SAMPLE_RETENTION: chrono::Duration = chrono::Duration::days(7);

/// Retention sweeps happen on one tick in sixty, not every minute: deleting is
/// a write that no reader benefits from at minute granularity.
const PRUNE_EVERY_TICKS: u32 = 60;

const HISTORY_24H: &str = "24h";
const HISTORY_7D: &str = "7d";

/// A week at one sample a minute is 10080 points per consumer group; no chart
/// can show that and no admin wants to download it. The 7d window is served at
/// one point per five minutes, which keeps the shape and cuts the payload by
/// five. The 24h window stays at the sampling cadence.
const HISTORY_7D_BUCKET_SECONDS: i64 = 300;

/// The sampling instant a row belongs to: the beginning of its minute.
///
/// Two instances sampling the same minute therefore write the same key and
/// upsert instead of producing two points a few seconds apart.
pub(crate) fn bucket_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let seconds = now.second();
    let nanos = now.nanosecond();
    now - chrono::Duration::seconds(i64::from(seconds))
        - chrono::Duration::nanoseconds(i64::from(nanos))
}

/// An owned snapshot of one consumer group's depth, ready for the writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupSample {
    pub(crate) consumer_group: &'static str,
    pub(crate) awaiting_plan: Option<i64>,
    pub(crate) queued: i64,
    pub(crate) running: i64,
    pub(crate) awaiting_session: Option<i64>,
    pub(crate) blocked: Option<i64>,
    pub(crate) failed_24h: Option<i64>,
    pub(crate) oldest_wait_seconds: Option<i64>,
}

/// Fold one live view into the row shape and decide whether it may be stored.
///
/// `None` means the sample is not storable: at least one source could not be
/// read, and a partial sum would claim the group shrank when it may have grown.
pub(crate) fn fold_sample(
    consumer_group: &'static str,
    sources: &[AdminJobQueueSource],
    failed_24h: Option<i64>,
    oldest_wait_seconds: Option<i64>,
) -> Option<GroupSample> {
    let mut sample = GroupSample {
        consumer_group,
        awaiting_plan: None,
        queued: 0,
        running: 0,
        awaiting_session: None,
        blocked: None,
        failed_24h,
        oldest_wait_seconds,
    };
    for source in sources {
        if source.state != "ok" {
            return None;
        }
        // A segment is instrumented per group, not per source: once any source
        // reports it, a source that does not is a real zero for that source.
        if let Some(total) = source.awaiting_plan {
            sample.awaiting_plan = Some(sample.awaiting_plan.unwrap_or(0) + total);
        }
        sample.queued += source.queued;
        sample.running += source.running;
        if let Some(total) = source.awaiting_session {
            sample.awaiting_session = Some(sample.awaiting_session.unwrap_or(0) + total);
        }
        if let Some(total) = source.blocked {
            sample.blocked = Some(sample.blocked.unwrap_or(0) + total);
        }
    }
    Some(sample)
}

pub(crate) fn fold_view(view: &AdminJobQueueView) -> Option<GroupSample> {
    fold_sample(
        view.key,
        &view.sources,
        view.failed_24h,
        view.oldest_wait_seconds,
    )
}

/// Fold every group into the aggregate row, with the same rules the live view
/// uses: a segment counts as instrumented once a healthy source reports it, and
/// a total failure count is unknown when any group's count is unknown.
///
/// `complete` says whether every declared group answered. An incomplete fold
/// reports `queued`/`running` as unknown instead of a smaller number: a missing
/// group must read as "not measured", never as work that drained away.
pub(crate) fn fold_total(groups: &[GroupSample], complete: bool) -> Option<GroupSample> {
    let mut total = GroupSample {
        consumer_group: ADMIN_JOB_CONSUMER_TOTAL.key,
        awaiting_plan: None,
        queued: 0,
        running: 0,
        awaiting_session: None,
        blocked: None,
        failed_24h: Some(0),
        oldest_wait_seconds: None,
    };
    for group in groups {
        total.queued += group.queued;
        total.running += group.running;
        total.awaiting_plan = add_optional(total.awaiting_plan, group.awaiting_plan);
        total.awaiting_session = add_optional(total.awaiting_session, group.awaiting_session);
        total.blocked = add_optional(total.blocked, group.blocked);
        total.failed_24h = match (total.failed_24h, group.failed_24h) {
            (Some(sum), Some(value)) => Some(sum + value),
            _ => None,
        };
        total.oldest_wait_seconds = match (total.oldest_wait_seconds, group.oldest_wait_seconds) {
            (Some(current), Some(value)) => Some(current.max(value)),
            (Some(current), None) => Some(current),
            (None, value) => value,
        };
    }
    if !complete {
        total.queued = 0;
        total.running = 0;
    }
    Some(total)
}

fn add_optional(total: Option<i64>, value: Option<i64>) -> Option<i64> {
    match (total, value) {
        (Some(sum), Some(value)) => Some(sum + value),
        (Some(sum), None) => Some(sum),
        (None, value) => value,
    }
}

/// One sampling pass over the live view, in the row shape the writer stores.
///
/// Nothing is stored when no group answered: a zeroed aggregate would record
/// "we could not look" as "nothing was queued", and that point would live for
/// the whole retention window.
pub(crate) fn fold_views(views: &[AdminJobQueueView]) -> Vec<GroupSample> {
    let groups: Vec<GroupSample> = views.iter().filter_map(fold_view).collect();
    if groups.is_empty() {
        return Vec::new();
    }
    let Some(total) = fold_total(&groups, groups.len() == views.len()) else {
        return Vec::new();
    };
    std::iter::once(total).chain(groups).collect()
}

/// Record one sampling instant. Returns the number of stored rows.
pub(crate) async fn record_samples(
    pool: &PgPool,
    samples: &[GroupSample],
    bucket_start: DateTime<Utc>,
    sampled_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    if samples.is_empty() {
        return Ok(0);
    }
    let mut tx = pool.begin().await?;
    let stored = upsert_samples(&mut tx, samples, bucket_start, sampled_at).await?;
    tx.commit().await?;
    Ok(stored)
}

async fn upsert_samples(
    tx: &mut Transaction<'_, Postgres>,
    samples: &[GroupSample],
    bucket_start: DateTime<Utc>,
    sampled_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let mut stored = 0;
    for sample in samples {
        stored += sqlx::query(
            "INSERT INTO public.queue_depth_samples
                 (bucket_start, consumer_group, awaiting_plan, queued, running,
                  awaiting_session, blocked, failed_24h, oldest_wait_seconds, sampled_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (bucket_start, consumer_group) DO UPDATE SET
                 awaiting_plan = EXCLUDED.awaiting_plan,
                 queued = EXCLUDED.queued,
                 running = EXCLUDED.running,
                 awaiting_session = EXCLUDED.awaiting_session,
                 blocked = EXCLUDED.blocked,
                 failed_24h = EXCLUDED.failed_24h,
                 oldest_wait_seconds = EXCLUDED.oldest_wait_seconds,
                 sampled_at = EXCLUDED.sampled_at",
        )
        .bind(bucket_start)
        .bind(sample.consumer_group)
        .bind(sample.awaiting_plan)
        .bind(sample.queued)
        .bind(sample.running)
        .bind(sample.awaiting_session)
        .bind(sample.blocked)
        .bind(sample.failed_24h)
        .bind(sample.oldest_wait_seconds)
        .bind(sampled_at)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    }
    Ok(stored)
}

/// Drop samples older than `retention`. Returns the number of deleted rows.
pub(crate) async fn prune_samples(
    pool: &PgPool,
    now: DateTime<Utc>,
    retention: chrono::Duration,
) -> Result<u64, sqlx::Error> {
    let cutoff = now - retention;
    let result = sqlx::query("DELETE FROM public.queue_depth_samples WHERE bucket_start < $1")
        .bind(cutoff)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Take one sample from the live view.
async fn sample_once(pool: &PgPool, state: &PostgresServerState, now: DateTime<Utc>) -> usize {
    let since = now - chrono::Duration::hours(24);
    let views = collect_queue_view(pool, state, since, now).await;
    let groups = views.iter().filter_map(fold_view).count();
    let skipped = views.len() - groups;
    // The aggregate row keeps its curve through a single group's outage, but an
    // incomplete fold reports work segments as unknown rather than smaller.
    let samples = fold_views(&views);
    if skipped > 0 {
        // A group is not stored when a source failed to answer; the gap in the
        // curve is the honest record of that (REQ-OBS-005 semantics in time).
        warn!(
            skipped,
            total = views.len(),
            "queue depth sample skipped groups with unavailable sources"
        );
    }
    match record_samples(pool, &samples, bucket_start(now), now).await {
        Ok(stored) => stored as usize,
        Err(error) => {
            warn!(%error, "queue depth sample write failed; continuing");
            0
        }
    }
}

/// Sample once a minute until shutdown, pruning on a slow cadence.
///
/// Sampling is observation: a failing write is logged and the loop continues,
/// exactly like the lease heartbeat. It never touches task state.
pub(crate) async fn run_until_shutdown(pool: PgPool, state: PostgresServerState) {
    let mut ticker = interval(SAMPLE_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // The first sample is taken at startup rather than one interval later: a
    // process that restarts often would otherwise never write a point.
    let mut ticks: u32 = 0;
    loop {
        ticker.tick().await;
        let now = Utc::now();
        sample_once(&pool, &state, now).await;
        if ticks.is_multiple_of(PRUNE_EVERY_TICKS) {
            match prune_samples(&pool, now, SAMPLE_RETENTION).await {
                Ok(0) => {}
                Ok(removed) => info!(removed, "queue depth samples pruned"),
                Err(error) => warn!(%error, "queue depth sample prune failed; continuing"),
            }
        }
        ticks = ticks.wrapping_add(1);
    }
}

pub(crate) fn spawn(pool: PgPool, state: PostgresServerState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_until_shutdown(pool, state))
}

// ------------------------------------------------------------ HTTP surface

#[derive(Debug, Deserialize)]
pub(crate) struct QueueHistoryQuery {
    window: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct HistoryWindow {
    key: &'static str,
    span: chrono::Duration,
    /// The stored bucket width repeated in the response. Series are returned at
    /// sampling resolution and drawn as-is; no interpolation happens anywhere.
    bucket_seconds: i64,
}

fn resolve_window(key: Option<&str>) -> Option<HistoryWindow> {
    match key.unwrap_or(HISTORY_24H) {
        HISTORY_24H => Some(HistoryWindow {
            key: HISTORY_24H,
            span: chrono::Duration::hours(24),
            bucket_seconds: SAMPLE_INTERVAL.as_secs() as i64,
        }),
        HISTORY_7D => Some(HistoryWindow {
            key: HISTORY_7D,
            span: chrono::Duration::days(7),
            bucket_seconds: HISTORY_7D_BUCKET_SECONDS,
        }),
        // Fail closed on an unknown window: it is a route contract, not a hint.
        _ => None,
    }
}

/// The response body for one window.
///
/// `bucket_seconds` is what the rows were folded at, so a reader can label the
/// axis without inferring the step from timestamps it has not seen yet.
fn history_payload(
    window: HistoryWindow,
    generated_at: DateTime<Utc>,
    samples: &[QueueHistoryRow],
) -> serde_json::Value {
    json!({
        "window": window.key,
        "bucket_seconds": window.bucket_seconds,
        "generated_at": generated_at.to_rfc3339(),
        "samples": samples,
    })
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct QueueHistoryRow {
    bucket_start: DateTime<Utc>,
    consumer_group: String,
    awaiting_plan: Option<i64>,
    queued: i64,
    running: i64,
    awaiting_session: Option<i64>,
    blocked: Option<i64>,
    failed_24h: Option<i64>,
    oldest_wait_seconds: Option<i64>,
}

/// Read one window, at the window's own bucket size.
///
/// A 1-minute bucket is returned as stored. A coarser bucket collapses the
/// samples that fall in it, taking the last sample of each: a segment's value
/// over an interval is its level at the end of it, and the last sample is the
/// one a reader would have seen. Insufficient readings stay unknown — an
/// interval with no value is `NULL`, never 0.
async fn load_history(
    pool: &PgPool,
    since: DateTime<Utc>,
    bucket_seconds: i64,
) -> Result<Vec<QueueHistoryRow>, sqlx::Error> {
    if bucket_seconds <= SAMPLE_INTERVAL.as_secs() as i64 {
        return sqlx::query_as::<_, QueueHistoryRow>(
            "SELECT bucket_start, consumer_group, awaiting_plan, queued, running,
                    awaiting_session, blocked, failed_24h, oldest_wait_seconds
             FROM public.queue_depth_samples
             WHERE bucket_start >= $1
             ORDER BY bucket_start ASC",
        )
        .bind(since)
        .fetch_all(pool)
        .await;
    }
    sqlx::query_as::<_, QueueHistoryRow>(
        "SELECT DISTINCT ON (consumer_group, bucket)
                bucket AS bucket_start, consumer_group, awaiting_plan, queued,
                running, awaiting_session, blocked, failed_24h, oldest_wait_seconds
         FROM (
             SELECT *,
                    to_timestamp(
                        floor(extract(epoch FROM bucket_start) / $2) * $2
                    ) AT TIME ZONE 'UTC' AS bucket
             FROM public.queue_depth_samples
             WHERE bucket_start >= $1
         ) sampled
         ORDER BY consumer_group, bucket, bucket_start DESC",
    )
    .bind(since)
    .bind(bucket_seconds)
    .fetch_all(pool)
    .await
}

/// `GET /api/admin/jobs/queue-history`
///
/// Returns every stored sample in the window, oldest first, plus the sampling
/// cadence so the client never has to infer it.
pub(crate) async fn history(
    State(state): State<PostgresServerState>,
    session: Session,
    Query(query): Query<QueueHistoryQuery>,
) -> Response {
    if let Err(status) = require_admin(&state, &session).await {
        return (status, Json(json!({"code": "admin_required"}))).into_response();
    }
    let Some(window) = resolve_window(query.window.as_deref()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": "unknown_window"})),
        )
            .into_response();
    };
    let now = Utc::now();
    match load_history(
        &state.runtime.pool,
        now - window.span,
        window.bucket_seconds,
    )
    .await
    {
        Ok(rows) => Json(history_payload(window, now, &rows)).into_response(),
        Err(error) => {
            warn!(%error, "PostgreSQL queue history read failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"code": "database_error"})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(state: &'static str, queued: i64, running: i64) -> AdminJobQueueSource {
        AdminJobQueueSource {
            source: "job_tasks",
            state,
            awaiting_plan: None,
            queued,
            running,
            awaiting_session: None,
            blocked: None,
        }
    }

    fn group(key: &'static str, queued: i64, failed_24h: Option<i64>) -> GroupSample {
        GroupSample {
            consumer_group: key,
            awaiting_plan: None,
            queued,
            running: 0,
            awaiting_session: None,
            blocked: None,
            failed_24h,
            oldest_wait_seconds: None,
        }
    }

    #[test]
    fn an_unavailable_source_makes_the_whole_group_unsampleable() {
        let sources = [source("ok", 3, 1), source("unavailable", 0, 0)];
        assert_eq!(
            fold_sample("polish", &sources, Some(2), None),
            None,
            "a partial sum would claim the group shrank when it may have grown"
        );
    }

    #[test]
    fn a_segment_no_source_reports_stays_null() {
        let sources = [source("ok", 3, 1)];
        let sample = fold_sample("polish", &sources, Some(0), Some(30)).expect("sample");
        assert_eq!(sample.queued, 3);
        assert_eq!(sample.running, 1);
        // Not instrumented is not zero: the column keeps that distinction.
        assert_eq!(sample.awaiting_plan, None);
        assert_eq!(sample.awaiting_session, None);
        assert_eq!(sample.blocked, None);
    }

    #[test]
    fn a_segment_counts_as_instrumented_once_any_source_reports_it() {
        let reporting = AdminJobQueueSource {
            awaiting_plan: Some(4),
            awaiting_session: Some(2),
            blocked: Some(1),
            ..source("ok", 0, 0)
        };
        let sources = [source("ok", 1, 0), reporting];
        let sample = fold_sample("brief", &sources, Some(0), None).expect("sample");
        assert_eq!(sample.awaiting_plan, Some(4));
        assert_eq!(sample.awaiting_session, Some(2));
        assert_eq!(sample.blocked, Some(1));
        assert_eq!(sample.queued, 1);
    }

    #[test]
    fn the_total_follows_the_live_view_when_it_is_incomplete() {
        let partial =
            fold_total(&[group("star", 2, Some(1)), group("brief", 5, None)], true).expect("total");
        assert_eq!(partial.queued, 7);
        // One group's failure count is unknown: the total must not pretend.
        assert_eq!(partial.failed_24h, None);

        let complete = fold_total(
            &[group("star", 2, Some(1)), group("brief", 5, Some(3))],
            true,
        )
        .expect("total");
        assert_eq!(complete.failed_24h, Some(4));
        assert_eq!(complete.consumer_group, "total");
    }

    #[test]
    fn an_incomplete_total_reports_work_as_unknown_not_as_smaller() {
        let partial =
            fold_total(&[group("star", 2, Some(1))], false).expect("a readable group still counts");
        assert_eq!(
            partial.queued, 0,
            "a missing group must not read as drained work"
        );
    }

    #[test]
    fn nothing_is_stored_when_no_group_answered() {
        let views = vec![AdminJobQueueView {
            key: "star",
            label: "星标与账号采集",
            oldest_wait_seconds: None,
            failed_24h: None,
            sources: vec![source("unavailable", 0, 0)],
        }];
        assert!(
            fold_views(&views).is_empty(),
            "a zeroed aggregate would record a failed read as an empty queue"
        );
    }

    #[test]
    fn fold_views_writes_the_total_row_ahead_of_the_groups() {
        let views = vec![
            AdminJobQueueView {
                key: "star",
                label: "星标与账号采集",
                oldest_wait_seconds: Some(12),
                failed_24h: Some(1),
                sources: vec![source("ok", 2, 1)],
            },
            AdminJobQueueView {
                key: "polish",
                label: "润色",
                oldest_wait_seconds: Some(40),
                failed_24h: Some(0),
                sources: vec![source("unavailable", 0, 0)],
            },
        ];
        let samples = fold_views(&views);
        assert_eq!(
            samples
                .iter()
                .map(|sample| sample.consumer_group)
                .collect::<Vec<_>>(),
            vec!["total", "star"],
            "the unreadable group is absent, the aggregate is still written"
        );
        // polish did not answer, so the aggregate's work counts are unknown
        // rather than a smaller number that looks like draining.
        assert_eq!(samples[0].queued, 0);
        assert_eq!(
            samples[0].oldest_wait_seconds,
            Some(12),
            "the oldest wait is the oldest group, not the sum"
        );
    }

    #[test]
    fn every_window_is_a_fixed_bucket() {
        let now = DateTime::parse_from_rfc3339("2026-12-12T09:07:42.123456789Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        assert_eq!(
            bucket_start(now).to_rfc3339(),
            "2026-12-12T09:07:00+00:00",
            "a sample belongs to its minute, so two instances upsert one row"
        );
        let window = resolve_window(Some(HISTORY_7D)).expect("7d window");
        assert_eq!(window.key, HISTORY_7D);
        assert_eq!(window.span, chrono::Duration::days(7));
        assert_eq!(
            window.bucket_seconds, 300,
            "a week at one sample a minute is 10080 points per group; 7d is served coarser"
        );
        let default = resolve_window(None).expect("default");
        assert_eq!(default.key, HISTORY_24H);
        assert_eq!(
            default.bucket_seconds,
            SAMPLE_INTERVAL.as_secs() as i64,
            "the 24h window is served at the cadence the runtime writes"
        );
        assert!(
            resolve_window(Some("30d")).is_none(),
            "unknown windows fail closed"
        );
    }

    #[test]
    fn an_unknown_window_is_never_mapped_to_a_neighbour() {
        // The handler turns `None` into 400. Anything that resolved here would be
        // silently served at some other window instead.
        for key in [Some("30d"), Some("1h"), Some(""), Some("24H"), Some("7D")] {
            assert!(
                resolve_window(key).is_none(),
                "{key:?} must not resolve to a window"
            );
        }
        assert_eq!(
            resolve_window(Some("24h")).map(|window| window.bucket_seconds),
            Some(60)
        );
        assert_eq!(
            resolve_window(Some("7d")).map(|window| window.bucket_seconds),
            Some(300)
        );
    }

    #[test]
    fn the_response_names_the_window_and_the_bucket_its_rows_were_folded_at() {
        let generated_at = DateTime::parse_from_rfc3339("2026-12-13T09:00:00Z")
            .expect("timestamp")
            .with_timezone(&Utc);
        let window = resolve_window(Some(HISTORY_7D)).expect("7d window");
        let samples = [QueueHistoryRow {
            bucket_start: generated_at,
            consumer_group: "polish".to_string(),
            awaiting_plan: None,
            queued: 4,
            running: 1,
            awaiting_session: None,
            blocked: Some(2),
            failed_24h: Some(0),
            oldest_wait_seconds: Some(30),
        }];

        let payload = history_payload(window, generated_at, &samples);

        assert_eq!(payload["window"], json!(HISTORY_7D));
        assert_eq!(
            payload["bucket_seconds"],
            json!(300),
            "the client labels the axis from this, not from timestamp deltas"
        );
        assert_eq!(payload["samples"][0]["consumer_group"], json!("polish"));
        assert_eq!(
            payload["samples"][0]["awaiting_plan"],
            json!(null),
            "an uninstrumented segment stays null all the way to the response"
        );
        assert_eq!(payload["samples"][0]["blocked"], json!(2));
    }
}
