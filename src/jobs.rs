use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    convert::Infallible,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    str::FromStr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use async_stream::stream;
use axum::response::{
    IntoResponse, Response,
    sse::{Event, KeepAlive, Sse},
};
use base64::Engine;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::{Sqlite, Transaction};
use tokio::io::AsyncWriteExt;

use crate::{
    admin_runtime, ai, api, briefs, content_processing, local_id, runtime,
    sqlite_write::{
        SqliteWritePriority, SqliteWriteTransaction, is_sqlite_background_admission_error,
        is_sqlite_write_deadline_error,
    },
    state::AppState,
    sync, translations, webhook_push,
    worker_backoff::{ClaimAdmission, ClaimAdmissionResult, WorkerBackoff},
};

pub const STATUS_QUEUED: &str = "queued";
pub const STATUS_RUNNING: &str = "running";
/// Parked because no model session could be granted. The task holds no
/// execution slot while it waits; `available_at` carries the backoff.
pub const STATUS_AWAITING_SESSION: &str = "awaiting_session";
pub const STATUS_SUCCEEDED: &str = "succeeded";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELED: &str = "canceled";

pub const TASK_SYNC_STARRED_DELTA: &str = "sync.starred.delta";
pub const TASK_SYNC_STARRED_RECONCILE: &str = "sync.starred.reconcile";
pub const TASK_SYNC_ALL: &str = "sync.all";
pub const TASK_SYNC_ACCESS_REFRESH: &str = "sync.access_refresh";
pub const TASK_BRIEF_GENERATE: &str = "brief.generate";
pub const TASK_BRIEF_DAILY_SLOT: &str = "brief.daily_slot";
pub const TASK_BRIEF_HISTORY_RECOMPUTE: &str = "brief.history_recompute";
pub const TASK_BRIEF_REFRESH_CONTENT: &str = "brief.refresh_content";
pub const TASK_RELEASE_READING_BACKFILL: &str = "release.reading_backfill";
pub const TASK_RELEASE_EVIDENCE: &str = "release.evidence";
pub const TASK_RETRY_RECENT_FAILURES: &str = "retry.recent_failures";
pub const TASK_TRANSLATE_RELEASE: &str = "translate.release";
pub const TASK_TRANSLATE_RELEASE_BATCH: &str = "translate.release.batch";
pub const TASK_SUMMARIZE_RELEASE_SMART_BATCH: &str = "summarize.release.smart.batch";
pub const TASK_TRANSLATE_RELEASE_DETAIL: &str = "translate.release_detail";
pub const TASK_TRANSLATE_NOTIFICATION: &str = "translate.notification";
pub const TASK_WEBHOOK_PUSH_MANAGE: &str = "webhook.push.manage";
pub const TASK_WEBHOOK_PUSH_AUDIT: &str = "webhook.push.audit";

const RELEASE_READING_BACKFILL_BATCH_SIZE: i64 = 100;
const RELEASE_READING_BACKFILL_WINDOW_DAYS: i64 = 30;
const RELEASE_EVIDENCE_LEASE_SECS: i64 = 5 * 60;
const RELEASE_EVIDENCE_LEASE_HEARTBEAT_SECS: u64 = 60;
const RELEASE_EVIDENCE_COLLECTION_TIMEOUT_SECS: u64 = 4 * 60;
const RELEASE_EVIDENCE_MAX_ATTEMPTS: i64 = 5;
const RELEASE_EVIDENCE_MAX_FILES: usize = 8;
const RELEASE_EVIDENCE_MAX_COMMITS: usize = 32;
const RELEASE_EVIDENCE_MAX_BLOB_BYTES: usize = 32 * 1024;
// compare + commit + two trees + up to two blobs per changed file. This is a
// batch-wide cap, including retries across multiple authorized connections.
const RELEASE_EVIDENCE_MAX_REQUESTS: usize = 4 + RELEASE_EVIDENCE_MAX_FILES * 2;
const RELEASE_EVIDENCE_RETRY_DELAYS_SECS: [i64; 5] = [30, 120, 600, 1_800, 7_200];

fn is_webhook_push_task_type(task_type: &str) -> bool {
    matches!(
        task_type,
        TASK_WEBHOOK_PUSH_MANAGE | TASK_WEBHOOK_PUSH_AUDIT
    )
}

pub const SCHEDULED_TASK_TYPES: &[&str] = &[
    TASK_BRIEF_DAILY_SLOT,
    crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
    TASK_SYNC_STARRED_DELTA,
    TASK_SYNC_STARRED_RECONCILE,
    TASK_RETRY_RECENT_FAILURES,
    TASK_WEBHOOK_PUSH_AUDIT,
];

#[derive(Debug, Clone)]
pub struct NewTask {
    pub task_type: String,
    pub payload: Value,
    pub source: String,
    pub requested_by: Option<String>,
    pub parent_task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnqueuedTask {
    pub task_id: String,
    pub task_type: String,
    pub status: String,
    #[serde(skip_serializing)]
    pub reused: bool,
}

/// The immutable input used to identify one evidence snapshot.  `None` is
/// deliberately the only public audience value; authorized snapshots are
/// always tied to the requesting user and are never eligible for public reuse.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseEvidenceRequest {
    pub release_id: i64,
    pub repo_id: i64,
    pub repo_full_name: String,
    pub base_tag: String,
    pub head_tag: String,
    #[serde(default)]
    pub audience_user_id: Option<String>,
    #[serde(default)]
    pub source_revision: String,
}

impl ReleaseEvidenceRequest {
    fn validate(&self) -> Result<()> {
        if self.release_id <= 0 || self.repo_id <= 0 {
            return Err(anyhow!("release evidence identifiers must be positive"));
        }
        for (name, value) in [
            ("repo_full_name", self.repo_full_name.as_str()),
            ("base_tag", self.base_tag.as_str()),
            ("head_tag", self.head_tag.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(anyhow!("release evidence {name} is required"));
            }
        }
        if self
            .audience_user_id
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(anyhow!("release evidence audience user is empty"));
        }
        Ok(())
    }

    fn audience(&self) -> &'static str {
        if self.audience_user_id.is_some() {
            "authorized"
        } else {
            "public"
        }
    }

    pub(crate) fn request_key(&self) -> String {
        crate::content_source_identity::sha256_hex(&format!(
            "release-evidence.v1\nrepo_id={}\nrepo={}\naudience={}\naudience_user_id={}\nrelease_id={}\nbase={}\nhead={}\nrevision={}",
            self.repo_id,
            self.repo_full_name,
            self.audience(),
            self.audience_user_id.as_deref().unwrap_or(""),
            self.release_id,
            self.base_tag,
            self.head_tag,
            self.source_revision,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseEvidenceSnapshotRef {
    pub snapshot_id: String,
    pub request_key: String,
    pub status: String,
    pub audience: String,
    pub audience_user_id: Option<String>,
    pub task_id: Option<String>,
    pub attempt_count: i64,
    pub next_retry_at: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseEvidenceSnapshot {
    #[serde(flatten)]
    pub reference: ReleaseEvidenceSnapshotRef,
    pub snapshot: Option<Value>,
}

#[derive(Debug, sqlx::FromRow)]
struct TaskRow {
    id: String,
    task_type: String,
    source: String,
    requested_by: Option<String>,
    payload_json: String,
    cancel_requested: i64,
}

#[derive(Debug, sqlx::FromRow)]
struct SlotRow {
    enabled: i64,
    last_dispatch_at: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct DispatchStateRow {
    last_dispatch_key: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ReleaseEvidenceSnapshotRow {
    id: String,
    request_key: String,
    release_id: i64,
    repo_id: i64,
    repo_full_name: String,
    audience: String,
    audience_user_id: Option<String>,
    source_revision: String,
    base_tag: String,
    head_tag: String,
    status: String,
    snapshot_json: Option<String>,
    attempt_count: i64,
    next_retry_at: Option<String>,
    retry_expires_at: Option<String>,
    task_id: Option<String>,
    lease_expires_at: Option<String>,
    last_error_code: Option<String>,
}

#[derive(Debug, Clone)]
struct ReleaseEvidenceResource {
    kind: &'static str,
    key: String,
    side: &'static str,
    payload: Value,
}

#[derive(Debug, Clone)]
struct ReleaseEvidenceCollection {
    snapshot: Value,
    resources: Vec<ReleaseEvidenceResource>,
    content_hash: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceCompareResponse {
    status: Option<String>,
    ahead_by: Option<i64>,
    behind_by: Option<i64>,
    total_commits: Option<i64>,
    base_commit: Option<GitHubEvidenceCommitRef>,
    merge_base_commit: Option<GitHubEvidenceCommitRef>,
    head_commit: Option<GitHubEvidenceCommitRef>,
    #[serde(default)]
    commits: Vec<GitHubEvidenceCommit>,
    #[serde(default)]
    files: Vec<GitHubEvidenceFile>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceCommitRef {
    sha: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceCommit {
    sha: String,
    commit: GitHubEvidenceCommitDetail,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceCommitDetail {
    message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceFile {
    filename: String,
    status: Option<String>,
    additions: Option<i64>,
    deletions: Option<i64>,
    changes: Option<i64>,
    patch: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceTreeResponse {
    #[serde(default)]
    tree: Vec<GitHubEvidenceTreeEntry>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    sha: Option<String>,
    mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct GitHubEvidenceCommitResponse {
    sha: String,
    #[serde(default)]
    commit: Option<GitHubEvidenceCommitDetail>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubEvidenceBlobResponse {
    encoding: String,
    content: String,
}

#[derive(Debug)]
struct ReleaseEvidenceFailure {
    code: String,
    message: String,
    retryable: bool,
}

impl std::fmt::Display for ReleaseEvidenceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ReleaseEvidenceFailure {}

#[derive(Debug, Clone, sqlx::FromRow)]
struct StarSyncConnectionRow {
    user_id: String,
    github_connection_id: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct DailySlotUserRow {
    id: String,
    daily_brief_time_zone: Option<String>,
    last_active_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailySlotUserSnapshot {
    user_id: String,
    last_active_at: Option<String>,
    key_date: String,
    local_boundary: String,
    #[serde(default)]
    scheduled_local_time: Option<String>,
    #[serde(default)]
    effective_local_boundary: Option<String>,
    time_zone: String,
    window_start_utc: String,
    window_end_utc: String,
}

#[derive(Debug)]
struct DueDailySlotUser {
    user_id: String,
    last_active_at: Option<String>,
    preferences: briefs::DailyBriefPreferences,
    window: briefs::DailyWindow,
}

const SUBSCRIPTION_SCHEDULE_NAME: &str = "sync.subscriptions";
const STAR_SYNC_DELTA_SCHEDULE_NAME_PREFIX: &str = "sync.starred.delta";
const STAR_SYNC_RECONCILE_SCHEDULE_NAME_PREFIX: &str = "sync.starred.reconcile";
const RETRY_RECENT_FAILURES_SCHEDULE_NAME: &str = "retry.recent_failures";
const ACCOUNT_PAUSE_SCHEDULE_NAME: &str = "account.pause_inactive";
const ACCOUNT_PAUSE_LOCAL_TIME: NaiveTime =
    NaiveTime::from_hms_opt(3, 15, 0).expect("valid fixed local time");
const ACCOUNT_PAUSE_INACTIVITY_DAYS: i64 = 30;
const ADMIN_DASHBOARD_ROLLUP_SCHEDULER_INTERVAL: Duration = Duration::from_secs(15 * 60);
const SCHEDULER_DISPATCH_LANE: &str = "scheduler_dispatch";
const SCHEDULER_DISPATCH_TRANSACTION_BUDGET: Duration = Duration::from_millis(750);
const RETRY_RECENT_FAILURES_MAX_ITEMS_PER_KIND: i64 = 100;
const RETRY_RECENT_FAILURES_KIND_BUDGET: Duration = Duration::from_secs(10 * 60);
static TASK_CLAIM_ADMISSION: ClaimAdmission = ClaimAdmission::new();
#[cfg(test)]
static TASK_CLAIM_TEST_SERIALIZER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static TASK_SINGLETON_ENQUEUE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

enum ScheduledDispatchPolicy {
    SkipActiveSubscription,
    SkipActiveRecentFailures { interval_minutes: i64 },
    CoalesceActiveStarConnection(String),
}

pub fn is_scheduled_task_type(task_type: &str) -> bool {
    SCHEDULED_TASK_TYPES.contains(&task_type)
}

fn task_singleton_enqueue_lock() -> &'static tokio::sync::Mutex<()> {
    TASK_SINGLETON_ENQUEUE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub fn spawn_task_workers(state: Arc<AppState>, count: usize) {
    for _ in 0..count.max(1) {
        spawn_task_worker(state.clone());
    }
}

pub fn spawn_task_recovery_worker(state: Arc<AppState>) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        loop {
            if let Err(err) = recover_runtime_state(state.as_ref()).await {
                tracing::warn!(?err, "task worker: recover stale runtime tasks failed");
            }
            tokio::time::sleep(runtime::RUNTIME_LEASE_HEARTBEAT_INTERVAL).await;
        }
    })
    .abort_handle()
}

pub async fn recover_runtime_state_on_startup(state: &AppState) -> Result<()> {
    recover_runtime_state_with_mode(state, runtime::RuntimeRecoveryMode::Startup).await
}

pub fn spawn_task_worker(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut claim_backoff = WorkerBackoff::default();
        loop {
            match claim_next_queued_task(state.as_ref()).await {
                Ok(Some(task)) => {
                    claim_backoff.reset();
                    if let Err(err) = crate::metrics::observe_worker(
                        "jobs",
                        "logical",
                        process_task(Arc::clone(&state), task),
                    )
                    .await
                    {
                        tracing::warn!(?err, "task worker: process task failed");
                    }
                }
                Ok(None) => {
                    claim_backoff.reset();
                    TASK_CLAIM_ADMISSION.wait(Duration::from_millis(450)).await;
                }
                Err(err) => {
                    let retry_after = claim_backoff.next_delay();
                    let error_kind = if is_sqlite_write_deadline_error(err.as_ref()) {
                        "writer_deadline"
                    } else if is_sqlite_background_admission_error(err.as_ref()) {
                        "background_admission_denied"
                    } else {
                        "database_attempt"
                    };
                    tracing::warn!(
                        lane = "job_task_claim",
                        event = error_kind,
                        error_kind,
                        failure_count = claim_backoff.failure_count(),
                        ?err,
                        retry_after_ms = retry_after.as_millis(),
                        "task worker: claim task failed; backing off"
                    );
                    tokio::time::sleep(retry_after).await;
                }
            }
        }
    });
}

fn scheduler_error_kind(error: &anyhow::Error) -> &'static str {
    if is_sqlite_write_deadline_error(error.as_ref()) {
        "writer_deadline"
    } else if is_sqlite_background_admission_error(error.as_ref()) {
        "background_admission_denied"
    } else {
        "dispatch_failed"
    }
}

fn log_scheduler_dispatch_error(lane: &'static str, error: &anyhow::Error) {
    tracing::warn!(
        event = "scheduler.dispatch_failed",
        lane,
        error_kind = scheduler_error_kind(error),
        ?error,
        "scheduler dispatch failed"
    );
}

pub fn spawn_hourly_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let now = Utc::now();
            if let Err(err) = enqueue_hour_slot_if_due(state.as_ref(), now).await {
                log_scheduler_dispatch_error("daily_brief", &err);
            }
            tokio::time::sleep(Duration::from_secs(45)).await;
        }
    });
}

pub fn spawn_subscription_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let now = Utc::now();
            if let Err(err) = enqueue_subscription_run_if_due(state.as_ref(), now).await {
                log_scheduler_dispatch_error("subscriptions", &err);
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    });
}

pub fn spawn_star_sync_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if let Err(err) = enqueue_star_sync_runs_if_due(state.as_ref(), Utc::now()).await {
                log_scheduler_dispatch_error("star_sync", &err);
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    });
}

pub fn spawn_recent_failures_retry_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let now = Utc::now();
            if let Err(err) = enqueue_recent_failures_retry_if_due(state.as_ref(), now).await {
                log_scheduler_dispatch_error("recent_failures", &err);
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    });
}

pub fn spawn_webhook_push_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if let Err(err) =
                webhook_push::dispatch_all_pending_reconcile_demands(state.as_ref()).await
            {
                tracing::warn!(
                    ?err,
                    "webhook push scheduler: dispatch pending demand failed"
                );
            }
            if let Err(err) = webhook_push::enqueue_audit_if_due(state.as_ref(), Utc::now()).await {
                tracing::warn!(?err, "webhook push scheduler: enqueue due audit failed");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

pub fn spawn_account_pause_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if let Err(err) = run_account_pause_maintenance_if_due(state.as_ref(), Utc::now()).await
            {
                tracing::warn!(?err, "account pause scheduler: maintenance failed");
            }
            tokio::time::sleep(Duration::from_secs(45)).await;
        }
    });
}

pub async fn run_account_pause_maintenance_if_due(
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<Option<i64>> {
    let time_zone: Tz = state
        .config
        .app_default_time_zone
        .parse()
        .with_context(|| {
            format!(
                "invalid app default time zone {}",
                state.config.app_default_time_zone
            )
        })?;
    let local_now = now.with_timezone(&time_zone);
    if local_now.time() < ACCOUNT_PAUSE_LOCAL_TIME {
        return Ok(None);
    }
    let schedule_key = local_now.date_naive().format("%Y-%m-%d").to_string();
    let pause_before = now - chrono::Duration::days(ACCOUNT_PAUSE_INACTIVITY_DAYS);
    let paused_at = now.to_rfc3339();
    let schedule_updated_at = paused_at.clone();

    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "account_pause_maintenance")
        .await
        .context("begin account pause maintenance")?;
    let previous_key = sqlx::query_scalar::<_, Option<String>>(
        "SELECT last_dispatch_key FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
    )
    .bind(ACCOUNT_PAUSE_SCHEDULE_NAME)
    .fetch_optional(&mut *tx)
    .await
    .context("load account pause dispatch state")?
    .flatten();
    if previous_key.as_deref() == Some(schedule_key.as_str()) {
        tx.commit()
            .await
            .context("commit unchanged account pause maintenance")?;
        return Ok(None);
    }

    let result = sqlx::query(
        r#"
        UPDATE users
        SET paused_at = ?, updated_at = ?
        WHERE is_disabled = 0
          AND paused_at IS NULL
          AND COALESCE(last_active_at, created_at) <= ?
        "#,
    )
    .bind(paused_at.as_str())
    .bind(paused_at.as_str())
    .bind(pause_before.to_rfc3339())
    .execute(&mut *tx)
    .await
    .context("pause inactive accounts")?;
    sqlx::query(
        r#"
        INSERT INTO scheduled_task_dispatch_state (
          schedule_name, last_dispatch_key, last_task_id, updated_at
        ) VALUES (?, ?, NULL, ?)
        ON CONFLICT(schedule_name) DO UPDATE SET
          last_dispatch_key = excluded.last_dispatch_key,
          last_task_id = NULL,
          updated_at = excluded.updated_at
        "#,
    )
    .bind(ACCOUNT_PAUSE_SCHEDULE_NAME)
    .bind(schedule_key.as_str())
    .bind(schedule_updated_at.as_str())
    .execute(&mut *tx)
    .await
    .context("record account pause dispatch state")?;
    tx.commit()
        .await
        .context("commit account pause maintenance")?;
    Ok(Some(result.rows_affected() as i64))
}

pub fn spawn_admin_dashboard_rollup_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            if let Err(err) = api::refresh_admin_dashboard_rollups(
                state.as_ref(),
                crate::postgres_admin_dashboard::ADMIN_DASHBOARD_PREAGGREGATE_DAYS,
            )
            .await
            {
                tracing::warn!(?err, "admin dashboard scheduler: refresh rollups failed");
            }
            tokio::time::sleep(ADMIN_DASHBOARD_ROLLUP_SCHEDULER_INTERVAL).await;
        }
    });
}

pub async fn enqueue_hour_slot_if_due(
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let hour_utc = i64::from(now.hour());
    let hour_key = now.format("%Y-%m-%dT%H").to_string();
    let slot = sqlx::query_as::<_, SlotRow>(
        r#"
        SELECT enabled, last_dispatch_at
        FROM daily_brief_hour_slots
        WHERE hour_utc = ?
        LIMIT 1
        "#,
    )
    .bind(hour_utc)
    .fetch_optional(&state.pool)
    .await
    .context("failed to query daily brief hour slot")?;

    let Some(slot) = slot else {
        return Ok(None);
    };

    if slot.enabled == 0 {
        return Ok(None);
    }

    let already_dispatched = slot
        .last_dispatch_at
        .as_deref()
        .is_some_and(|value| value.starts_with(&hour_key));
    if already_dispatched {
        return Ok(None);
    }

    let due_users = collect_due_daily_slot_user_snapshots(state, now, &hour_key).await?;

    let dispatch_at = now.to_rfc3339();
    dispatch_daily_brief_slot_atomic(
        state,
        hour_utc,
        hour_key.as_str(),
        due_users,
        dispatch_at.as_str(),
    )
    .await
}

pub async fn enqueue_subscription_run_if_due(
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let interval_minutes =
        admin_runtime::load_sync_auto_fetch_interval_minutes(&state.pool).await?;
    if let Some(effective_at) =
        admin_runtime::load_sync_auto_fetch_effective_at(&state.pool).await?
        && DateTime::parse_from_rfc3339(effective_at.as_str())
            .map(|value| value.with_timezone(&Utc) > now)
            .unwrap_or(false)
    {
        return Ok(None);
    }
    let schedule_key = current_subscription_schedule_key(now, interval_minutes);
    let row = sqlx::query_as::<_, DispatchStateRow>(
        r#"
        SELECT last_dispatch_key
        FROM scheduled_task_dispatch_state
        WHERE schedule_name = ?
        LIMIT 1
        "#,
    )
    .bind(SUBSCRIPTION_SCHEDULE_NAME)
    .fetch_optional(&state.pool)
    .await
    .context("failed to query subscription dispatch state")?;

    if row
        .as_ref()
        .and_then(|current| current.last_dispatch_key.as_deref())
        == Some(schedule_key.as_str())
    {
        return Ok(None);
    }

    let payload = json!({
        "trigger": "schedule",
        "schedule_key": schedule_key,
        "interval_minutes": interval_minutes,
    });

    dispatch_scheduled_task_atomic(
        state,
        SUBSCRIPTION_SCHEDULE_NAME,
        &schedule_key,
        NewTask {
            task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS.to_owned(),
            payload,
            source: "scheduler".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
        ScheduledDispatchPolicy::SkipActiveSubscription,
        true,
        Some(now),
    )
    .await
}

pub async fn enqueue_star_sync_runs_if_due(
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let delta_interval_minutes =
        admin_runtime::load_star_sync_delta_interval_minutes(&state.pool).await?;
    let full_sweep_interval_minutes =
        admin_runtime::load_star_sync_full_sweep_interval_minutes(&state.pool).await?;
    let connections = sqlx::query_as::<_, StarSyncConnectionRow>(
        r#"
        SELECT gc.user_id, gc.id AS github_connection_id
        FROM github_connections gc
        JOIN users u ON u.id = gc.user_id
        WHERE u.is_disabled = 0
          AND u.paused_at IS NULL
        ORDER BY gc.user_id ASC, gc.linked_at ASC, gc.id ASC
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .context("load eligible github connections for star scheduler")?;
    let mut task_ids = Vec::new();
    let mut first_dispatch_error = None;

    for connection in connections {
        let delta_schedule_name = format!(
            "{STAR_SYNC_DELTA_SCHEDULE_NAME_PREFIX}:{}",
            connection.github_connection_id
        );
        let delta_schedule_key = current_star_sync_delta_schedule_key(now, delta_interval_minutes);
        let last_delta_key = match sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT last_dispatch_key
            FROM scheduled_task_dispatch_state
            WHERE schedule_name = ?
            LIMIT 1
            "#,
        )
        .bind(delta_schedule_name.as_str())
        .fetch_optional(&state.pool)
        .await
        {
            Ok(value) => value.flatten(),
            Err(error) => {
                if first_dispatch_error.is_none() {
                    first_dispatch_error = Some(anyhow!(error).context(format!(
                        "load star delta dispatch state for github connection {}",
                        connection.github_connection_id
                    )));
                }
                continue;
            }
        };
        if last_delta_key.as_deref() != Some(delta_schedule_key.as_str()) {
            match dispatch_scheduled_task_atomic(
                state,
                delta_schedule_name.as_str(),
                delta_schedule_key.as_str(),
                NewTask {
                    task_type: TASK_SYNC_STARRED_DELTA.to_owned(),
                    payload: json!({
                        "user_id": connection.user_id,
                        "github_connection_id": connection.github_connection_id,
                        "trigger": "schedule",
                        "schedule_key": delta_schedule_key,
                    }),
                    source: "scheduler".to_owned(),
                    requested_by: None,
                    parent_task_id: None,
                },
                ScheduledDispatchPolicy::CoalesceActiveStarConnection(
                    connection.github_connection_id.clone(),
                ),
                false,
                None,
            )
            .await
            {
                Ok(Some(task_id)) => task_ids.push(task_id),
                Ok(None) => {}
                Err(error) => {
                    if first_dispatch_error.is_none() {
                        first_dispatch_error = Some(error.context(format!(
                            "dispatch star delta for github connection {}",
                            connection.github_connection_id
                        )));
                    }
                }
            }
            continue;
        }

        let reconciliation_due = match star_reconciliation_due_in_read_pool(
            state,
            connection.github_connection_id.as_str(),
            full_sweep_interval_minutes,
            now,
        )
        .await
        {
            Ok(due) => due,
            Err(error) => {
                if first_dispatch_error.is_none() {
                    first_dispatch_error = Some(anyhow!(error).context(format!(
                        "load star reconciliation cadence for github connection {}",
                        connection.github_connection_id
                    )));
                }
                continue;
            }
        };
        if !reconciliation_due {
            continue;
        }
        match dispatch_star_reconciliation_atomic(
            state,
            connection.user_id.as_str(),
            connection.github_connection_id.as_str(),
            full_sweep_interval_minutes,
            now,
        )
        .await
        {
            Ok(Some(task_id)) => task_ids.push(task_id),
            Ok(None) => {}
            Err(error) => {
                if first_dispatch_error.is_none() {
                    first_dispatch_error = Some(error.context(format!(
                        "dispatch star reconciliation for github connection {}",
                        connection.github_connection_id
                    )));
                }
            }
        }
    }

    if let Some(error) = first_dispatch_error {
        return Err(error);
    }
    Ok(task_ids)
}

async fn star_reconciliation_due_in_read_pool(
    state: &AppState,
    github_connection_id: &str,
    full_sweep_interval_minutes: i64,
    now: DateTime<Utc>,
) -> Result<bool> {
    let active = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT next_slice_not_before, lease_expires_at
         FROM star_sync_epochs
         WHERE github_connection_id = ?
           AND status IN ('queued', 'running')
         ORDER BY created_at ASC, id ASC
         LIMIT 1",
    )
    .bind(github_connection_id)
    .fetch_optional(&state.pool)
    .await
    .context("load active star reconciliation cadence")?;
    if let Some((next_slice_not_before, lease_expires_at)) = active {
        return Ok(
            star_scheduler_timestamp_due(next_slice_not_before.as_deref(), now)
                && star_scheduler_timestamp_due(lease_expires_at.as_deref(), now),
        );
    }
    let last_completed_at = sqlx::query_scalar::<_, Option<String>>(
        "SELECT completed_at
         FROM star_sync_epochs
         WHERE github_connection_id = ? AND status = 'succeeded'
         ORDER BY completed_at DESC, id DESC
         LIMIT 1",
    )
    .bind(github_connection_id)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let interval =
        admin_runtime::normalize_star_sync_full_sweep_interval_minutes(full_sweep_interval_minutes);
    let due_after = now - chrono::Duration::minutes(interval);
    Ok(last_completed_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .is_none_or(|value| value.with_timezone(&Utc) <= due_after))
}

fn star_scheduler_timestamp_due(value: Option<&str>, now: DateTime<Utc>) -> bool {
    value
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .is_none_or(|value| value.with_timezone(&Utc) <= now)
}

pub async fn enqueue_recent_failures_retry_if_due(
    state: &AppState,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let interval_minutes =
        admin_runtime::load_retry_recent_failures_interval_minutes(&state.pool).await?;
    let schedule_key = current_recent_failures_retry_schedule_key(now, interval_minutes);
    let row = sqlx::query_as::<_, DispatchStateRow>(
        r#"
        SELECT last_dispatch_key
        FROM scheduled_task_dispatch_state
        WHERE schedule_name = ?
        LIMIT 1
        "#,
    )
    .bind(RETRY_RECENT_FAILURES_SCHEDULE_NAME)
    .fetch_optional(&state.pool)
    .await
    .context("failed to query recent failures retry dispatch state")?;

    if row
        .as_ref()
        .and_then(|current| current.last_dispatch_key.as_deref())
        == Some(schedule_key.as_str())
    {
        return Ok(None);
    }

    let payload = json!({
        "trigger": "schedule",
        "schedule_key": schedule_key,
        "interval_minutes": interval_minutes,
        "lookback_hours": 24,
        "max_items_per_kind": RETRY_RECENT_FAILURES_MAX_ITEMS_PER_KIND,
        "kind_timeout_seconds": RETRY_RECENT_FAILURES_KIND_BUDGET.as_secs(),
        "order": "updated_at DESC, created_at DESC, id DESC",
    });

    dispatch_scheduled_task_atomic(
        state,
        RETRY_RECENT_FAILURES_SCHEDULE_NAME,
        &schedule_key,
        NewTask {
            task_type: TASK_RETRY_RECENT_FAILURES.to_owned(),
            payload,
            source: "scheduler".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
        ScheduledDispatchPolicy::SkipActiveRecentFailures { interval_minutes },
        false,
        None,
    )
    .await
}

pub async fn enqueue_brief_history_recompute_if_needed(state: &AppState) -> Result<Option<String>> {
    if ai::brief_history_recompute_candidate_count(state).await? == 0 {
        return Ok(None);
    }

    if let Some(existing) = find_inflight_task_by_type(state, TASK_BRIEF_HISTORY_RECOMPUTE).await? {
        return Ok(Some(existing.task_id));
    }

    let task = enqueue_task(
        state,
        NewTask {
            task_type: TASK_BRIEF_HISTORY_RECOMPUTE.to_owned(),
            payload: json!({}),
            source: "migration.bootstrap".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
    )
    .await?;

    Ok(Some(task.task_id))
}

pub async fn enqueue_brief_refresh_content_if_needed(state: &AppState) -> Result<Option<String>> {
    if ai::brief_content_refresh_candidate_count(state).await? == 0 {
        return Ok(None);
    }

    if let Some(existing) = find_inflight_task_by_type(state, TASK_BRIEF_REFRESH_CONTENT).await? {
        return Ok(Some(existing.task_id));
    }

    let task = enqueue_task(
        state,
        NewTask {
            task_type: TASK_BRIEF_REFRESH_CONTENT.to_owned(),
            payload: json!({}),
            source: "migration.bootstrap".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
    )
    .await?;

    Ok(Some(task.task_id))
}

const RELEASE_EVIDENCE_SNAPSHOT_SELECT: &str = r#"
    SELECT id, request_key, release_id, repo_id, repo_full_name, audience,
           audience_user_id, source_revision, base_tag, head_tag, status,
           snapshot_json, attempt_count, next_retry_at, retry_expires_at,
           task_id, lease_expires_at, last_error_code
    FROM release_evidence_snapshots
"#;

fn release_evidence_snapshot_reference(
    row: &ReleaseEvidenceSnapshotRow,
) -> ReleaseEvidenceSnapshotRef {
    ReleaseEvidenceSnapshotRef {
        snapshot_id: row.id.clone(),
        request_key: row.request_key.clone(),
        status: row.status.clone(),
        audience: row.audience.clone(),
        audience_user_id: row.audience_user_id.clone(),
        task_id: row.task_id.clone(),
        attempt_count: row.attempt_count,
        next_retry_at: row.next_retry_at.clone(),
        error_code: row.last_error_code.clone(),
    }
}

fn release_evidence_snapshot_view(
    row: &ReleaseEvidenceSnapshotRow,
) -> Result<ReleaseEvidenceSnapshot> {
    let snapshot = row
        .snapshot_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .context("invalid persisted release evidence snapshot")?;
    Ok(ReleaseEvidenceSnapshot {
        reference: release_evidence_snapshot_reference(row),
        snapshot,
    })
}

async fn find_release_evidence_snapshot(
    state: &AppState,
    request_key: &str,
) -> Result<Option<ReleaseEvidenceSnapshotRow>> {
    sqlx::query_as::<_, ReleaseEvidenceSnapshotRow>(&format!(
        "{RELEASE_EVIDENCE_SNAPSHOT_SELECT} WHERE request_key = ? LIMIT 1"
    ))
    .bind(request_key)
    .fetch_optional(&state.pool)
    .await
    .context("load release evidence snapshot")
}

async fn find_active_release_evidence_task(
    state: &AppState,
    snapshot_id: &str,
) -> Result<Option<EnqueuedTask>> {
    let row = sqlx::query_as::<_, (String, String, String)>(
        r#"
        SELECT id, task_type, status
        FROM job_tasks
        WHERE task_type = ?
          AND status IN (?, ?)
          AND json_valid(payload_json)
          AND json_extract(payload_json, '$.snapshot_id') = ?
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(TASK_RELEASE_EVIDENCE)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .bind(snapshot_id)
    .fetch_optional(&state.pool)
    .await
    .context("find active release evidence task")?;
    Ok(row.map(|(task_id, task_type, status)| EnqueuedTask {
        task_id,
        task_type,
        status,
        reused: true,
    }))
}

async fn update_release_evidence_snapshot_task(
    state: &AppState,
    snapshot_id: &str,
    task_id: &str,
) -> Result<()> {
    state
        .sqlite_writer
        .write_foreground("release_evidence_task_link", |_| async {
            sqlx::query(
                "UPDATE release_evidence_snapshots SET task_id = ?, updated_at = ? WHERE id = ? AND status IN ('queued', 'failed')",
            )
            .bind(task_id)
            .bind(Utc::now().to_rfc3339())
            .bind(snapshot_id)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("link release evidence task")?;
            Ok::<_, anyhow::Error>(())
        })
        .await
}

async fn enqueue_release_evidence_task(
    state: &AppState,
    request: &ReleaseEvidenceRequest,
    snapshot_id: &str,
) -> Result<EnqueuedTask> {
    let _guard = task_singleton_enqueue_lock().lock().await;
    if let Some(existing) = find_active_release_evidence_task(state, snapshot_id).await? {
        return Ok(existing);
    }
    let mut payload =
        serde_json::to_value(request).context("serialize release evidence request")?;
    payload["snapshot_id"] = Value::String(snapshot_id.to_owned());
    let task = match enqueue_task(
        state,
        NewTask {
            task_type: TASK_RELEASE_EVIDENCE.to_owned(),
            payload,
            source: "release_reading.evidence".to_owned(),
            requested_by: request.audience_user_id.clone(),
            parent_task_id: None,
        },
    )
    .await
    {
        Ok(task) => task,
        Err(error) if is_unique_violation(&error) => {
            find_active_release_evidence_task(state, snapshot_id)
                .await?
                .context("release evidence task disappeared after unique conflict")?
        }
        Err(error) => return Err(error),
    };
    update_release_evidence_snapshot_task(state, snapshot_id, task.task_id.as_str()).await?;
    Ok(task)
}

/// Ensure that a durable evidence snapshot exists and that its collection is
/// represented by at most one queued/running task. This function performs
/// only SQLite work and is safe to call from an HTTP request path.
pub async fn ensure_release_evidence(
    state: &AppState,
    request: ReleaseEvidenceRequest,
) -> Result<ReleaseEvidenceSnapshot> {
    request.validate()?;
    let request_key = request.request_key();
    let now = Utc::now();
    let mut row = find_release_evidence_snapshot(state, request_key.as_str()).await?;
    if row.is_none() {
        let snapshot_id = local_id::generate_local_id().to_string();
        let retry_expires_at = (now + chrono::Duration::hours(24)).to_rfc3339();
        state
            .sqlite_writer
            .write_foreground("release_evidence_snapshot_insert", |_| async {
                sqlx::query(
                    r#"
                    INSERT OR IGNORE INTO release_evidence_snapshots (
                      id, request_key, release_id, repo_id, repo_full_name, audience,
                      audience_user_id, source_revision, base_tag, head_tag, status,
                      retry_expires_at, created_at, updated_at
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?)
                    "#,
                )
                .bind(&snapshot_id)
                .bind(&request_key)
                .bind(request.release_id)
                .bind(request.repo_id)
                .bind(&request.repo_full_name)
                .bind(request.audience())
                .bind(request.audience_user_id.as_deref())
                .bind(&request.source_revision)
                .bind(&request.base_tag)
                .bind(&request.head_tag)
                .bind(&retry_expires_at)
                .bind(now.to_rfc3339())
                .bind(now.to_rfc3339())
                .execute(state.sqlite_writer.write_pool_or(&state.pool))
                .await
                .context("insert release evidence snapshot")
            })
            .await?;
        row = find_release_evidence_snapshot(state, request_key.as_str()).await?;
    }

    let mut row = row.context("release evidence snapshot disappeared after insert")?;
    let retry_due = row.status == "failed"
        && row.attempt_count < RELEASE_EVIDENCE_MAX_ATTEMPTS
        && row
            .retry_expires_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|value| value.with_timezone(&Utc) > now)
        && row
            .next_retry_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|value| value.with_timezone(&Utc) <= now);
    if retry_due {
        state
            .sqlite_writer
            .write_foreground("release_evidence_snapshot_retry", |_| async {
                sqlx::query(
                    "UPDATE release_evidence_snapshots SET status = 'queued', next_retry_at = NULL, last_error_code = NULL, last_error_summary = NULL, task_id = NULL, updated_at = ? WHERE id = ? AND status = 'failed'",
                )
                .bind(now.to_rfc3339())
                .bind(&row.id)
                .execute(state.sqlite_writer.write_pool_or(&state.pool))
                .await
                .context("queue release evidence retry")?;
                Ok::<_, anyhow::Error>(())
            })
            .await?;
        row = find_release_evidence_snapshot(state, request_key.as_str())
            .await?
            .context("reload release evidence retry")?;
    }

    if row.status == "ready" {
        return release_evidence_snapshot_view(&row);
    }
    if row.status == "running"
        && row
            .lease_expires_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|value| value.with_timezone(&Utc) > now)
    {
        return release_evidence_snapshot_view(&row);
    }
    if row.status == "failed" && !retry_due {
        return release_evidence_snapshot_view(&row);
    }
    if row.status == "queued"
        && find_active_release_evidence_task(state, row.id.as_str())
            .await?
            .is_some()
    {
        return release_evidence_snapshot_view(&row);
    }

    let task = enqueue_release_evidence_task(state, &request, row.id.as_str()).await?;
    if row.status != "queued" {
        state
            .sqlite_writer
            .write_foreground("release_evidence_snapshot_requeue", |_| async {
                let now_text = Utc::now().to_rfc3339();
                sqlx::query(
                    "UPDATE release_evidence_snapshots SET status = 'queued', task_id = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status <> 'ready' AND (status <> 'running' OR lease_expires_at IS NULL OR julianday(lease_expires_at) <= julianday(?))",
                )
                .bind(&task.task_id)
                .bind(&now_text)
                .bind(&row.id)
                .bind(&now_text)
                .execute(state.sqlite_writer.write_pool_or(&state.pool))
                .await
                .context("requeue release evidence snapshot")?;
                Ok::<_, anyhow::Error>(())
            })
            .await?;
    }
    row = find_release_evidence_snapshot(state, request_key.as_str())
        .await?
        .context("reload release evidence snapshot after enqueue")?;
    let mut view = release_evidence_snapshot_view(&row)?;
    if view.reference.task_id.is_none() {
        view.reference.task_id = Some(task.task_id);
    }
    Ok(view)
}

/// Read a snapshot only when the requested audience matches its durable scope.
/// A public read cannot observe an authorized snapshot even if it knows the
/// release id or request key.
#[allow(dead_code)]
pub async fn load_release_evidence_snapshot(
    state: &AppState,
    snapshot_id: &str,
    audience_user_id: Option<&str>,
) -> Result<Option<ReleaseEvidenceSnapshot>> {
    let row = sqlx::query_as::<_, ReleaseEvidenceSnapshotRow>(&format!(
        "{RELEASE_EVIDENCE_SNAPSHOT_SELECT} WHERE id = ? AND ((audience = 'public' AND audience_user_id IS NULL AND ? IS NULL) OR (audience = 'authorized' AND audience_user_id = ?)) LIMIT 1"
    ))
    .bind(snapshot_id)
    .bind(audience_user_id)
    .bind(audience_user_id)
    .fetch_optional(&state.pool)
    .await
    .context("load scoped release evidence snapshot")?;
    row.map(|row| release_evidence_snapshot_view(&row))
        .transpose()
}

fn release_evidence_http_failure(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
    audience: &str,
) -> ReleaseEvidenceFailure {
    let (code, retryable) =
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            ("github_unavailable", true)
        } else if status == reqwest::StatusCode::UNAUTHORIZED {
            ("reauth_required", false)
        } else if status == reqwest::StatusCode::FORBIDDEN {
            let remaining = headers
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                .map(str::trim);
            if remaining == Some("0")
                || headers.get(reqwest::header::RETRY_AFTER).is_some()
                || body.to_ascii_lowercase().contains("rate limit")
            {
                ("github_unavailable", true)
            } else {
                (
                    if audience == "authorized" {
                        "github_private_access_denied"
                    } else {
                        "github_public_access_denied"
                    },
                    false,
                )
            }
        } else if status == reqwest::StatusCode::NOT_FOUND {
            ("github_not_found", false)
        } else {
            ("github_evidence_request_failed", false)
        };
    ReleaseEvidenceFailure {
        code: code.to_owned(),
        message: format!("GitHub evidence request returned {status}"),
        retryable,
    }
}

fn release_evidence_transport_failure(error: impl std::fmt::Display) -> ReleaseEvidenceFailure {
    ReleaseEvidenceFailure {
        code: "github_unavailable".to_owned(),
        message: format!("GitHub evidence request failed: {error}"),
        retryable: true,
    }
}

fn release_evidence_budget_failure(
    error: crate::github::CompareGuardError,
) -> ReleaseEvidenceFailure {
    ReleaseEvidenceFailure {
        code: "github_unavailable".to_owned(),
        message: format!("GitHub evidence request budget exhausted: {error}"),
        retryable: true,
    }
}

fn release_evidence_budget() -> crate::github::CompareBudget {
    crate::github::CompareBudget::new(
        Duration::from_secs(RELEASE_EVIDENCE_COLLECTION_TIMEOUT_SECS),
        RELEASE_EVIDENCE_MAX_REQUESTS,
    )
}

async fn fetch_release_evidence_json<T: DeserializeOwned>(
    state: &AppState,
    path: &str,
    token: Option<&str>,
    audience: &str,
    budget: &mut crate::github::CompareBudget,
) -> std::result::Result<(T, bool), ReleaseEvidenceFailure> {
    let url = state
        .github_rest_api_base
        .join(path)
        .map_err(release_evidence_transport_failure)?;
    let mut request = state
        .github_rest_http
        .get(url)
        .header(reqwest::header::USER_AGENT, "OctoRill")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    budget
        .run(async move {
            let response = request
                .send()
                .await
                .map_err(release_evidence_transport_failure)?;
            let status = response.status();
            if !status.is_success() {
                let headers = response.headers().clone();
                let body = response.text().await.unwrap_or_default();
                return Err(release_evidence_http_failure(
                    status, &headers, &body, audience,
                ));
            }
            let pagination_truncated = response
                .headers()
                .get(reqwest::header::LINK)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("rel=\"next\""));
            response
                .json::<T>()
                .await
                .map(|payload| (payload, pagination_truncated))
                .map_err(|error| ReleaseEvidenceFailure {
                    code: "github_evidence_incomplete".to_owned(),
                    message: format!("GitHub evidence response was invalid: {error}"),
                    retryable: true,
                })
        })
        .await
        .map_err(release_evidence_budget_failure)?
}

async fn fetch_release_evidence_blob(
    state: &AppState,
    repo_full_name: &str,
    blob_sha: &str,
    token: Option<&str>,
    audience: &str,
    budget: &mut crate::github::CompareBudget,
) -> std::result::Result<Option<String>, ReleaseEvidenceFailure> {
    let path = format!(
        "repos/{repo_full_name}/git/blobs/{}",
        urlencoding::encode(blob_sha)
    );
    let (payload, _) = fetch_release_evidence_json::<GitHubEvidenceBlobResponse>(
        state, &path, token, audience, budget,
    )
    .await?;
    if payload.encoding != "base64" {
        return Ok(None);
    }
    let encoded = payload.content.replace(['\n', '\r'], "");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: format!("GitHub blob content was invalid: {error}"),
            retryable: true,
        })?;
    if bytes.len() > RELEASE_EVIDENCE_MAX_BLOB_BYTES {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub blob content was not UTF-8".to_owned(),
            retryable: true,
        })
}

fn release_evidence_file_is_noise(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [
        "pnpm-lock.yaml",
        "package-lock.json",
        "yarn.lock",
        "cargo.lock",
        "composer.lock",
        "gemfile.lock",
        "go.sum",
        "poetry.lock",
        "pipfile.lock",
        "bun.lock",
        "bun.lockb",
        "uv.lock",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
        || path.ends_with(".min.js")
        || path.ends_with(".min.css")
        || path.ends_with(".map")
        || path.contains("/dist/")
        || path.contains("/build/")
        || path.contains("/generated/")
        || path.contains(".generated.")
        || [
            ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".pdf", ".zip", ".gz", ".tar",
            ".jar", ".wasm", ".woff", ".woff2", ".ttf", ".otf", ".mp4", ".mov",
        ]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

fn release_evidence_excerpt(content: &str) -> String {
    content.lines().take(24).collect::<Vec<_>>().join("\n")
}

fn release_evidence_tree_files(
    tree: &GitHubEvidenceTreeResponse,
) -> BTreeMap<String, (Option<String>, Option<String>)> {
    tree.tree
        .iter()
        .filter(|entry| entry.entry_type != "tree")
        .map(|entry| (entry.path.clone(), (entry.sha.clone(), entry.mode.clone())))
        .collect()
}

fn release_evidence_file_status(
    base: Option<&(Option<String>, Option<String>)>,
    head: Option<&(Option<String>, Option<String>)>,
) -> &'static str {
    match (base, head) {
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        _ => "modified",
    }
}

async fn collect_release_evidence_with_token(
    state: &AppState,
    request: &ReleaseEvidenceRequest,
    token: Option<&str>,
    budget: &mut crate::github::CompareBudget,
) -> std::result::Result<ReleaseEvidenceCollection, ReleaseEvidenceFailure> {
    let audience = request.audience();
    let compare_path = format!(
        "repos/{}/compare/{}...{}",
        request.repo_full_name,
        urlencoding::encode(&request.base_tag),
        urlencoding::encode(&request.head_tag)
    );
    let (compare, compare_paginated) =
        fetch_release_evidence_json::<GitHubEvidenceCompareResponse>(
            state,
            &compare_path,
            token,
            audience,
            budget,
        )
        .await?;
    let Some(status) = compare.status.as_deref() else {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub compare response has no relationship status".to_owned(),
            retryable: true,
        });
    };
    if !status.eq_ignore_ascii_case("ahead") {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_insufficient".to_owned(),
            message: format!("GitHub compare relationship status was {status}, not ahead"),
            retryable: false,
        });
    }
    if compare.base_commit.is_none()
        || compare.merge_base_commit.is_none()
        || compare.total_commits.is_none()
        || compare.total_commits.is_some_and(|value| value < 0)
    {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub compare response is incomplete".to_owned(),
            retryable: true,
        });
    }
    if compare
        .total_commits
        .is_some_and(|total| total as usize > RELEASE_EVIDENCE_MAX_COMMITS)
        || compare.commits.len() > RELEASE_EVIDENCE_MAX_COMMITS
        || compare_paginated
    {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub compare response is paginated or exceeds the evidence bound"
                .to_owned(),
            retryable: true,
        });
    }

    let base_sha = compare
        .base_commit
        .as_ref()
        .map(|commit| commit.sha.clone())
        .filter(|sha| !sha.trim().is_empty())
        .ok_or_else(|| ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub compare response has no base SHA".to_owned(),
            retryable: true,
        })?;
    let head_commit_path = format!(
        "repos/{}/commits/{}",
        request.repo_full_name,
        urlencoding::encode(&request.head_tag)
    );
    let (head_commit, head_commit_paginated) = fetch_release_evidence_json::<
        GitHubEvidenceCommitResponse,
    >(
        state, &head_commit_path, token, audience, budget
    )
    .await?;
    let head_sha = head_commit.sha.trim().to_owned();
    if head_sha.is_empty() || head_commit_paginated {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub head commit response is incomplete".to_owned(),
            retryable: true,
        });
    }

    let base_tree_path = format!(
        "repos/{}/git/trees/{}?recursive=1",
        request.repo_full_name,
        urlencoding::encode(&base_sha)
    );
    let head_tree_path = format!(
        "repos/{}/git/trees/{}?recursive=1",
        request.repo_full_name,
        urlencoding::encode(&head_sha)
    );
    let (base_tree, base_tree_paginated) =
        fetch_release_evidence_json::<GitHubEvidenceTreeResponse>(
            state,
            &base_tree_path,
            token,
            audience,
            budget,
        )
        .await?;
    let (head_tree, head_tree_paginated) =
        fetch_release_evidence_json::<GitHubEvidenceTreeResponse>(
            state,
            &head_tree_path,
            token,
            audience,
            budget,
        )
        .await?;
    if base_tree.truncated || head_tree.truncated || base_tree_paginated || head_tree_paginated {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub tree response is truncated".to_owned(),
            retryable: true,
        });
    }

    let base_files = release_evidence_tree_files(&base_tree);
    let head_files = release_evidence_tree_files(&head_tree);
    let mut paths = base_files.keys().cloned().collect::<BTreeSet<_>>();
    paths.extend(head_files.keys().cloned());
    let compare_files = compare
        .files
        .iter()
        .map(|file| (file.filename.as_str(), file))
        .collect::<HashMap<_, _>>();
    let changed_paths = paths
        .into_iter()
        .filter(|path| !release_evidence_file_is_noise(path))
        .filter(|path| base_files.get(path) != head_files.get(path))
        .collect::<Vec<_>>();
    if compare_files.len() > RELEASE_EVIDENCE_MAX_FILES
        || changed_paths.len() > RELEASE_EVIDENCE_MAX_FILES
    {
        return Err(ReleaseEvidenceFailure {
            code: "github_evidence_incomplete".to_owned(),
            message: "GitHub file evidence exceeds the bounded collection size".to_owned(),
            retryable: true,
        });
    }

    let mut resources = vec![
        ReleaseEvidenceResource {
            kind: "compare",
            key: format!("{}...{}", request.base_tag, request.head_tag),
            side: "",
            payload: serde_json::to_value(&compare).map_err(|error| ReleaseEvidenceFailure {
                code: "evidence_serialization_failed".to_owned(),
                message: format!("serialize GitHub compare evidence failed: {error}"),
                retryable: false,
            })?,
        },
        ReleaseEvidenceResource {
            kind: "commit",
            key: head_sha.clone(),
            side: "head",
            payload: serde_json::to_value(&head_commit).map_err(|error| {
                ReleaseEvidenceFailure {
                    code: "evidence_serialization_failed".to_owned(),
                    message: format!("serialize GitHub commit evidence failed: {error}"),
                    retryable: false,
                }
            })?,
        },
        ReleaseEvidenceResource {
            kind: "tree",
            key: base_sha.clone(),
            side: "base",
            payload: serde_json::to_value(&base_tree).map_err(|error| ReleaseEvidenceFailure {
                code: "evidence_serialization_failed".to_owned(),
                message: format!("serialize GitHub base tree evidence failed: {error}"),
                retryable: false,
            })?,
        },
        ReleaseEvidenceResource {
            kind: "tree",
            key: head_sha.clone(),
            side: "head",
            payload: serde_json::to_value(&head_tree).map_err(|error| ReleaseEvidenceFailure {
                code: "evidence_serialization_failed".to_owned(),
                message: format!("serialize GitHub head tree evidence failed: {error}"),
                retryable: false,
            })?,
        },
    ];

    let mut files = Vec::new();
    for path in changed_paths {
        let base = base_files.get(&path);
        let head = head_files.get(&path);
        let base_sha = base.and_then(|entry| entry.0.as_deref());
        let head_sha = head.and_then(|entry| entry.0.as_deref());
        let base_text = match base_sha {
            Some(sha) => {
                fetch_release_evidence_blob(
                    state,
                    &request.repo_full_name,
                    sha,
                    token,
                    audience,
                    budget,
                )
                .await?
            }
            None => None,
        };
        let head_text = match head_sha {
            Some(sha) => {
                fetch_release_evidence_blob(
                    state,
                    &request.repo_full_name,
                    sha,
                    token,
                    audience,
                    budget,
                )
                .await?
            }
            None => None,
        };
        if (base.is_some() && base_text.is_none()) || (head.is_some() && head_text.is_none()) {
            return Err(ReleaseEvidenceFailure {
                code: "github_evidence_incomplete".to_owned(),
                message: format!("GitHub blob evidence is unavailable for {path}"),
                retryable: true,
            });
        }
        let compare_file = compare_files.get(path.as_str()).copied();
        let file_payload = json!({
            "path": path,
            "status": compare_file
                .and_then(|file| file.status.as_deref())
                .unwrap_or_else(|| release_evidence_file_status(base, head)),
            "additions": compare_file.and_then(|file| file.additions),
            "deletions": compare_file.and_then(|file| file.deletions),
            "changes": compare_file.and_then(|file| file.changes),
            "base_sha": base_sha,
            "head_sha": head_sha,
            "base_text": base_text.as_deref(),
            "head_text": head_text.as_deref(),
            "patch_excerpt": match (base_text.as_deref(), head_text.as_deref()) {
                (Some(base), Some(head)) => Some(format!("-{}\n+{}", release_evidence_excerpt(base), release_evidence_excerpt(head))),
                (None, Some(head)) => Some(format!("+{}", release_evidence_excerpt(head))),
                (Some(base), None) => Some(format!("-{}", release_evidence_excerpt(base))),
                (None, None) => None,
            },
        });
        if let Some(sha) = base_sha {
            resources.push(ReleaseEvidenceResource {
                kind: "blob",
                key: sha.to_owned(),
                side: "base",
                payload: json!({"sha": sha, "text": base_text}),
            });
        }
        if let Some(sha) = head_sha {
            resources.push(ReleaseEvidenceResource {
                kind: "blob",
                key: sha.to_owned(),
                side: "head",
                payload: json!({"sha": sha, "text": head_text}),
            });
        }
        resources.push(ReleaseEvidenceResource {
            kind: "file",
            key: path.clone(),
            side: "",
            payload: file_payload.clone(),
        });
        files.push(file_payload);
    }

    let snapshot = json!({
        "version": 1,
        "audience": audience,
        "repo_full_name": request.repo_full_name,
        "release_id": request.release_id,
        "base_tag": request.base_tag,
        "head_tag": request.head_tag,
        "relationship_status": status,
        "base_sha": base_sha,
        "merge_base_sha": compare.merge_base_commit.map(|commit| commit.sha),
        "head_sha": head_sha,
        "ahead_by": compare.ahead_by,
        "behind_by": compare.behind_by,
        "total_commits": compare.total_commits,
        "commits": compare.commits,
        "files": files,
        "coverage_complete": true,
    });
    let serialized = serde_json::to_string(&snapshot).map_err(|error| ReleaseEvidenceFailure {
        code: "evidence_serialization_failed".to_owned(),
        message: format!("serialize release evidence snapshot failed: {error}"),
        retryable: false,
    })?;
    Ok(ReleaseEvidenceCollection {
        snapshot,
        resources,
        content_hash: crate::content_source_identity::sha256_hex(&serialized),
    })
}

async fn collect_release_evidence(
    state: &AppState,
    request: &ReleaseEvidenceRequest,
) -> std::result::Result<ReleaseEvidenceCollection, ReleaseEvidenceFailure> {
    let mut budget = release_evidence_budget();
    collect_release_evidence_with_budget(state, request, &mut budget).await
}

async fn collect_release_evidence_with_budget(
    state: &AppState,
    request: &ReleaseEvidenceRequest,
    budget: &mut crate::github::CompareBudget,
) -> std::result::Result<ReleaseEvidenceCollection, ReleaseEvidenceFailure> {
    let tokens = if let Some(user_id) = request.audience_user_id.as_deref() {
        let connections = state
            .load_github_connections(user_id)
            .await
            .map_err(release_evidence_transport_failure)?;
        if connections.is_empty() {
            return Err(ReleaseEvidenceFailure {
                code: "reauth_required".to_owned(),
                message: "no authorized GitHub connection is available".to_owned(),
                retryable: false,
            });
        }
        connections
            .into_iter()
            .map(|connection| Some(connection.access_token))
            .collect::<Vec<_>>()
    } else {
        vec![None]
    };
    let mut last_error = None;
    for token in tokens {
        match collect_release_evidence_with_token(state, request, token.as_deref(), budget).await {
            Ok(collection) => return Ok(collection),
            Err(error)
                if error.code == "reauth_required" || error.code.contains("access_denied") =>
            {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| ReleaseEvidenceFailure {
        code: "github_evidence_request_failed".to_owned(),
        message: "GitHub evidence collection failed".to_owned(),
        retryable: false,
    }))
}

async fn claim_release_evidence_snapshot(
    state: &AppState,
    task_id: &str,
    snapshot_id: &str,
) -> Result<ReleaseEvidenceSnapshotRow> {
    let now = Utc::now();
    let lease_expires_at =
        (now + chrono::Duration::seconds(RELEASE_EVIDENCE_LEASE_SECS)).to_rfc3339();
    let now_text = now.to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_evidence_claim",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release evidence claim")?;
    let updated = sqlx::query(
        r#"
        UPDATE release_evidence_snapshots
        SET status = 'running', attempt_count = attempt_count + 1,
            task_id = ?, lease_owner = ?, lease_expires_at = ?, updated_at = ?
        WHERE id = ?
          AND status IN ('queued', 'failed', 'running')
          AND (next_retry_at IS NULL OR datetime(next_retry_at) <= datetime(?))
          AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime(?))
          AND attempt_count < ?
          AND (
            lease_owner IS NULL
            OR lease_expires_at IS NULL
            OR julianday(lease_expires_at) <= julianday(?)
            OR (lease_owner = ? AND task_id = ?)
          )
        "#,
    )
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(&lease_expires_at)
    .bind(&now_text)
    .bind(snapshot_id)
    .bind(&now_text)
    .bind(&now_text)
    .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
    .bind(&now_text)
    .bind(state.runtime_owner_id.as_str())
    .bind(task_id)
    .execute(&mut *tx)
    .await
    .context("claim release evidence snapshot")?;
    if updated.rows_affected() == 0 {
        tx.rollback().await.ok();
        return Err(anyhow!(
            "release evidence snapshot is already owned or not ready to retry"
        ));
    }
    let row = sqlx::query_as::<_, ReleaseEvidenceSnapshotRow>(&format!(
        "{RELEASE_EVIDENCE_SNAPSHOT_SELECT} WHERE id = ? LIMIT 1"
    ))
    .bind(snapshot_id)
    .fetch_one(&mut *tx)
    .await
    .context("reload claimed release evidence snapshot")?;
    tx.commit().await.context("commit release evidence claim")?;
    Ok(row)
}

async fn renew_release_evidence_lease(
    state: &AppState,
    task_id: &str,
    snapshot_id: &str,
) -> Result<bool> {
    let now = Utc::now();
    let now_text = now.to_rfc3339();
    let lease_expires_at =
        (now + chrono::Duration::seconds(RELEASE_EVIDENCE_LEASE_SECS)).to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_evidence_lease_heartbeat",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release evidence lease heartbeat")?;
    let updated = sqlx::query(
        r#"
        UPDATE release_evidence_snapshots
        SET lease_expires_at = ?, updated_at = ?
        WHERE id = ?
          AND status = 'running'
          AND task_id = ?
          AND lease_owner = ?
          AND lease_expires_at IS NOT NULL
          AND julianday(lease_expires_at) > julianday(?)
        "#,
    )
    .bind(&lease_expires_at)
    .bind(&now_text)
    .bind(snapshot_id)
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(&now_text)
    .execute(&mut *tx)
    .await
    .context("renew release evidence lease")?;
    tx.commit()
        .await
        .context("commit release evidence lease heartbeat")?;
    Ok(updated.rows_affected() > 0)
}

fn release_evidence_retry_delay(attempt_count: i64) -> chrono::Duration {
    let index = attempt_count.saturating_sub(1).clamp(0, 4) as usize;
    chrono::Duration::seconds(RELEASE_EVIDENCE_RETRY_DELAYS_SECS[index])
}

fn scoped_release_evidence_resource_key(source_revision: &str, resource_key: &str) -> String {
    format!("release-evidence-resource.v1\n{source_revision}\n{resource_key}")
}

async fn persist_release_evidence_failure(
    state: &AppState,
    task_id: &str,
    snapshot_id: &str,
    failure: &ReleaseEvidenceFailure,
) -> Result<()> {
    let now = Utc::now();
    let now_text = now.to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_evidence_failure",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release evidence failure")?;
    let (attempt_count, retry_expires_at) = sqlx::query_as::<_, (i64, Option<String>)>(
        "SELECT attempt_count, retry_expires_at FROM release_evidence_snapshots WHERE id = ? AND task_id = ? AND lease_owner = ?",
    )
    .bind(snapshot_id)
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .fetch_optional(&mut *tx)
    .await
    .context("load release evidence failure attempt")?
    .unwrap_or((0, None));
    let retry_window_open = retry_expires_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .is_some_and(|value| value.with_timezone(&Utc) > now);
    let retryable =
        failure.retryable && attempt_count < RELEASE_EVIDENCE_MAX_ATTEMPTS && retry_window_open;
    let next_retry_at =
        retryable.then(|| (now + release_evidence_retry_delay(attempt_count)).to_rfc3339());
    let updated = sqlx::query(
        r#"
        UPDATE release_evidence_snapshots
        SET status = 'failed', next_retry_at = ?,
            last_error_code = ?, last_error_summary = ?,
            lease_owner = NULL, lease_expires_at = NULL, updated_at = ?
        WHERE id = ? AND task_id = ? AND lease_owner = ?
          AND lease_expires_at IS NOT NULL
          AND julianday(lease_expires_at) > julianday(?)
        "#,
    )
    .bind(next_retry_at.as_deref())
    .bind(&failure.code)
    .bind(&failure.message)
    .bind(&now_text)
    .bind(snapshot_id)
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(&now_text)
    .execute(&mut *tx)
    .await
    .context("persist release evidence failure")?;
    if updated.rows_affected() > 0 {
        sqlx::query(
        "UPDATE content_work_items SET evidence_status = 'failed', updated_at = ? WHERE evidence_snapshot_id = ? AND evidence_status = 'pending'",
        )
        .bind(&now_text)
        .bind(snapshot_id)
        .execute(&mut *tx)
        .await
        .context("mark content work evidence failed")?;
    } else {
        tx.rollback().await.ok();
        return Err(anyhow!("release evidence failure lease was lost"));
    }
    tx.commit()
        .await
        .context("commit release evidence failure")?;
    Ok(())
}

async fn persist_release_evidence_collection(
    state: &AppState,
    task_id: &str,
    snapshot_id: &str,
    collection: ReleaseEvidenceCollection,
) -> Result<()> {
    let snapshot_json = serde_json::to_string(&collection.snapshot)
        .context("serialize collected release evidence")?;
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_evidence_publish",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release evidence publish")?;
    let transaction_now = Utc::now().to_rfc3339();
    let now = transaction_now.clone();
    let snapshot = sqlx::query_as::<_, ReleaseEvidenceSnapshotRow>(&format!(
        "{RELEASE_EVIDENCE_SNAPSHOT_SELECT} WHERE id = ? AND status = 'running' AND task_id = ? AND lease_owner = ? AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) > julianday(?) LIMIT 1"
    ))
    .bind(snapshot_id)
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(&transaction_now)
    .fetch_optional(&mut *tx)
    .await
    .context("check release evidence publish lease")?;
    let Some(snapshot) = snapshot else {
        tx.rollback().await.ok();
        return Err(anyhow!("release evidence publish lease was lost"));
    };
    for resource in &collection.resources {
        let payload_json = serde_json::to_string(&resource.payload)
            .context("serialize release evidence index payload")?;
        let content_hash = crate::content_source_identity::sha256_hex(&payload_json);
        let index_id = local_id::generate_local_id().to_string();
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO release_evidence_index (
              id, repo_id, repo_full_name, audience, audience_user_id,
              resource_kind, resource_key, side, status, payload_json,
              content_hash, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'ready', ?, ?, ?, ?)
            "#,
        )
        .bind(&index_id)
        .bind(snapshot.repo_id)
        .bind(&snapshot.repo_full_name)
        .bind(&snapshot.audience)
        .bind(snapshot.audience_user_id.as_deref())
        .bind(resource.kind)
        .bind(scoped_release_evidence_resource_key(
            snapshot.source_revision.as_str(),
            resource.key.as_str(),
        ))
        .bind(resource.side)
        .bind(&payload_json)
        .bind(&content_hash)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .context("upsert release evidence index resource")?;
        let persisted_index_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM release_evidence_index WHERE repo_id = ? AND audience = ? AND audience_user_id IS ? AND resource_kind = ? AND resource_key = ? AND side = ? LIMIT 1",
        )
        .bind(snapshot.repo_id)
        .bind(&snapshot.audience)
        .bind(snapshot.audience_user_id.as_deref())
        .bind(resource.kind)
        .bind(scoped_release_evidence_resource_key(
            snapshot.source_revision.as_str(),
            resource.key.as_str(),
        ))
        .bind(resource.side)
        .fetch_one(&mut *tx)
        .await
        .context("load release evidence index resource")?;
        sqlx::query(
            "UPDATE release_evidence_index SET status = 'ready', payload_json = ?, content_hash = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&payload_json)
        .bind(&content_hash)
        .bind(&now)
        .bind(&persisted_index_id)
        .execute(&mut *tx)
        .await
        .context("refresh release evidence index resource")?;
        let ordinal = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(ordinal), -1) + 1 FROM release_evidence_snapshot_items WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(&mut *tx)
        .await
        .context("allocate release evidence item ordinal")?;
        sqlx::query(
            "INSERT OR IGNORE INTO release_evidence_snapshot_items (snapshot_id, index_id, ordinal, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(snapshot_id)
        .bind(&persisted_index_id)
        .bind(ordinal)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .context("link release evidence index resource")?;
    }
    let publish_now = Utc::now().to_rfc3339();
    let updated = sqlx::query(
        r#"
        UPDATE release_evidence_snapshots
        SET status = 'ready', snapshot_json = ?, content_hash = ?,
            next_retry_at = NULL, last_error_code = NULL,
            last_error_summary = NULL, lease_owner = NULL,
            lease_expires_at = NULL, updated_at = ?
        WHERE id = ? AND status = 'running' AND task_id = ? AND lease_owner = ?
          AND lease_expires_at IS NOT NULL
          AND julianday(lease_expires_at) > julianday(?)
        "#,
    )
    .bind(&snapshot_json)
    .bind(&collection.content_hash)
    .bind(&publish_now)
    .bind(snapshot_id)
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(&publish_now)
    .execute(&mut *tx)
    .await
    .context("publish release evidence snapshot")?;
    if updated.rows_affected() == 0 {
        tx.rollback().await.ok();
        return Err(anyhow!("release evidence publish lease was lost"));
    }
    sqlx::query(
        "UPDATE content_work_items SET evidence_status = 'ready', updated_at = ? WHERE evidence_snapshot_id = ? AND evidence_status IN ('pending', 'failed')",
    )
    .bind(&publish_now)
    .bind(snapshot_id)
    .execute(&mut *tx)
    .await
    .context("release content work after evidence publish")?;
    tx.commit()
        .await
        .context("commit release evidence publish")?;
    crate::content_processing::wake_global_scheduler();
    Ok(())
}

async fn execute_release_evidence_task(
    state: &AppState,
    task_id: &str,
    payload: &Value,
) -> Result<Value> {
    let snapshot_id = payload
        .get("snapshot_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .context("release evidence task missing snapshot_id")?;
    let request: ReleaseEvidenceRequest =
        serde_json::from_value(payload.clone()).context("invalid release evidence task payload")?;
    request.validate()?;
    let existing = find_release_evidence_snapshot(state, request.request_key().as_str())
        .await?
        .context("release evidence snapshot not found")?;
    if existing.id != snapshot_id {
        return Err(anyhow!("release evidence task snapshot identity mismatch"));
    }
    if existing.status == "ready" {
        return Ok(json!({"snapshot_id": snapshot_id, "status": "ready", "reused": true}));
    }
    let claimed = claim_release_evidence_snapshot(state, task_id, snapshot_id).await?;
    let heartbeat_state = state.clone();
    let heartbeat_task_id = task_id.to_owned();
    let heartbeat_snapshot_id = snapshot_id.to_owned();
    let heartbeat_stop = Arc::new(tokio::sync::Notify::new());
    let heartbeat_healthy = Arc::new(AtomicBool::new(true));
    let heartbeat_stop_task = Arc::clone(&heartbeat_stop);
    let heartbeat_healthy_task = Arc::clone(&heartbeat_healthy);
    let heartbeat = tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(RELEASE_EVIDENCE_LEASE_HEARTBEAT_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = heartbeat_stop_task.notified() => break,
                _ = interval.tick() => {}
            }
            match renew_release_evidence_lease(
                &heartbeat_state,
                heartbeat_task_id.as_str(),
                heartbeat_snapshot_id.as_str(),
            )
            .await
            {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    heartbeat_healthy_task.store(false, Ordering::Release);
                    break;
                }
            }
        }
    });
    let collection_result = match tokio::time::timeout(
        Duration::from_secs(RELEASE_EVIDENCE_COLLECTION_TIMEOUT_SECS),
        collect_release_evidence(state, &request),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(ReleaseEvidenceFailure {
            code: "github_unavailable".to_owned(),
            message: "GitHub evidence collection exceeded its deadline".to_owned(),
            retryable: true,
        }),
    };
    // Stopping the heartbeat must not cancel an in-flight renewal: aborting it
    // would drop an open SQLite write transaction and return its pooled
    // connection at non-zero transaction depth, so the terminal snapshot write
    // below would fail with a non-retryable begin error.
    heartbeat_stop.notify_one();
    let _ = heartbeat.await;
    if !heartbeat_healthy.load(Ordering::Acquire) {
        return Err(anyhow!("release evidence lease was lost during collection"));
    }
    match collection_result {
        Ok(collection) => {
            persist_release_evidence_collection(state, task_id, snapshot_id, collection).await?;
            Ok(json!({"snapshot_id": snapshot_id, "status": "ready"}))
        }
        Err(failure) => {
            persist_release_evidence_failure(state, task_id, snapshot_id, &failure).await?;
            Err(anyhow::Error::new(failure).context(format!(
                "release evidence collection failed after attempt {}",
                claimed.attempt_count
            )))
        }
    }
}

async fn recover_release_evidence_snapshots(state: &AppState) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    state
        .sqlite_writer
        .write_foreground("release_evidence_recover", |_| async {
            sqlx::query(
                r#"
                UPDATE release_evidence_snapshots
                SET status = 'queued', task_id = NULL, lease_owner = NULL,
                    lease_expires_at = NULL, next_retry_at = NULL, updated_at = ?
                WHERE status = 'failed'
                  AND next_retry_at IS NOT NULL
                  AND datetime(next_retry_at) <= datetime(?)
                  AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime(?))
                  AND attempt_count < ?
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("recover retryable release evidence snapshots")?;
            sqlx::query(
                r#"
                UPDATE release_evidence_snapshots
                SET status = CASE
                        WHEN attempt_count >= ? THEN 'failed'
                        WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'failed'
                        ELSE 'queued'
                    END,
                    task_id = NULL, lease_owner = NULL, lease_expires_at = NULL,
                    next_retry_at = NULL,
                    last_error_code = CASE
                        WHEN attempt_count >= ? THEN 'release_evidence_attempt_limit'
                        WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'release_evidence_retry_window_expired'
                        ELSE 'runtime_lease_expired'
                    END,
                    last_error_summary = CASE
                        WHEN attempt_count >= ? THEN 'evidence worker lease expired after the retry limit'
                        WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'evidence worker lease expired after the retry window'
                        ELSE 'evidence worker lease expired'
                    END,
                    updated_at = ?
                WHERE status = 'running'
                  AND lease_expires_at IS NOT NULL
                  AND julianday(lease_expires_at) <= julianday(?)
                "#,
            )
            .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
            .bind(&now)
            .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
            .bind(&now)
            .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("recover stale release evidence snapshots")?;
            sqlx::query(
                r#"
                UPDATE content_work_items
                SET evidence_status = 'failed', updated_at = ?
                WHERE evidence_status = 'pending'
                  AND evidence_snapshot_id IN (
                    SELECT id
                    FROM release_evidence_snapshots
                    WHERE status = 'failed'
                      AND last_error_code IN (
                        'release_evidence_attempt_limit',
                        'release_evidence_retry_window_expired'
                      )
                  )
                "#,
            )
            .bind(&now)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("mark terminal release evidence work items failed")?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;

    let rows = sqlx::query_as::<_, ReleaseEvidenceSnapshotRow>(&format!(
        "{RELEASE_EVIDENCE_SNAPSHOT_SELECT} WHERE status = 'queued' AND (next_retry_at IS NULL OR datetime(next_retry_at) <= datetime(?)) ORDER BY updated_at ASC, id ASC LIMIT 100"
    ))
    .bind(&now)
    .fetch_all(&state.pool)
    .await
    .context("load recoverable release evidence snapshots")?;
    for row in rows {
        let request = ReleaseEvidenceRequest {
            release_id: row.release_id,
            repo_id: row.repo_id,
            repo_full_name: row.repo_full_name,
            base_tag: row.base_tag,
            head_tag: row.head_tag,
            audience_user_id: row.audience_user_id,
            source_revision: row.source_revision,
        };
        let _ = ensure_release_evidence(state, request).await?;
    }
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
struct ReleaseReadingBackfillRunRow {
    id: String,
    window_start_utc: String,
    window_end_utc: String,
    status: String,
    total: i64,
    succeeded: i64,
    failed: i64,
    waiting: i64,
    skipped: i64,
    lease_owner: Option<String>,
    lease_task_id: Option<String>,
    lease_expires_at: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct ReleaseReadingBackfillItemRow {
    run_id: String,
    release_id: i64,
    authorized_user_id: Option<String>,
    published_at: String,
}

/// Freeze the first recent 30-day release set once, then let the normal task
/// worker consume it. The run table is deliberately separate from job_tasks so
/// a restart can recover the window and counters without moving the boundary.
pub async fn enqueue_release_reading_backfill_if_needed(
    state: &AppState,
) -> Result<Option<String>> {
    let latest = sqlx::query_as::<_, ReleaseReadingBackfillRunRow>(
        r#"
        SELECT id, window_start_utc, window_end_utc, status,
               total, succeeded, failed, waiting, skipped,
               lease_owner, lease_task_id, lease_expires_at
        FROM release_reading_backfill_runs
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .fetch_optional(&state.pool)
    .await
    .context("load active release reading backfill")?;

    if let Some(latest) = latest.as_ref()
        && !matches!(
            latest.status.as_str(),
            "queued" | "waiting" | "paused" | "running" | "failed"
        )
    {
        return Ok(None);
    }

    if let Some(latest) = latest.as_ref()
        && latest.status == "waiting"
    {
        let now = Utc::now().to_rfc3339();
        let (_writer, mut tx) = state
            .sqlite_writer
            .begin_immediate_with_priority(
                &state.pool,
                "release_reading_backfill_resume",
                SqliteWritePriority::Background,
            )
            .await
            .context("begin release reading backfill resume")?;
        sqlx::query(
            "UPDATE release_reading_backfill_items SET status = 'pending', error_text = NULL, updated_at = ? WHERE run_id = ? AND status = 'waiting'",
        )
        .bind(&now)
        .bind(&latest.id)
        .execute(&mut *tx)
        .await
        .context("reset waiting release reading backfill items")?;
        sqlx::query(
            "UPDATE release_reading_backfill_runs SET status = 'queued', waiting = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'waiting'), updated_at = ? WHERE id = ? AND status = 'waiting'",
        )
        .bind(&latest.id)
        .bind(&now)
        .bind(&latest.id)
        .execute(&mut *tx)
        .await
        .context("queue release reading backfill resume")?;
        tx.commit()
            .await
            .context("commit release reading backfill resume")?;
    }

    if let Some(latest) = latest.as_ref()
        && latest.status == "paused"
    {
        let now = Utc::now().to_rfc3339();
        let (_writer, mut tx) = state
            .sqlite_writer
            .begin_immediate_with_priority(
                &state.pool,
                "release_reading_backfill_resume_paused",
                SqliteWritePriority::Background,
            )
            .await
            .context("begin paused release reading backfill resume")?;
        sqlx::query(
            "UPDATE release_reading_backfill_items SET status = 'pending', error_text = NULL, updated_at = ? WHERE run_id = ? AND status = 'waiting'",
        )
        .bind(&now)
        .bind(&latest.id)
        .execute(&mut *tx)
        .await
        .context("reset paused release reading backfill items")?;
        sqlx::query(
            "UPDATE release_reading_backfill_runs SET status = 'queued', waiting = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'waiting'), error_text = NULL, updated_at = ? WHERE id = ? AND status = 'paused'",
        )
        .bind(&latest.id)
        .bind(&now)
        .bind(&latest.id)
        .execute(&mut *tx)
        .await
        .context("queue paused release reading backfill resume")?;
        tx.commit()
            .await
            .context("commit paused release reading backfill resume")?;
    }

    let run = if let Some(existing) = latest {
        existing
    } else {
        let now = Utc::now();
        let started_at = now.to_rfc3339();
        let window_start_utc =
            (now - chrono::Duration::days(RELEASE_READING_BACKFILL_WINDOW_DAYS)).to_rfc3339();
        let window_end_utc = now.to_rfc3339();
        let run_id = local_id::generate_local_id().to_string();
        let (_writer, mut tx) = state
            .sqlite_writer
            .begin_immediate_with_priority(
                &state.pool,
                "release_reading_backfill_seed",
                SqliteWritePriority::Background,
            )
            .await
            .context("begin release reading backfill seed")?;
        let concurrent_run = sqlx::query_as::<_, ReleaseReadingBackfillRunRow>(
            r#"
            SELECT id, window_start_utc, window_end_utc, status,
                   total, succeeded, failed, waiting, skipped,
                   lease_owner, lease_task_id, lease_expires_at
            FROM release_reading_backfill_runs
            ORDER BY created_at DESC, id DESC
            LIMIT 1
            "#,
        )
        .fetch_optional(&mut *tx)
        .await
        .context("recheck release reading backfill seed")?;
        if concurrent_run.is_some() {
            tx.rollback().await.ok();
            return Box::pin(enqueue_release_reading_backfill_if_needed(state)).await;
        }
        let inserted = sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'queued', 0, 0, 0, 0, 0, ?, ?)
            "#,
        )
        .bind(&run_id)
        .bind(&started_at)
        .bind(&window_start_utc)
        .bind(&window_end_utc)
        .bind(&started_at)
        .bind(&started_at)
        .execute(&mut *tx)
        .await
        .context("insert release reading backfill run")?;
        if inserted.rows_affected() != 1 {
            tx.rollback().await.ok();
            return Ok(None);
        }
        sqlx::query(
            r#"
            INSERT OR IGNORE INTO release_reading_backfill_items (
              run_id, release_id, authorized_user_id, published_at, status, updated_at
            )
            SELECT
              ?, r.release_id,
              (
                SELECT v.user_id
                FROM user_release_visible_repos v
                JOIN users u ON u.id = v.user_id
                WHERE v.repo_id = r.repo_id
                  AND u.is_disabled = 0
                  AND u.paused_at IS NULL
                ORDER BY v.user_id ASC
                LIMIT 1
              ),
              COALESCE(r.published_at, r.created_at, r.detected_at),
              'pending', ?
            FROM repo_releases r
            WHERE COALESCE(r.is_draft, 0) = 0
              AND COALESCE(r.published_at, r.created_at, r.detected_at) IS NOT NULL
              AND COALESCE(r.published_at, r.created_at, r.detected_at) >= ?
              AND COALESCE(r.published_at, r.created_at, r.detected_at) < ?
              AND EXISTS (
                SELECT 1
                FROM user_release_visible_repos v
                WHERE v.repo_id = r.repo_id
              )
            ORDER BY COALESCE(r.published_at, r.created_at, r.detected_at) ASC,
                     r.release_id ASC
            "#,
        )
        .bind(&run_id)
        .bind(&started_at)
        .bind(&window_start_utc)
        .bind(&window_end_utc)
        .execute(&mut *tx)
        .await
        .context("freeze release reading backfill targets")?;
        sqlx::query(
            r#"
            UPDATE release_reading_backfill_runs
            SET total = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ?),
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&run_id)
        .bind(&started_at)
        .bind(&run_id)
        .execute(&mut *tx)
        .await
        .context("count release reading backfill targets")?;
        tx.commit()
            .await
            .context("commit release reading backfill seed")?;
        let total = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ?",
        )
        .bind(&run_id)
        .fetch_one(&state.pool)
        .await
        .context("load release reading backfill target count")?;
        ReleaseReadingBackfillRunRow {
            id: run_id,
            window_start_utc,
            window_end_utc,
            status: "queued".to_owned(),
            total,
            succeeded: 0,
            failed: 0,
            waiting: 0,
            skipped: 0,
            lease_owner: None,
            lease_task_id: None,
            lease_expires_at: None,
        }
    };

    let mut run = run;
    if run.status == "failed" {
        let now = Utc::now().to_rfc3339();
        let (_writer, mut tx) = state
            .sqlite_writer
            .begin_immediate_with_priority(
                &state.pool,
                "release_reading_backfill_retry_failed",
                SqliteWritePriority::Background,
            )
            .await
            .context("begin failed release reading backfill retry")?;
        sqlx::query(
            "UPDATE release_reading_backfill_items SET status = 'pending', error_text = NULL, updated_at = ? WHERE run_id = ? AND status IN ('failed', 'waiting')",
        )
        .bind(&now)
        .bind(&run.id)
        .execute(&mut *tx)
        .await
        .context("reset failed release reading backfill items")?;
        let updated = sqlx::query(
            r#"
            UPDATE release_reading_backfill_runs
            SET status = 'queued',
                failed = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'failed'),
                waiting = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'waiting'),
                error_text = NULL,
                lease_owner = NULL,
                lease_task_id = NULL,
                lease_expires_at = NULL,
                updated_at = ?
            WHERE id = ? AND status = 'failed'
            "#,
        )
        .bind(&run.id)
        .bind(&run.id)
        .bind(&now)
        .bind(&run.id)
        .execute(&mut *tx)
        .await
        .context("queue failed release reading backfill retry")?;
        if updated.rows_affected() == 0 {
            tx.rollback().await.ok();
            return Box::pin(enqueue_release_reading_backfill_if_needed(state)).await;
        }
        tx.commit()
            .await
            .context("commit failed release reading backfill retry")?;
        run.status = "queued".to_owned();
        run.failed = 0;
        run.waiting = 0;
        run.lease_expires_at = None;
    }
    if run.status == "running" {
        if let Some(existing) =
            find_inflight_task_by_type(state, TASK_RELEASE_READING_BACKFILL).await?
        {
            return Ok(Some(existing.task_id));
        }
        let lease_active = run
            .lease_expires_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|expires_at| expires_at.with_timezone(&Utc) > Utc::now());
        if lease_active {
            return Ok(None);
        }
        let now = Utc::now().to_rfc3339();
        let (_writer, mut tx) = state
            .sqlite_writer
            .begin_immediate_with_priority(
                &state.pool,
                "release_reading_backfill_recover_lease",
                SqliteWritePriority::Background,
            )
            .await
            .context("begin release reading backfill lease recovery")?;
        let recovered = sqlx::query(
        "UPDATE release_reading_backfill_runs SET status = 'queued', lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, error_text = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND lease_owner IS ? AND lease_task_id IS ? AND lease_expires_at IS ?",
        )
        .bind(&now)
        .bind(&run.id)
        .bind(run.lease_owner.as_deref())
        .bind(run.lease_task_id.as_deref())
        .bind(run.lease_expires_at.as_deref())
        .execute(&mut *tx)
        .await
        .context("requeue expired release reading backfill lease")?;
        if recovered.rows_affected() == 0 {
            tx.rollback().await.ok();
            return Ok(None);
        }
        tx.commit()
            .await
            .context("commit release reading backfill lease recovery")?;
        run.status = "queued".to_owned();
        run.lease_expires_at = None;
    }
    let task = enqueue_singleton_task_by_type(
        state,
        NewTask {
            task_type: TASK_RELEASE_READING_BACKFILL.to_owned(),
            payload: json!({
                "run_id": run.id,
                "window_start_utc": run.window_start_utc,
                "window_end_utc": run.window_end_utc,
                "batch_size": RELEASE_READING_BACKFILL_BATCH_SIZE,
            }),
            source: "migration.bootstrap".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
    )
    .await?;
    Ok(Some(task.task_id))
}

pub(crate) fn current_subscription_schedule_key(
    now: DateTime<Utc>,
    interval_minutes: i64,
) -> String {
    let interval_minutes =
        admin_runtime::normalize_sync_auto_fetch_interval_minutes(interval_minutes);
    let bucket_start = now.timestamp().div_euclid(interval_minutes * 60) * interval_minutes * 60;
    format!("interval:{interval_minutes}:{bucket_start}")
}

pub(crate) fn current_star_sync_delta_schedule_key(
    now: DateTime<Utc>,
    interval_minutes: i64,
) -> String {
    let interval_minutes =
        admin_runtime::normalize_star_sync_delta_interval_minutes(interval_minutes);
    let bucket_start = now.timestamp().div_euclid(interval_minutes * 60) * interval_minutes * 60;
    format!("interval:{interval_minutes}:{bucket_start}")
}

pub(crate) fn current_recent_failures_retry_schedule_key(
    now: DateTime<Utc>,
    interval_minutes: i64,
) -> String {
    let interval_minutes =
        admin_runtime::normalize_retry_recent_failures_interval_minutes(interval_minutes);
    let bucket_start = now.timestamp().div_euclid(interval_minutes * 60) * interval_minutes * 60;
    format!("interval:{interval_minutes}:{bucket_start}")
}

async fn task_type_run_in_flight_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    task_type: &str,
) -> Result<bool> {
    // A stale heartbeat is still active until the recovery worker owns and
    // transitions the row with its lease CAS. Treating it as inactive here
    // could dispatch duplicate external work during the recovery window.
    let exists = sqlx::query_scalar::<_, i64>(TASK_TYPE_RUN_IN_FLIGHT_SQL)
        .bind(STATUS_QUEUED)
        .bind(STATUS_RUNNING)
        .bind(task_type)
        .fetch_one(&mut **tx)
        .await
        .with_context(|| format!("failed to query in-flight {task_type} runs"))?;

    Ok(exists != 0)
}

const TASK_TYPE_RUN_IN_FLIGHT_SQL: &str = r#"
        SELECT EXISTS(
            SELECT 1
            FROM job_tasks INDEXED BY idx_job_tasks_status_created_at
            WHERE status IN (?, ?)
              AND task_type = ?
            LIMIT 1
        )
        "#;

async fn rollback_scheduler_dispatch(
    tx: SqliteWriteTransaction<'_>,
    error: anyhow::Error,
) -> anyhow::Error {
    match tx.rollback().await {
        Ok(()) => {
            tracing::debug!(
                event = "scheduler.dispatch_rollback",
                reason = "dispatch_error",
                "scheduler dispatch transaction rolled back before writer release"
            );
            error
        }
        Err(rollback_error) => {
            tracing::error!(
                event = "scheduler.dispatch_rollback_failed",
                ?rollback_error,
                "scheduler dispatch transaction rollback failed before writer release"
            );
            error.context(format!(
                "scheduler dispatch rollback failed: {rollback_error:#}"
            ))
        }
    }
}

macro_rules! scheduler_try {
    ($tx:ident, $result:expr) => {{
        match $result {
            Ok(value) => value,
            Err(error) => {
                let error: anyhow::Error = error.into();
                return Err(rollback_scheduler_dispatch($tx, error).await);
            }
        }
    }};
}

async fn active_star_sync_connection_task_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    github_connection_id: &str,
) -> Result<Option<String>> {
    // Recovery, rather than the scheduler, decides when an expired runtime
    // lease may be replaced. Keeping the row active prevents duplicate syncs.
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT id
        FROM job_tasks
        WHERE task_type IN (?, ?)
          AND status IN (?, ?)
          AND json_valid(payload_json)
          AND json_extract(payload_json, '$.github_connection_id') = ?
        LIMIT 1
        "#,
    )
    .bind(TASK_SYNC_STARRED_DELTA)
    .bind(TASK_SYNC_STARRED_RECONCILE)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .bind(github_connection_id)
    .fetch_optional(&mut **tx)
    .await
    .context("check in-flight star connection task")
}

async fn star_sync_connection_task_in_flight_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    github_connection_id: &str,
) -> Result<bool> {
    Ok(
        active_star_sync_connection_task_in_transaction(tx, github_connection_id)
            .await?
            .is_some(),
    )
}

async fn dispatch_star_reconciliation_atomic(
    state: &AppState,
    user_id: &str,
    github_connection_id: &str,
    full_sweep_interval_minutes: i64,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let now_rfc3339 = now.to_rfc3339();
    let schedule_name =
        format!("{STAR_SYNC_RECONCILE_SCHEDULE_NAME_PREFIX}:{github_connection_id}");
    let Some(_scheduler_guard) = state
        .sqlite_writer
        .try_begin_background_lane(SCHEDULER_DISPATCH_LANE)
    else {
        tracing::debug!(
            event = "scheduler.dispatch_coalesced",
            schedule_name = %schedule_name,
            reason = "scheduler_lane_in_flight",
            "star reconciliation dispatch deferred while another scheduler dispatch is active"
        );
        return Ok(None);
    };
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority_until(
            &state.pool,
            "star_reconciliation_dispatch",
            SqliteWritePriority::Background,
            tokio::time::Instant::now() + SCHEDULER_DISPATCH_TRANSACTION_BUDGET,
        )
        .await
        .context("begin star reconciliation dispatch transaction")?;
    if scheduler_try!(
        tx,
        star_sync_connection_task_in_flight_in_transaction(
            tx.as_transaction_mut(),
            github_connection_id,
        )
        .await
    ) {
        tx.commit()
            .await
            .context("commit coalesced active star reconciliation dispatch")?;
        tracing::info!(
            event = "scheduler.dispatch_coalesced",
            schedule_name = %schedule_name,
            "star connection already has an active task"
        );
        return Ok(None);
    }
    let Some(dispatch) = scheduler_try!(
        tx,
        sync::ensure_star_reconciliation_epoch_due_in_transaction(
            tx.as_transaction_mut(),
            user_id,
            github_connection_id,
            full_sweep_interval_minutes,
            now,
        )
        .await
    ) else {
        tx.commit()
            .await
            .context("commit not-due star reconciliation dispatch")?;
        return Ok(None);
    };

    let marker = scheduler_try!(
        tx,
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT last_dispatch_key, last_task_id FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(&schedule_name)
        .fetch_optional(&mut **tx.as_transaction_mut())
        .await
        .context("load star reconciliation dispatch marker")
    );
    if let Some((Some(last_key), Some(last_task_id))) = marker.as_ref()
        && last_key == &dispatch.schedule_key
    {
        let status = scheduler_try!(
            tx,
            sqlx::query_scalar::<_, Option<String>>("SELECT status FROM job_tasks WHERE id = ?")
                .bind(last_task_id)
                .fetch_optional(&mut **tx.as_transaction_mut())
                .await
                .context("load star reconciliation dispatch task status")
        )
        .flatten();
        if status
            .as_deref()
            .is_some_and(|status| matches!(status, STATUS_QUEUED | STATUS_RUNNING))
        {
            tx.commit()
                .await
                .context("commit coalesced star reconciliation dispatch")?;
            tracing::info!(
                event = "scheduler.dispatch_coalesced",
                schedule_name = %schedule_name,
                schedule_key = %dispatch.schedule_key,
                "star reconciliation dispatch already has an active task"
            );
            return Ok(None);
        }
    }

    let existing_task_id = scheduler_try!(
        tx,
        sqlx::query_scalar::<_, String>(
            r#"
            SELECT id
            FROM job_tasks
            WHERE task_type = ?
              AND status IN (?, ?)
              AND json_valid(payload_json)
              AND json_extract(payload_json, '$.github_connection_id') = ?
            LIMIT 1
            "#,
        )
        .bind(TASK_SYNC_STARRED_RECONCILE)
        .bind(STATUS_QUEUED)
        .bind(STATUS_RUNNING)
        .bind(github_connection_id)
        .fetch_optional(&mut **tx.as_transaction_mut())
        .await
        .context("check active star reconciliation task")
    );
    if let Some(existing_task_id) = existing_task_id {
        scheduler_try!(
            tx,
            upsert_dispatch_state_in_transaction(
                tx.as_transaction_mut(),
                &schedule_name,
                &dispatch.schedule_key,
                &existing_task_id,
                &now_rfc3339,
            )
            .await
        );
        tx.commit()
            .await
            .context("commit linked star reconciliation dispatch")?;
        tracing::info!(
            event = "scheduler.dispatch_coalesced",
            schedule_name = %schedule_name,
            schedule_key = %dispatch.schedule_key,
            task_id = %existing_task_id,
            "linked existing star reconciliation task to dispatch marker"
        );
        return Ok(None);
    }

    let task_id = local_id::generate_local_id().to_string();
    let payload_json = scheduler_try!(
        tx,
        serde_json::to_string(&json!({
            "user_id": user_id,
            "github_connection_id": github_connection_id,
            "epoch_id": dispatch.epoch_id,
            "trigger": "schedule",
            "schedule_key": dispatch.schedule_key,
        }))
        .context("serialize star reconciliation payload")
    );
    scheduler_try!(
        tx,
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, requested_by, parent_task_id,
              payload_json, log_file_path, created_at, started_at, finished_at,
              runtime_owner_id, lease_heartbeat_at, updated_at, result_json
            ) VALUES (?, ?, ?, 'scheduler', NULL, NULL, ?, NULL, ?, NULL, NULL, NULL, NULL, ?, NULL)
            "#,
        )
        .bind(&task_id)
        .bind(TASK_SYNC_STARRED_RECONCILE)
        .bind(STATUS_QUEUED)
        .bind(payload_json)
        .bind(&now_rfc3339)
        .bind(&now_rfc3339)
        .execute(&mut **tx.as_transaction_mut())
        .await
        .context("insert atomic star reconciliation task")
    );
    scheduler_try!(
        tx,
        append_task_event_in_transaction(
            tx.as_transaction_mut(),
            &task_id,
            "task.created",
            json!({
                "task_id": task_id,
                "task_type": TASK_SYNC_STARRED_RECONCILE,
                "status": STATUS_QUEUED,
                "source": "scheduler",
            }),
        )
        .await
    );
    scheduler_try!(
        tx,
        upsert_dispatch_state_in_transaction(
            tx.as_transaction_mut(),
            &schedule_name,
            &dispatch.schedule_key,
            &task_id,
            &now_rfc3339,
        )
        .await
    );
    tx.commit()
        .await
        .context("commit atomic star reconciliation dispatch")?;
    tracing::info!(
        event = "scheduler.dispatch_committed",
        schedule_name = %schedule_name,
        schedule_key = %dispatch.schedule_key,
        task_id = %task_id,
        "star reconciliation task and epoch committed atomically"
    );
    TASK_CLAIM_ADMISSION.wake();
    Ok(Some(task_id))
}

async fn dispatch_scheduled_task_atomic(
    state: &AppState,
    schedule_name: &str,
    schedule_key: &str,
    new_task: NewTask,
    dispatch_policy: ScheduledDispatchPolicy,
    clear_sync_effective_at: bool,
    due_at: Option<DateTime<Utc>>,
) -> Result<Option<String>> {
    let now = Utc::now().to_rfc3339();
    let task_id = local_id::generate_local_id().to_string();
    let payload_json = serde_json::to_string(&new_task.payload).context("serialize payload")?;
    let log_file_path = build_task_log_path(state, &new_task.task_type, &task_id)?;

    let Some(_scheduler_guard) = state
        .sqlite_writer
        .try_begin_background_lane(SCHEDULER_DISPATCH_LANE)
    else {
        tracing::debug!(
            event = "scheduler.dispatch_coalesced",
            schedule_name,
            schedule_key,
            reason = "scheduler_lane_in_flight",
            "scheduler dispatch deferred while another scheduler dispatch is active"
        );
        return Ok(None);
    };
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority_until(
            &state.pool,
            "scheduled_task_dispatch",
            SqliteWritePriority::Background,
            tokio::time::Instant::now() + SCHEDULER_DISPATCH_TRANSACTION_BUDGET,
        )
        .await?;

    let last_dispatch_key = scheduler_try!(
        tx,
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT last_dispatch_key FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(schedule_name)
        .fetch_optional(&mut **tx.as_transaction_mut())
        .await
    )
    .flatten();
    if last_dispatch_key.as_deref() == Some(schedule_key) {
        tx.commit().await?;
        tracing::info!(
            event = "scheduler.dispatch_coalesced",
            schedule_name,
            schedule_key,
            "scheduler dispatch already committed"
        );
        return Ok(None);
    }
    if let Some(due_at) = due_at {
        let effective_at = scheduler_try!(
            tx,
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT sync_auto_fetch_effective_at FROM admin_runtime_settings WHERE id = 1",
            )
            .fetch_optional(&mut **tx.as_transaction_mut())
            .await
        )
        .flatten();
        if effective_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|value| value.with_timezone(&Utc) > due_at)
        {
            tx.commit().await?;
            tracing::info!(
                event = "scheduler.dispatch_not_due",
                schedule_name,
                schedule_key,
                "scheduler dispatch remained behind its effective boundary"
            );
            return Ok(None);
        }
    }

    let skipped_result = match &dispatch_policy {
        ScheduledDispatchPolicy::SkipActiveSubscription
            if scheduler_try!(
                tx,
                task_type_run_in_flight_in_transaction(
                    tx.as_transaction_mut(),
                    crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
                )
                .await
            ) =>
        {
            Some(sync::skipped_subscription_result(
                schedule_key,
                "previous_run_active",
            ))
        }
        ScheduledDispatchPolicy::SkipActiveRecentFailures { interval_minutes }
            if scheduler_try!(
                tx,
                task_type_run_in_flight_in_transaction(
                    tx.as_transaction_mut(),
                    TASK_RETRY_RECENT_FAILURES,
                )
                .await
            ) =>
        {
            Some(json!({
                "skipped": true,
                "skip_reason": "previous_run_active",
                "schedule_key": schedule_key,
                "interval_minutes": interval_minutes,
                "daily_brief": retry_kind_empty_summary("daily_brief"),
                "polish": retry_kind_empty_summary("polish"),
                "translation": retry_kind_empty_summary("translation"),
            }))
        }
        ScheduledDispatchPolicy::CoalesceActiveStarConnection(github_connection_id) => {
            if let Some(active_task_id) = scheduler_try!(
                tx,
                active_star_sync_connection_task_in_transaction(
                    tx.as_transaction_mut(),
                    github_connection_id,
                )
                .await
            ) {
                scheduler_try!(
                    tx,
                    upsert_dispatch_state_in_transaction(
                        tx.as_transaction_mut(),
                        schedule_name,
                        schedule_key,
                        &active_task_id,
                        &now,
                    )
                    .await
                );
                tx.commit()
                    .await
                    .context("commit coalesced active star dispatch")?;
                tracing::info!(
                    event = "scheduler.dispatch_coalesced",
                    schedule_name,
                    schedule_key,
                    task_id = active_task_id,
                    "star connection already has an active task"
                );
                return Ok(None);
            }
            None
        }
        _ => None,
    };
    let skipped = skipped_result.is_some();
    let started_at = skipped.then_some(now.as_str());
    let task_status = if skipped {
        STATUS_RUNNING
    } else {
        STATUS_QUEUED
    };

    scheduler_try!(
        tx,
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, requested_by, parent_task_id,
              payload_json, log_file_path, created_at, started_at, finished_at,
              runtime_owner_id, lease_heartbeat_at, updated_at, result_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?, ?)
            "#,
        )
        .bind(&task_id)
        .bind(&new_task.task_type)
        .bind(task_status)
        .bind(&new_task.source)
        .bind(new_task.requested_by.as_deref())
        .bind(new_task.parent_task_id.as_deref())
        .bind(&payload_json)
        .bind(log_file_path.as_deref())
        .bind(&now)
        .bind(started_at)
        .bind(skipped.then_some(state.runtime_owner_id.as_str()))
        .bind(started_at)
        .bind(&now)
        .bind(Option::<&str>::None)
        .execute(&mut **tx.as_transaction_mut())
        .await
        .context("failed to insert scheduled task")
    );

    scheduler_try!(
        tx,
        append_task_event_in_transaction(
            tx.as_transaction_mut(),
            &task_id,
            "task.created",
            json!({
                "task_id": task_id,
                "task_type": new_task.task_type,
                "status": STATUS_QUEUED,
                "source": new_task.source,
            }),
        )
        .await
    );

    if let Some(result) = skipped_result {
        scheduler_try!(
            tx,
            append_task_event_in_transaction(
                tx.as_transaction_mut(),
                &task_id,
                "task.running",
                json!({
                    "task_id": task_id,
                    "status": STATUS_RUNNING,
                }),
            )
            .await
        );
        scheduler_try!(
            tx,
            append_task_event_in_transaction(
                tx.as_transaction_mut(),
                &task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "skipped",
                    "schedule_key": schedule_key,
                    "skip_reason": "previous_run_active",
                }),
            )
            .await
        );
        let result_json = scheduler_try!(
            tx,
            serde_json::to_string(&result).context("serialize skipped result")
        );
        scheduler_try!(
            tx,
            sqlx::query(
                r#"
                UPDATE job_tasks
                SET status = ?, result_json = ?, finished_at = ?,
                    runtime_owner_id = NULL, lease_heartbeat_at = NULL, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(STATUS_SUCCEEDED)
            .bind(result_json)
            .bind(&now)
            .bind(&now)
            .bind(&task_id)
            .execute(&mut **tx.as_transaction_mut())
            .await
            .context("finalize skipped scheduled task")
        );
        scheduler_try!(
            tx,
            append_task_event_in_transaction(
                tx.as_transaction_mut(),
                &task_id,
                "task.completed",
                json!({
                    "task_id": task_id,
                    "status": STATUS_SUCCEEDED,
                    "skipped": true,
                }),
            )
            .await
        );
    }

    scheduler_try!(
        tx,
        upsert_dispatch_state_in_transaction(
            tx.as_transaction_mut(),
            schedule_name,
            schedule_key,
            &task_id,
            &now,
        )
        .await
    );
    if clear_sync_effective_at {
        scheduler_try!(
            tx,
            sqlx::query(
                "UPDATE admin_runtime_settings SET sync_auto_fetch_effective_at = NULL, updated_at = ? WHERE id = 1",
            )
            .bind(&now)
            .execute(&mut **tx.as_transaction_mut())
            .await
            .context("clear sync auto-fetch effective timestamp")
        );
    }

    tx.commit().await?;
    tracing::info!(
        event = "scheduler.dispatch_committed",
        schedule_name,
        schedule_key,
        task_id,
        status = if skipped {
            STATUS_SUCCEEDED
        } else {
            STATUS_QUEUED
        },
        "scheduler task and dispatch marker committed atomically"
    );
    if !skipped {
        TASK_CLAIM_ADMISSION.wake();
    } else if let Err(error) = append_task_log_entry(
        state,
        &task_id,
        json!({
            "at": now,
            "level": "warning",
            "stage": "scheduler",
            "event_type": "run_skipped",
            "task_id": task_id,
            "schedule_key": schedule_key,
            "message": "scheduled run skipped because a previous run is still active",
            "skip_reason": "previous_run_active"
        }),
    )
    .await
    {
        tracing::warn!(
            ?error,
            task_id,
            "failed to write skipped scheduler task log"
        );
    }

    Ok(Some(task_id))
}

async fn dispatch_daily_brief_slot_atomic(
    state: &AppState,
    hour_utc: i64,
    hour_key: &str,
    due_users: Vec<DailySlotUserSnapshot>,
    dispatch_at: &str,
) -> Result<Option<String>> {
    let task_id = local_id::generate_local_id().to_string();
    let payload = json!({
        "hour_utc": hour_utc,
        "hour_key": hour_key,
        "users": due_users,
    });
    let payload_json = serde_json::to_string(&payload).context("serialize daily slot payload")?;

    let Some(_scheduler_guard) = state
        .sqlite_writer
        .try_begin_background_lane(SCHEDULER_DISPATCH_LANE)
    else {
        tracing::debug!(
            event = "scheduler.dispatch_coalesced",
            schedule_name = "daily_brief_hour_slot",
            schedule_key = hour_key,
            reason = "scheduler_lane_in_flight",
            "daily brief dispatch deferred while another scheduler dispatch is active"
        );
        return Ok(None);
    };
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority_until(
            &state.pool,
            "daily_brief_hour_slot_dispatch",
            SqliteWritePriority::Background,
            tokio::time::Instant::now() + SCHEDULER_DISPATCH_TRANSACTION_BUDGET,
        )
        .await?;
    let slot = scheduler_try!(
        tx,
        sqlx::query_as::<_, SlotRow>(
            "SELECT enabled, last_dispatch_at FROM daily_brief_hour_slots WHERE hour_utc = ? LIMIT 1",
        )
        .bind(hour_utc)
        .fetch_optional(&mut **tx.as_transaction_mut())
        .await
    );
    let Some(slot) = slot else {
        tx.commit().await?;
        return Ok(None);
    };
    if slot.enabled == 0
        || slot
            .last_dispatch_at
            .as_deref()
            .is_some_and(|value| value.starts_with(hour_key))
    {
        tx.commit().await?;
        return Ok(None);
    }

    scheduler_try!(
        tx,
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, requested_by, parent_task_id,
              payload_json, log_file_path, created_at, started_at, finished_at,
              runtime_owner_id, lease_heartbeat_at, updated_at, result_json
            ) VALUES (?, ?, ?, ?, NULL, NULL, ?, NULL, ?, NULL, NULL, NULL, NULL, ?, NULL)
            "#,
        )
        .bind(&task_id)
        .bind(TASK_BRIEF_DAILY_SLOT)
        .bind(STATUS_QUEUED)
        .bind("scheduler")
        .bind(&payload_json)
        .bind(dispatch_at)
        .bind(dispatch_at)
        .execute(&mut **tx.as_transaction_mut())
        .await
        .context("failed to insert daily brief slot task")
    );
    scheduler_try!(
        tx,
        append_task_event_in_transaction(
            tx.as_transaction_mut(),
            &task_id,
            "task.created",
            json!({
                "task_id": task_id,
                "task_type": TASK_BRIEF_DAILY_SLOT,
                "status": STATUS_QUEUED,
                "source": "scheduler",
            }),
        )
        .await
    );
    scheduler_try!(
        tx,
        sqlx::query(
            "UPDATE daily_brief_hour_slots SET last_dispatch_at = ?, updated_at = ? WHERE hour_utc = ?",
        )
        .bind(dispatch_at)
        .bind(dispatch_at)
        .bind(hour_utc)
        .execute(&mut **tx.as_transaction_mut())
        .await
        .context("update daily brief hour slot dispatch")
    );
    tx.commit().await?;
    TASK_CLAIM_ADMISSION.wake();
    Ok(Some(task_id))
}

async fn append_task_event_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    event_type: &str,
    payload: Value,
) -> Result<()> {
    let payload_json = serde_json::to_string(&payload).context("serialize task event payload")?;
    sqlx::query(
        "INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(local_id::generate_local_id().to_string())
    .bind(task_id)
    .bind(event_type)
    .bind(payload_json)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("failed to insert task event in transaction")?;
    Ok(())
}

async fn upsert_dispatch_state_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    schedule_name: &str,
    schedule_key: &str,
    task_id: &str,
    now: &str,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO scheduled_task_dispatch_state (
          schedule_name, last_dispatch_key, last_task_id, updated_at
        ) VALUES (?, ?, ?, ?)
        ON CONFLICT(schedule_name) DO UPDATE SET
          last_dispatch_key = excluded.last_dispatch_key,
          last_task_id = excluded.last_task_id,
          updated_at = excluded.updated_at
        "#,
    )
    .bind(schedule_name)
    .bind(schedule_key)
    .bind(task_id)
    .bind(now)
    .execute(&mut **tx)
    .await
    .context("failed to update scheduler dispatch state")?;
    Ok(())
}

#[cfg(test)]
async fn upsert_dispatch_state(
    state: &AppState,
    schedule_name: &str,
    schedule_key: &str,
    task_id: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    state
        .sqlite_writer
        .write("scheduled_task_dispatch_state_upsert", |_| async {
            sqlx::query(
                r#"
                INSERT INTO scheduled_task_dispatch_state (
                  schedule_name,
                  last_dispatch_key,
                  last_task_id,
                  updated_at
                ) VALUES (?, ?, ?, ?)
                ON CONFLICT(schedule_name) DO UPDATE SET
                  last_dispatch_key = excluded.last_dispatch_key,
                  last_task_id = excluded.last_task_id,
                  updated_at = excluded.updated_at
                "#,
            )
            .bind(schedule_name)
            .bind(schedule_key)
            .bind(task_id)
            .bind(now.as_str())
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to upsert subscription dispatch state")?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    Ok(())
}

#[cfg(test)]
async fn update_daily_brief_hour_slot_dispatch(
    state: &AppState,
    hour_utc: i64,
    dispatch_at: &str,
) -> Result<()> {
    state
        .sqlite_writer
        .write("daily_brief_hour_slot_dispatch", |_| async {
            sqlx::query(
                r#"
                UPDATE daily_brief_hour_slots
                SET last_dispatch_at = ?, updated_at = ?
                WHERE hour_utc = ?
                "#,
            )
            .bind(dispatch_at)
            .bind(dispatch_at)
            .bind(hour_utc)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to update slot last_dispatch_at")?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    Ok(())
}

async fn mark_brief_generation_source(
    state: &AppState,
    brief_id: &str,
    generation_source: &'static str,
    updated_at: &str,
    lane: &'static str,
) -> Result<()> {
    state
        .sqlite_writer
        .write(lane, |_| async {
            sqlx::query(
                r#"
                UPDATE briefs
                SET generation_source = ?,
                    updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(generation_source)
            .bind(updated_at)
            .bind(brief_id)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .with_context(|| format!("failed to mark brief {brief_id} as {generation_source}"))?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    Ok(())
}

fn task_supports_log_file(task_type: &str) -> bool {
    matches!(
        task_type,
        crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS | TASK_SYNC_ACCESS_REFRESH
    )
}

fn task_log_relative_path(task_type: &str, task_id: &str, now: DateTime<Utc>) -> PathBuf {
    PathBuf::from(task_type.replace('.', "-"))
        .join(now.format("%Y-%m-%d").to_string())
        .join(format!("{task_id}.ndjson"))
}

fn build_task_log_path(state: &AppState, task_type: &str, task_id: &str) -> Result<Option<String>> {
    if !task_supports_log_file(task_type) {
        return Ok(None);
    }

    let relative_path = task_log_relative_path(task_type, task_id, Utc::now());
    let full_path = state.config.task_log_dir.join(relative_path);
    Ok(Some(full_path.to_string_lossy().into_owned()))
}

pub async fn load_task_log_path(state: &AppState, task_id: &str) -> Result<Option<String>> {
    let log_file_path = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT log_file_path
        FROM job_tasks
        WHERE id = ?
        LIMIT 1
        "#,
    )
    .bind(task_id)
    .fetch_optional(&state.pool)
    .await
    .context("failed to query task log path")?;
    Ok(log_file_path.flatten())
}

pub async fn ensure_task_log_parent(log_file_path: &Path) -> Result<()> {
    if let Some(parent) = log_file_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create task log parent directory {parent:?}"))?;
    }
    Ok(())
}

pub async fn append_task_log_entry(state: &AppState, task_id: &str, entry: Value) -> Result<()> {
    let Some(log_file_path) = load_task_log_path(state, task_id).await? else {
        return Ok(());
    };
    let line = serde_json::to_vec(&entry).context("serialize task log entry")?;
    ensure_task_log_parent(Path::new(&log_file_path)).await?;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file_path)
        .await
        .with_context(|| format!("failed to open task log file {log_file_path}"))?;
    file.write_all(&line)
        .await
        .with_context(|| format!("failed to write task log file {log_file_path}"))?;
    file.write_all(b"\n")
        .await
        .with_context(|| format!("failed to write task log newline {log_file_path}"))?;
    file.flush()
        .await
        .with_context(|| format!("failed to flush task log file {log_file_path}"))?;
    Ok(())
}

async fn insert_task_record(
    state: &AppState,
    new_task: &NewTask,
    status: &str,
    started_at: Option<&str>,
    runtime_owner_id: Option<&str>,
    lease_heartbeat_at: Option<&str>,
) -> Result<String> {
    let task_id = crate::local_id::generate_local_id();
    let now = Utc::now().to_rfc3339();
    let payload_json = serde_json::to_string(&new_task.payload).context("serialize payload")?;
    let log_file_path = build_task_log_path(state, &new_task.task_type, &task_id)?;

    state
        .sqlite_writer
        .write_foreground("job_task_insert", |_| async {
            sqlx::query(
                r#"
                INSERT INTO job_tasks (
                  id,
                  task_type,
                  status,
                  source,
                  requested_by,
                  parent_task_id,
                  payload_json,
                  log_file_path,
                  created_at,
                  started_at,
                  runtime_owner_id,
                  lease_heartbeat_at,
                  updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&task_id)
            .bind(&new_task.task_type)
            .bind(status)
            .bind(&new_task.source)
            .bind(new_task.requested_by.as_deref())
            .bind(new_task.parent_task_id.as_deref())
            .bind(payload_json.as_str())
            .bind(log_file_path.as_deref())
            .bind(now.as_str())
            .bind(started_at)
            .bind(runtime_owner_id)
            .bind(lease_heartbeat_at)
            .bind(now.as_str())
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to insert job task")?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;

    if status == STATUS_QUEUED {
        TASK_CLAIM_ADMISSION.wake();
    }
    Ok(task_id)
}

pub async fn enqueue_task(state: &AppState, new_task: NewTask) -> Result<EnqueuedTask> {
    let task_id = insert_task_record(state, &new_task, STATUS_QUEUED, None, None, None).await?;

    append_task_event(
        state,
        &task_id,
        "task.created",
        json!({
            "task_id": task_id,
            "task_type": new_task.task_type,
            "status": STATUS_QUEUED,
            "source": new_task.source,
        }),
    )
    .await?;

    Ok(EnqueuedTask {
        task_id,
        task_type: new_task.task_type,
        status: STATUS_QUEUED.to_owned(),
        reused: false,
    })
}

pub async fn find_inflight_task_for_requester(
    state: &AppState,
    task_type: &str,
    requested_by: &str,
) -> Result<Option<EnqueuedTask>> {
    #[derive(Debug, sqlx::FromRow)]
    struct InflightTaskRow {
        id: String,
        task_type: String,
        status: String,
    }

    let row = sqlx::query_as::<_, InflightTaskRow>(
        r#"
        SELECT id, task_type, status
        FROM job_tasks
        WHERE task_type = ?
          AND requested_by = ?
          AND status IN (?, ?)
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(task_type)
    .bind(requested_by)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .fetch_optional(&state.pool)
    .await
    .context("failed to find inflight task for requester")?;

    Ok(row.map(|row| EnqueuedTask {
        task_id: row.id,
        task_type: row.task_type,
        status: row.status,
        reused: true,
    }))
}

pub async fn find_inflight_task_by_type(
    state: &AppState,
    task_type: &str,
) -> Result<Option<EnqueuedTask>> {
    #[derive(Debug, sqlx::FromRow)]
    struct InflightTaskRow {
        id: String,
        task_type: String,
        status: String,
    }

    let row = sqlx::query_as::<_, InflightTaskRow>(
        r#"
        SELECT id, task_type, status
        FROM job_tasks
        WHERE task_type = ?
          AND status IN (?, ?)
          AND (status = ? OR cancel_requested = 0)
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(task_type)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .bind(STATUS_QUEUED)
    .fetch_optional(&state.pool)
    .await
    .context("failed to find inflight task by type")?;

    Ok(row.map(|row| EnqueuedTask {
        task_id: row.id,
        task_type: row.task_type,
        status: row.status,
        reused: true,
    }))
}

pub async fn enqueue_singleton_task_for_requester(
    state: &AppState,
    new_task: NewTask,
) -> Result<EnqueuedTask> {
    let _guard = task_singleton_enqueue_lock().lock().await;
    if let Some(requested_by) = new_task.requested_by.as_deref()
        && let Some(existing) =
            find_inflight_task_for_requester(state, &new_task.task_type, requested_by).await?
    {
        return Ok(existing);
    }
    let task_type = new_task.task_type.clone();
    let requested_by = new_task.requested_by.clone();
    match enqueue_task(state, new_task).await {
        Ok(task) => Ok(task),
        Err(error) if is_unique_violation(&error) => find_inflight_task_for_requester(
            state,
            &task_type,
            requested_by
                .as_deref()
                .context("singleton task requester disappeared after unique conflict")?,
        )
        .await?
        .context("inflight requester task disappeared after unique conflict"),
        Err(error) => Err(error),
    }
}

/// Enqueue a requester singleton only while its captured reconcile generation
/// is still pending. The demand check and task insert share one SQLite write
/// statement so a concurrent generation acknowledgement cannot create stale
/// work.
pub async fn enqueue_singleton_task_for_requester_if_generation_pending(
    state: &AppState,
    new_task: NewTask,
    generation: i64,
) -> Result<Option<EnqueuedTask>> {
    let _guard = task_singleton_enqueue_lock().lock().await;
    let requested_by = new_task
        .requested_by
        .as_deref()
        .context("generation singleton task requires requested_by")?
        .to_owned();
    let task_type = new_task.task_type.clone();
    if let Some(existing) =
        find_inflight_task_for_requester(state, &task_type, &requested_by).await?
    {
        return Ok(Some(existing));
    }

    let task_id = crate::local_id::generate_local_id();
    let now = Utc::now().to_rfc3339();
    let payload_json = serde_json::to_string(&new_task.payload).context("serialize payload")?;
    let inserted = state
        .sqlite_writer
        .write_foreground("job_task_insert_if_reconcile_pending", |_| async {
            let result = sqlx::query(
                r#"
                INSERT INTO job_tasks (
                  id, task_type, status, source, requested_by, parent_task_id,
                  payload_json, log_file_path, created_at, started_at,
                  runtime_owner_id, lease_heartbeat_at, updated_at
                )
                SELECT ?, ?, ?, ?, ?, ?, ?, NULL, ?, NULL, NULL, NULL, ?
                WHERE EXISTS (
                  SELECT 1
                  FROM webhook_push_reconcile_demands
                  WHERE user_id = ?
                    AND requested_generation = ?
                    AND completed_generation < ?
                )
                "#,
            )
            .bind(&task_id)
            .bind(&new_task.task_type)
            .bind(STATUS_QUEUED)
            .bind(&new_task.source)
            .bind(Some(requested_by.as_str()))
            .bind(new_task.parent_task_id.as_deref())
            .bind(&payload_json)
            .bind(&now)
            .bind(&now)
            .bind(&requested_by)
            .bind(generation)
            .bind(generation)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("insert generation-gated job task")?;
            Ok::<_, anyhow::Error>(result.rows_affected() != 0)
        })
        .await;

    match inserted {
        Ok(true) => {
            TASK_CLAIM_ADMISSION.wake();
            let task = EnqueuedTask {
                task_id,
                task_type: new_task.task_type.clone(),
                status: STATUS_QUEUED.to_owned(),
                reused: false,
            };
            append_task_event(
                state,
                &task.task_id,
                "task.created",
                json!({
                    "task_id": task.task_id,
                    "task_type": new_task.task_type,
                    "status": STATUS_QUEUED,
                    "source": new_task.source,
                }),
            )
            .await?;
            Ok(Some(task))
        }
        Ok(false) => Ok(None),
        Err(error) if is_unique_violation(&error) => {
            Ok(find_inflight_task_for_requester(state, &task_type, &requested_by).await?)
        }
        Err(error) => Err(error),
    }
}

pub async fn enqueue_singleton_task_by_type(
    state: &AppState,
    new_task: NewTask,
) -> Result<EnqueuedTask> {
    let _guard = task_singleton_enqueue_lock().lock().await;
    if let Some(existing) = find_inflight_task_by_type(state, &new_task.task_type).await? {
        return Ok(existing);
    }
    let task_type = new_task.task_type.clone();
    match enqueue_task(state, new_task).await {
        Ok(task) => Ok(task),
        Err(error) if is_unique_violation(&error) => find_inflight_task_by_type(state, &task_type)
            .await?
            .context("inflight task disappeared after unique conflict"),
        Err(error) => Err(error),
    }
}

async fn enqueue_release_reading_backfill_follow_up_if_queued(
    state: &AppState,
    payload: &Value,
) -> Result<()> {
    let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
        return Ok(());
    };
    let _guard = task_singleton_enqueue_lock().lock().await;
    let queued = sqlx::query_scalar::<_, String>(
        "SELECT status FROM release_reading_backfill_runs WHERE id = ? LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(&state.pool)
    .await
    .context("load queued release reading backfill follow-up")?;
    if queued.as_deref() != Some("queued") {
        return Ok(());
    }
    let has_matching_task = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM job_tasks WHERE task_type = ? AND status IN (?, ?) AND json_valid(payload_json) AND json_extract(payload_json, '$.run_id') = ?)",
    )
    .bind(TASK_RELEASE_READING_BACKFILL)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .bind(run_id)
    .fetch_one(&state.pool)
    .await
    .context("check queued release reading backfill follow-up")?
        != 0;
    if has_matching_task {
        return Ok(());
    }
    enqueue_task(
        state,
        NewTask {
            task_type: TASK_RELEASE_READING_BACKFILL.to_owned(),
            payload: payload.clone(),
            source: "release_reading_backfill.resume".to_owned(),
            requested_by: None,
            parent_task_id: None,
        },
    )
    .await?;
    Ok(())
}

#[allow(dead_code)]
pub async fn enqueue_singleton_task_for_requester_and_payload(
    state: &AppState,
    new_task: NewTask,
) -> Result<EnqueuedTask> {
    let _guard = task_singleton_enqueue_lock().lock().await;
    let requested_by = new_task
        .requested_by
        .as_deref()
        .context("payload singleton task requires requested_by")?
        .to_owned();
    let task_type = new_task.task_type.clone();
    let payload_json = serde_json::to_string(&new_task.payload).context("serialize payload")?;
    if let Some(existing) = find_inflight_task_for_requester_and_payload(
        state,
        &task_type,
        &requested_by,
        &payload_json,
    )
    .await?
    {
        return Ok(existing);
    }
    match enqueue_task(state, new_task).await {
        Ok(task) => Ok(task),
        Err(error) if is_unique_violation(&error) => find_inflight_task_for_requester_and_payload(
            state,
            &task_type,
            &requested_by,
            &payload_json,
        )
        .await?
        .context("inflight payload task disappeared after unique conflict"),
        Err(error) => Err(error),
    }
}

pub(crate) fn is_unique_violation(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .is_some_and(|error| match error {
                sqlx::Error::Database(database) => database.is_unique_violation(),
                _ => false,
            })
    })
}

#[allow(dead_code)]
async fn find_inflight_task_for_requester_and_payload(
    state: &AppState,
    task_type: &str,
    requested_by: &str,
    payload_json: &str,
) -> Result<Option<EnqueuedTask>> {
    let row = sqlx::query_as::<_, (String, String, String)>(
        r#"
        SELECT id, task_type, status
        FROM job_tasks
        WHERE task_type = ? AND requested_by = ? AND payload_json = ?
          AND status IN (?, ?)
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(task_type)
    .bind(requested_by)
    .bind(payload_json)
    .bind(STATUS_QUEUED)
    .bind(STATUS_RUNNING)
    .fetch_optional(&state.pool)
    .await
    .context("failed to find inflight task by requester and payload")?;
    Ok(row.map(|(task_id, task_type, status)| EnqueuedTask {
        task_id,
        task_type,
        status,
        reused: true,
    }))
}

pub async fn start_inline_task(state: &AppState, new_task: NewTask) -> Result<EnqueuedTask> {
    let now = Utc::now().to_rfc3339();
    let task_id = insert_task_record(
        state,
        &new_task,
        STATUS_RUNNING,
        Some(now.as_str()),
        Some(state.runtime_owner_id.as_str()),
        Some(now.as_str()),
    )
    .await?;

    append_task_event(
        state,
        &task_id,
        "task.created",
        json!({
            "task_id": task_id,
            "task_type": new_task.task_type,
            "status": STATUS_QUEUED,
            "source": new_task.source,
        }),
    )
    .await?;
    append_task_event(
        state,
        &task_id,
        "task.running",
        json!({
            "task_id": task_id,
            "status": STATUS_RUNNING,
        }),
    )
    .await?;

    Ok(EnqueuedTask {
        task_id,
        task_type: new_task.task_type,
        status: STATUS_RUNNING.to_owned(),
        reused: false,
    })
}

pub fn spawn_task_lease_heartbeat(
    state: Arc<AppState>,
    task_id: String,
) -> runtime::LeaseHeartbeat {
    runtime::spawn_lease_heartbeat(
        "job_tasks",
        runtime::RUNTIME_LEASE_HEARTBEAT_INTERVAL,
        move || {
            let state = state.clone();
            let task_id = task_id.clone();
            async move { heartbeat_task_lease(state.as_ref(), task_id.as_str()).await }
        },
    )
}

pub async fn complete_task(
    state: &AppState,
    task_id: &str,
    status: &str,
    result: Option<Value>,
    error_message: Option<String>,
) -> Result<bool> {
    finalize_task_if_owned(
        state,
        task_id,
        status,
        result,
        error_message,
        state.runtime_owner_id.as_str(),
    )
    .await
}

struct RescheduleTaskOptions<'a> {
    retry_count: Option<u8>,
    payload_json: Option<String>,
    result: Value,
    runtime_owner_id: Option<&'a str>,
    release_backfill_run_id: Option<&'a str>,
}

pub(crate) async fn reschedule_task_if_owned(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    result: Value,
) -> Result<bool> {
    reschedule_task_inner(
        state,
        task_id,
        available_at,
        RescheduleTaskOptions {
            retry_count: None,
            payload_json: None,
            result,
            runtime_owner_id: Some(state.runtime_owner_id.as_str()),
            release_backfill_run_id: None,
        },
    )
    .await
}

pub(crate) async fn reschedule_task_with_retry_count_if_owned(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    retry_count: u8,
    result: Value,
) -> Result<bool> {
    reschedule_task_inner(
        state,
        task_id,
        available_at,
        RescheduleTaskOptions {
            retry_count: Some(retry_count),
            payload_json: None,
            result,
            runtime_owner_id: Some(state.runtime_owner_id.as_str()),
            release_backfill_run_id: None,
        },
    )
    .await
}

async fn reschedule_release_reading_backfill_with_retry_count_if_owned(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    retry_count: u8,
    run_id: &str,
    result: Value,
) -> Result<bool> {
    reschedule_task_inner(
        state,
        task_id,
        available_at,
        RescheduleTaskOptions {
            retry_count: Some(retry_count),
            payload_json: None,
            result,
            runtime_owner_id: Some(state.runtime_owner_id.as_str()),
            release_backfill_run_id: Some(run_id),
        },
    )
    .await
}

pub(crate) async fn reschedule_task_with_payload_if_owned(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    payload: Value,
    result: Value,
) -> Result<bool> {
    reschedule_task_with_payload_inner(
        state,
        task_id,
        available_at,
        payload,
        result,
        Some(state.runtime_owner_id.as_str()),
    )
    .await
}

async fn reschedule_task_with_payload_inner(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    payload: Value,
    result: Value,
    runtime_owner_id: Option<&str>,
) -> Result<bool> {
    let payload_json = serde_json::to_string(&payload).context("serialize rescheduled payload")?;
    reschedule_task_inner(
        state,
        task_id,
        available_at,
        RescheduleTaskOptions {
            retry_count: None,
            payload_json: Some(payload_json),
            result,
            runtime_owner_id,
            release_backfill_run_id: None,
        },
    )
    .await
}

async fn reschedule_task_inner(
    state: &AppState,
    task_id: &str,
    available_at: DateTime<Utc>,
    options: RescheduleTaskOptions<'_>,
) -> Result<bool> {
    let RescheduleTaskOptions {
        retry_count,
        payload_json,
        result,
        runtime_owner_id,
        release_backfill_run_id,
    } = options;
    let now = Utc::now().to_rfc3339();
    let available_at = available_at.to_rfc3339();
    let (sqlite_write, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "job_task_reschedule",
            SqliteWritePriority::Foreground,
        )
        .await
        .context("begin task reschedule transaction")?;
    let updated = if let Some(payload_json) = payload_json.as_deref() {
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET status = ?, available_at = ?, payload_json = ?,
                started_at = NULL, runtime_owner_id = NULL, lease_heartbeat_at = NULL,
                cancel_requested = 0, updated_at = ?
            WHERE id = ?
              AND status = ?
              AND (? IS NULL OR runtime_owner_id = ?)
            "#,
        )
        .bind(STATUS_QUEUED)
        .bind(&available_at)
        .bind(payload_json)
        .bind(&now)
        .bind(task_id)
        .bind(STATUS_RUNNING)
        .bind(runtime_owner_id)
        .bind(runtime_owner_id)
        .execute(&mut *tx)
        .await
        .context("failed to reschedule task with payload")?
    } else if let Some(retry_count) = retry_count {
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET status = ?, available_at = ?, payload_json = json_set(payload_json, '$.retry_count', ?),
                started_at = NULL, runtime_owner_id = NULL, lease_heartbeat_at = NULL,
                cancel_requested = 0, updated_at = ?
            WHERE id = ?
              AND status = ?
              AND (? IS NULL OR runtime_owner_id = ?)
            "#,
        )
        .bind(STATUS_QUEUED)
        .bind(&available_at)
        .bind(i64::from(retry_count))
        .bind(&now)
        .bind(task_id)
        .bind(STATUS_RUNNING)
        .bind(runtime_owner_id)
        .bind(runtime_owner_id)
        .execute(&mut *tx)
        .await
        .context("failed to reschedule task")?
    } else {
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET status = ?, available_at = ?, started_at = NULL,
                runtime_owner_id = NULL, lease_heartbeat_at = NULL,
                cancel_requested = 0, updated_at = ?
            WHERE id = ?
              AND status = ?
              AND (? IS NULL OR runtime_owner_id = ?)
            "#,
        )
        .bind(STATUS_QUEUED)
        .bind(&available_at)
        .bind(&now)
        .bind(task_id)
        .bind(STATUS_RUNNING)
        .bind(runtime_owner_id)
        .bind(runtime_owner_id)
        .execute(&mut *tx)
        .await
        .context("failed to reschedule task")?
    };
    if updated.rows_affected() > 0 {
        if let Some(run_id) = release_backfill_run_id {
            reset_release_reading_backfill_run_in_transaction(
                tx.as_transaction_mut(),
                run_id,
                &now,
                runtime_owner_id.context("release backfill reschedule missing runtime owner")?,
                Some(task_id),
            )
            .await?;
        }
        sqlx::query("DELETE FROM webhook_push_user_operation_leases WHERE task_id = ?")
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .context("failed to release rescheduled webhook operation lease")?;
    }
    tx.commit()
        .await
        .context("commit task reschedule transaction")?;
    drop(sqlite_write);
    if updated.rows_affected() == 0 {
        return Ok(false);
    }
    TASK_CLAIM_ADMISSION.wake();
    append_task_event(
        state,
        task_id,
        "task.rescheduled",
        json!({
            "task_id": task_id,
            "status": STATUS_QUEUED,
            "available_at": available_at,
            "result": result,
        }),
    )
    .await?;
    Ok(true)
}

pub async fn retry_task(
    state: &AppState,
    task_id: &str,
    requested_by: String,
) -> Result<EnqueuedTask> {
    #[derive(Debug, sqlx::FromRow)]
    struct RetrySourceRow {
        task_type: String,
        payload_json: String,
        status: String,
    }

    let source = sqlx::query_as::<_, RetrySourceRow>(
        r#"
        SELECT task_type, payload_json, status
        FROM job_tasks
        WHERE id = ?
        LIMIT 1
        "#,
    )
    .bind(task_id)
    .fetch_optional(&state.pool)
    .await
    .context("failed to load retry source task")?
    .ok_or_else(|| anyhow!("task not found"))?;

    if source.status == STATUS_RUNNING || source.status == STATUS_QUEUED {
        return Err(anyhow!("only finished tasks can be retried"));
    }
    if source.task_type == TASK_WEBHOOK_PUSH_AUDIT {
        return Err(anyhow!("scheduled webhook audit tasks cannot be retried"));
    }

    let mut payload: Value =
        serde_json::from_str(&source.payload_json).context("invalid source payload")?;
    if source.task_type == TASK_RELEASE_READING_BACKFILL {
        let run_id = payload
            .get("run_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("release reading backfill retry missing run_id"))?;
        prepare_release_reading_backfill_manual_retry(state, run_id).await?;
    }
    if source.task_type == crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS
        && let Value::Object(object) = &mut payload
    {
        object.insert(
            "retry_source_task_id".to_owned(),
            Value::String(task_id.to_owned()),
        );
        object.insert(
            "retry_scope".to_owned(),
            Value::String("repo_release_watchers".to_owned()),
        );
        object.insert("trigger".to_owned(), Value::String("retry".to_owned()));
        object.remove("schedule_key");
    }
    let new_task = enqueue_task(
        state,
        NewTask {
            task_type: source.task_type,
            payload,
            source: "retry".to_owned(),
            requested_by: Some(requested_by),
            parent_task_id: Some(task_id.to_owned()),
        },
    )
    .await?;

    Ok(new_task)
}

async fn prepare_release_reading_backfill_manual_retry(
    state: &AppState,
    run_id: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_manual_retry",
            SqliteWritePriority::Foreground,
        )
        .await
        .context("begin release reading backfill manual retry")?;
    sqlx::query(
        "UPDATE release_reading_backfill_items SET status = 'pending', error_text = NULL, updated_at = ? WHERE run_id = ? AND status IN ('failed', 'waiting')",
    )
    .bind(&now)
    .bind(run_id)
    .execute(&mut *tx)
    .await
    .context("reset release reading backfill retry items")?;
    let updated = sqlx::query(
        r#"
        UPDATE release_reading_backfill_runs
        SET status = 'queued', error_text = NULL,
            failed = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'failed'),
            waiting = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'waiting'),
            lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ?
        WHERE id = ? AND status IN ('failed', 'paused')
        "#,
    )
    .bind(run_id)
    .bind(run_id)
    .bind(&now)
    .bind(run_id)
    .execute(&mut *tx)
    .await
    .context("queue release reading backfill manual retry")?;
    if updated.rows_affected() == 0 {
        tx.rollback().await.ok();
        return Err(anyhow!("release reading backfill is not retryable"));
    }
    tx.commit()
        .await
        .context("commit release reading backfill manual retry")?;
    Ok(())
}

async fn cancel_queued_release_reading_backfill(
    state: &AppState,
    task_id: &str,
    now: &str,
) -> Result<bool> {
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_cancel_queued",
            SqliteWritePriority::Foreground,
        )
        .await
        .context("begin queued release reading backfill cancellation")?;
    let Some(payload_json) = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM job_tasks WHERE id = ? AND task_type = ? AND status = ? LIMIT 1",
    )
    .bind(task_id)
    .bind(TASK_RELEASE_READING_BACKFILL)
    .bind(STATUS_QUEUED)
    .fetch_optional(&mut *tx)
    .await
    .context("load queued release reading backfill task")?
    else {
        tx.commit()
            .await
            .context("commit skipped queued release reading backfill cancellation")?;
        return Ok(false);
    };
    let run_id = serde_json::from_str::<Value>(&payload_json)
        .ok()
        .and_then(|payload| {
            payload
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let canceled = sqlx::query(
        r#"
        UPDATE job_tasks
        SET status = ?, cancel_requested = 1, finished_at = ?, updated_at = ?
        WHERE id = ? AND status = ? AND task_type = ?
        "#,
    )
    .bind(STATUS_CANCELED)
    .bind(now)
    .bind(now)
    .bind(task_id)
    .bind(STATUS_QUEUED)
    .bind(TASK_RELEASE_READING_BACKFILL)
    .execute(&mut *tx)
    .await
    .context("cancel queued release reading backfill task")?;
    if canceled.rows_affected() == 0 {
        tx.commit()
            .await
            .context("commit raced queued release reading backfill cancellation")?;
        return Ok(false);
    }
    if let Some(run_id) = run_id {
        sqlx::query(
            "UPDATE release_reading_backfill_runs SET status = 'paused', error_text = 'cancel_requested', lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status IN ('queued', 'waiting', 'paused')",
        )
        .bind(now)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .context("pause queued release reading backfill run")?;
    }
    tx.commit()
        .await
        .context("commit queued release reading backfill cancellation")?;
    Ok(true)
}

pub async fn cancel_task(state: &AppState, task_id: &str) -> Result<String> {
    let now = Utc::now().to_rfc3339();

    let requested_queued_webhook = state
        .sqlite_writer
        .write_foreground("job_task_cancel_queued_webhook", |_| async {
            sqlx::query(
                r#"
                    UPDATE job_tasks
                    SET cancel_requested = 1, updated_at = ?
                    WHERE id = ? AND status = ?
                      AND task_type IN (?, ?)
                    "#,
            )
            .bind(now.as_str())
            .bind(task_id)
            .bind(STATUS_QUEUED)
            .bind(TASK_WEBHOOK_PUSH_MANAGE)
            .bind(TASK_WEBHOOK_PUSH_AUDIT)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to request queued webhook cancellation")
        })
        .await?;

    if requested_queued_webhook.rows_affected() > 0 {
        append_task_event(
            state,
            task_id,
            "task.cancel_requested",
            json!({"task_id": task_id, "status": STATUS_QUEUED}),
        )
        .await?;
        return Ok(STATUS_QUEUED.to_owned());
    }

    if cancel_queued_release_reading_backfill(state, task_id, now.as_str()).await? {
        append_task_event(
            state,
            task_id,
            "task.canceled",
            json!({"task_id": task_id, "status": STATUS_CANCELED}),
        )
        .await?;
        return Ok(STATUS_CANCELED.to_owned());
    }

    let canceled_queued = state
        .sqlite_writer
        .write_foreground("job_task_cancel_queued", |_| async {
            sqlx::query(
                r#"
                    UPDATE job_tasks
                    SET status = ?, cancel_requested = 1, finished_at = ?, updated_at = ?
                    WHERE id = ? AND status = ?
                      AND task_type NOT IN (?, ?, ?)
                    "#,
            )
            .bind(STATUS_CANCELED)
            .bind(now.as_str())
            .bind(now.as_str())
            .bind(task_id)
            .bind(STATUS_QUEUED)
            .bind(TASK_WEBHOOK_PUSH_MANAGE)
            .bind(TASK_WEBHOOK_PUSH_AUDIT)
            .bind(TASK_RELEASE_READING_BACKFILL)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to cancel queued task")
        })
        .await?;

    if canceled_queued.rows_affected() > 0 {
        append_task_event(
            state,
            task_id,
            "task.canceled",
            json!({"task_id": task_id, "status": STATUS_CANCELED}),
        )
        .await?;
        return Ok(STATUS_CANCELED.to_owned());
    }

    let requested_running = state
        .sqlite_writer
        .write_foreground("job_task_cancel_running", |_| async {
            sqlx::query(
                r#"
                    UPDATE job_tasks
                    SET cancel_requested = 1, updated_at = ?
                    WHERE id = ? AND status = ?
                    "#,
            )
            .bind(now.as_str())
            .bind(task_id)
            .bind(STATUS_RUNNING)
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to request cancellation")
        })
        .await?;

    if requested_running.rows_affected() > 0 {
        append_task_event(
            state,
            task_id,
            "task.cancel_requested",
            json!({"task_id": task_id, "status": STATUS_RUNNING}),
        )
        .await?;
        return Ok(STATUS_RUNNING.to_owned());
    }

    let existing =
        sqlx::query_scalar::<_, String>(r#"SELECT status FROM job_tasks WHERE id = ? LIMIT 1"#)
            .bind(task_id)
            .fetch_optional(&state.pool)
            .await
            .context("failed to query task status")?;

    existing.ok_or_else(|| anyhow!("task not found"))
}

pub async fn append_task_event(
    state: &AppState,
    task_id: &str,
    event_type: &str,
    payload: Value,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let payload_json = serde_json::to_string(&payload).context("serialize task event payload")?;

    state
        .sqlite_writer
        .write_foreground("job_task_event_insert", |_| async {
            sqlx::query(
                r#"
                INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                VALUES (?, ?, ?, ?, ?)
                "#,
            )
            .bind(local_id::generate_local_id())
            .bind(task_id)
            .bind(event_type)
            .bind(payload_json.as_str())
            .bind(now.as_str())
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to insert task event")?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;

    Ok(())
}

pub fn task_sse_response(
    state: Arc<AppState>,
    task_id: String,
    last_event_id: Option<String>,
) -> Response {
    let events = stream! {
        let _metrics_guard = crate::metrics::SseGuard::new("/api/tasks/*/events");
        let mut last_event_seq = if let Some(last_event_id) = last_event_id.as_deref() {
            sqlx::query_scalar::<_, i64>(
                r#"
                SELECT rowid
                FROM job_task_events
                WHERE task_id = ? AND id = ?
                LIMIT 1
                "#,
            )
            .bind(&task_id)
            .bind(last_event_id)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or(0)
        } else {
            0
        };
        let mut terminal_event_missing_polls = 0_u8;
        loop {
            #[derive(Debug, sqlx::FromRow)]
            struct EventRow {
                seq: i64,
                id: String,
                event_type: String,
                payload_json: String,
            }

            let rows = sqlx::query_as::<_, EventRow>(
                r#"
                SELECT rowid AS seq, id, event_type, payload_json
                FROM job_task_events
                WHERE task_id = ? AND rowid > ?
                ORDER BY rowid ASC
                LIMIT 100
                "#,
            )
            .bind(&task_id)
            .bind(last_event_seq)
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();

            for row in rows {
                last_event_seq = row.seq;
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(row.id)
                        .event(row.event_type)
                        .data(row.payload_json),
                );
            }

            let status = sqlx::query_scalar::<_, String>(
                r#"SELECT status FROM job_tasks WHERE id = ? LIMIT 1"#,
            )
            .bind(&task_id)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();

            let Some(status) = status else {
                break;
            };
            if is_terminal_status(&status) {
                let terminal_event_exists = sqlx::query_scalar::<_, i64>(
                    r#"
                    SELECT 1
                    FROM job_task_events
                    WHERE task_id = ?
                      AND event_type IN ('task.completed', 'task.canceled', 'task.recovered_failed')
                    LIMIT 1
                    "#,
                )
                .bind(&task_id)
                .fetch_optional(&state.pool)
                .await
                .ok()
                .flatten()
                .is_some();
                if !terminal_event_exists {
                    terminal_event_missing_polls = terminal_event_missing_polls.saturating_add(1);
                    if terminal_event_missing_polls >= 50 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                // Allow one more quick poll to flush events committed alongside
                // the terminal event before closing the stream.
                tokio::time::sleep(Duration::from_millis(120)).await;
                loop {
                    let rows = sqlx::query_as::<_, EventRow>(
                        r#"
                        SELECT rowid AS seq, id, event_type, payload_json
                        FROM job_task_events
                        WHERE task_id = ? AND rowid > ?
                        ORDER BY rowid ASC
                        LIMIT 100
                        "#,
                    )
                    .bind(&task_id)
                    .bind(last_event_seq)
                    .fetch_all(&state.pool)
                    .await
                    .unwrap_or_default();

                    if rows.is_empty() {
                        break;
                    }
                    for row in rows {
                        last_event_seq = row.seq;
                        yield Ok::<Event, Infallible>(
                            Event::default()
                                .id(row.id)
                                .event(row.event_type)
                                .data(row.payload_json),
                        );
                    }
                }
                break;
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };

    Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(8))
                .text("keep-alive"),
        )
        .into_response()
}

#[derive(Debug, Serialize)]
struct AdminJobEventStreamItem {
    event_id: String,
    task_id: String,
    task_type: String,
    status: String,
    event_type: String,
    created_at: String,
}

#[derive(Debug, Serialize)]
struct AdminLlmCallEventStreamItem {
    event_id: String,
    call_id: String,
    status: String,
    source: String,
    requested_by: Option<String>,
    parent_task_id: Option<String>,
    event_type: String,
    created_at: String,
}

#[derive(Debug, Serialize)]
struct AdminLlmSchedulerEventStreamItem {
    event_id: String,
    max_concurrency: i64,
    available_slots: i64,
    waiting_calls: i64,
    in_flight_calls: i64,
    event_type: String,
    created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TranslationStreamCursor {
    updated_at: String,
    entity_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct AdminTranslationEventStreamItem {
    event_id: String,
    resource_type: String,
    resource_id: String,
    status: String,
    event_type: String,
    created_at: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct TranslationStreamCursorRow {
    id: String,
    updated_at: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct TranslationStreamRow {
    id: String,
    status: String,
    updated_at: String,
}

fn next_llm_scheduler_stream_event(
    last_max_concurrency: &mut i64,
    runtime_status: ai::LlmSchedulerRuntimeStatus,
    created_at: DateTime<Utc>,
) -> Option<AdminLlmSchedulerEventStreamItem> {
    if runtime_status.max_concurrency == *last_max_concurrency {
        return None;
    }
    *last_max_concurrency = runtime_status.max_concurrency;
    let created_at = created_at.to_rfc3339();
    Some(AdminLlmSchedulerEventStreamItem {
        event_id: format!(
            "{}:{}:{}:{}:{}",
            created_at,
            runtime_status.max_concurrency,
            runtime_status.available_slots,
            runtime_status.waiting_calls,
            runtime_status.in_flight_calls
        ),
        max_concurrency: runtime_status.max_concurrency,
        available_slots: runtime_status.available_slots,
        waiting_calls: runtime_status.waiting_calls,
        in_flight_calls: runtime_status.in_flight_calls,
        event_type: "llm.scheduler.updated".to_owned(),
        created_at,
    })
}

async fn load_translation_stream_cursor(
    pool: &sqlx::SqlitePool,
    table_name: &str,
) -> std::result::Result<TranslationStreamCursor, sqlx::Error> {
    let query = format!(
        "SELECT id, updated_at FROM {table_name} ORDER BY updated_at DESC, id DESC LIMIT 1"
    );
    let row = sqlx::query_as::<_, TranslationStreamCursorRow>(&query)
        .fetch_optional(pool)
        .await?;
    Ok(row
        .map(|value| TranslationStreamCursor {
            updated_at: value.updated_at,
            entity_id: value.id,
        })
        .unwrap_or_default())
}

async fn load_translation_stream_rows(
    pool: &sqlx::SqlitePool,
    table_name: &str,
    cursor: &TranslationStreamCursor,
) -> std::result::Result<Vec<TranslationStreamRow>, sqlx::Error> {
    let query = format!(
        "SELECT id, status, updated_at FROM {table_name} WHERE updated_at > ? OR (updated_at = ? AND id > ?) ORDER BY updated_at ASC, id ASC LIMIT 200"
    );
    sqlx::query_as::<_, TranslationStreamRow>(&query)
        .bind(cursor.updated_at.as_str())
        .bind(cursor.updated_at.as_str())
        .bind(cursor.entity_id.as_str())
        .fetch_all(pool)
        .await
}

pub fn admin_jobs_sse_response(state: Arc<AppState>) -> Response {
    let events = stream! {
        let _metrics_guard = crate::metrics::SseGuard::new("/api/admin/jobs/events");
        #[derive(Debug, sqlx::FromRow)]
        struct EventRow {
            seq: i64,
            id: String,
            task_id: String,
            task_type: String,
            status: String,
            event_type: String,
            created_at: String,
        }

        #[derive(Debug, sqlx::FromRow)]
        struct LlmEventRow {
            seq: i64,
            id: String,
            call_id: String,
            status: String,
            source: String,
            requested_by: Option<String>,
            parent_task_id: Option<String>,
            event_type: String,
            created_at: String,
        }

        let mut last_job_event_seq = sqlx::query_scalar::<_, i64>(
            r#"SELECT COALESCE(MAX(rowid), 0) FROM job_task_events"#,
        )
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
        let mut last_llm_event_seq = sqlx::query_scalar::<_, i64>(
            r#"SELECT COALESCE(MAX(rowid), 0) FROM llm_call_events"#,
        )
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
        let mut last_translation_request_cursor = load_translation_stream_cursor(
            &state.pool,
            "translation_requests",
        )
        .await
        .unwrap_or_default();
        let mut last_translation_batch_cursor = load_translation_stream_cursor(
            &state.pool,
            "translation_batches",
        )
        .await
        .unwrap_or_default();
        let mut last_llm_scheduler_max_concurrency = state.llm_scheduler.runtime_status().max_concurrency;
        let mut last_translation_worker_updated_at = HashMap::<String, String>::new();

        // Emit one lightweight frame immediately so proxies/browsers can
        // complete SSE handshake and update client connection state promptly.
        yield Ok::<Event, Infallible>(Event::default().comment("stream-ready"));

        loop {
            let job_rows = sqlx::query_as::<_, EventRow>(
                r#"
                SELECT
                  e.rowid AS seq,
                  e.id,
                  e.task_id,
                  t.task_type,
                  t.status,
                  e.event_type,
                  e.created_at
                FROM job_task_events e
                JOIN job_tasks t ON t.id = e.task_id
                WHERE e.rowid > ?
                ORDER BY e.rowid ASC
                LIMIT 200
                "#,
            )
            .bind(last_job_event_seq)
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();

            for row in job_rows {
                last_job_event_seq = row.seq;
                let payload = AdminJobEventStreamItem {
                    event_id: row.id.clone(),
                    task_id: row.task_id,
                    task_type: row.task_type,
                    status: row.status,
                    event_type: row.event_type,
                    created_at: row.created_at,
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("job-{}", row.id))
                        .event("job.event")
                        .data(data),
                );
            }

            let llm_rows = sqlx::query_as::<_, LlmEventRow>(
                r#"
                SELECT
                  rowid AS seq,
                  id,
                  call_id,
                  status,
                  source,
                  requested_by,
                  parent_task_id,
                  event_type,
                  created_at
                FROM llm_call_events
                WHERE rowid > ?
                ORDER BY rowid ASC
                LIMIT 200
                "#,
            )
            .bind(last_llm_event_seq)
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();

            for row in llm_rows {
                last_llm_event_seq = row.seq;
                let payload = AdminLlmCallEventStreamItem {
                    event_id: row.id.clone(),
                    call_id: row.call_id,
                    status: row.status,
                    source: row.source,
                    requested_by: row.requested_by,
                    parent_task_id: row.parent_task_id,
                    event_type: row.event_type,
                    created_at: row.created_at,
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("llm-{}", row.id))
                        .event("llm.call")
                        .data(data),
                );
            }

            if let Some(payload) = next_llm_scheduler_stream_event(
                &mut last_llm_scheduler_max_concurrency,
                state.llm_scheduler.runtime_status(),
                Utc::now(),
            ) {
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("llm-scheduler-{}", payload.event_id))
                        .event("llm.scheduler")
                        .data(data),
                );
            }

            let request_rows = load_translation_stream_rows(
                &state.pool,
                "translation_requests",
                &last_translation_request_cursor,
            )
            .await
            .unwrap_or_default();

            for row in request_rows {
                let event_id = format!("request:{}:{}", row.updated_at, row.id);
                last_translation_request_cursor = TranslationStreamCursor {
                    updated_at: row.updated_at.clone(),
                    entity_id: row.id.clone(),
                };
                let payload = AdminTranslationEventStreamItem {
                    event_id: event_id.clone(),
                    resource_type: "request".to_owned(),
                    resource_id: row.id,
                    status: row.status,
                    event_type: "translation.request.updated".to_owned(),
                    created_at: row.updated_at,
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("translation-{}", event_id))
                        .event("translation.event")
                        .data(data),
                );
            }

            let batch_rows = load_translation_stream_rows(
                &state.pool,
                "translation_batches",
                &last_translation_batch_cursor,
            )
            .await
            .unwrap_or_default();

            for row in batch_rows {
                let event_id = format!("batch:{}:{}", row.updated_at, row.id);
                last_translation_batch_cursor = TranslationStreamCursor {
                    updated_at: row.updated_at.clone(),
                    entity_id: row.id.clone(),
                };
                let payload = AdminTranslationEventStreamItem {
                    event_id: event_id.clone(),
                    resource_type: "batch".to_owned(),
                    resource_id: row.id,
                    status: row.status,
                    event_type: "translation.batch.updated".to_owned(),
                    created_at: row.updated_at,
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("translation-{}", event_id))
                        .event("translation.event")
                        .data(data),
                );
            }

            for worker in translations::translation_worker_runtime_statuses(state.as_ref()).await {
                let last_seen = last_translation_worker_updated_at
                    .get(worker.worker_id.as_str())
                    .cloned();
                if last_seen.as_deref() == Some(worker.updated_at.as_str()) {
                    continue;
                }
                last_translation_worker_updated_at
                    .insert(worker.worker_id.clone(), worker.updated_at.clone());

                let event_id = format!("worker:{}:{}", worker.updated_at, worker.worker_id);
                let payload = AdminTranslationEventStreamItem {
                    event_id: event_id.clone(),
                    resource_type: "worker".to_owned(),
                    resource_id: worker.worker_id,
                    status: worker.status,
                    event_type: "translation.worker.updated".to_owned(),
                    created_at: worker.updated_at,
                };
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                yield Ok::<Event, Infallible>(
                    Event::default()
                        .id(format!("translation-{}", event_id))
                        .event("translation.event")
                        .data(data),
                );
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };

    Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(8))
                .text("keep-alive"),
        )
        .into_response()
}

async fn claim_next_queued_task(state: &AppState) -> Result<Option<TaskRow>> {
    #[cfg(test)]
    let _test_claim_guard = TASK_CLAIM_TEST_SERIALIZER.lock().await;
    let mut admission = match TASK_CLAIM_ADMISSION.try_admit() {
        ClaimAdmissionResult::Admitted(guard) => guard,
        ClaimAdmissionResult::Coalesced => {
            tracing::debug!(event = "claim_coalesced", lane = "job_task_claim");
            return Ok(None);
        }
        ClaimAdmissionResult::CoolingDown => {
            tracing::debug!(
                event = "background_admission_denied",
                lane = "job_task_claim"
            );
            return Ok(None);
        }
    };
    tracing::debug!(event = "claim_admitted", lane = "job_task_claim");
    let has_queued = match has_queued_task(state).await {
        Ok(has_queued) => has_queued,
        Err(error) => {
            admission.fail();
            return Err(error);
        }
    };
    if !has_queued {
        admission.empty();
        tracing::debug!(event = "claim_probe_empty", lane = "job_task_claim");
        return Ok(None);
    }
    let result = claim_next_queued_task_admitted(state).await;
    match result.as_ref() {
        Ok(Some(_)) => admission.success(),
        Ok(None) => {
            admission.empty();
            tracing::debug!(event = "claim_probe_empty", lane = "job_task_claim");
        }
        Err(error) if is_sqlite_write_deadline_error(error.as_ref()) => {
            admission.fail();
            tracing::warn!(event = "writer_deadline", lane = "job_task_claim");
        }
        Err(error) if is_sqlite_background_admission_error(error.as_ref()) => {
            admission.fail();
            tracing::debug!(
                event = "background_admission_denied",
                lane = "job_task_claim"
            );
        }
        Err(_) => admission.fail(),
    }
    result
}

async fn has_queued_task(state: &AppState) -> Result<bool> {
    let exists = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT EXISTS(
            SELECT 1
            FROM job_tasks
            WHERE status = ?
              AND (available_at IS NULL OR available_at <= ?)
              AND (
                task_type NOT IN (?, ?)
                OR NOT EXISTS (
                    SELECT 1
                    FROM job_tasks running
                    WHERE running.task_type = job_tasks.task_type
                      AND running.status = ?
                )
              )
            LIMIT 1
        )
        "#,
    )
    .bind(STATUS_QUEUED)
    .bind(Utc::now().to_rfc3339())
    .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
    .bind(TASK_RETRY_RECENT_FAILURES)
    .bind(STATUS_RUNNING)
    .fetch_one(&state.pool)
    .await
    .context("probe queued task")?;
    Ok(exists != 0)
}

async fn claim_next_queued_task_admitted(state: &AppState) -> Result<Option<TaskRow>> {
    let (sqlite_write, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "job_task_claim")
        .await
        .context("begin task claim tx")?;

    let task_id = sqlx::query_scalar::<_, String>(
        r#"
        SELECT id
        FROM job_tasks
        WHERE status = ?
          AND (available_at IS NULL OR available_at <= ?)
          AND (
            task_type NOT IN (?, ?)
            OR NOT EXISTS (
              SELECT 1
              FROM job_tasks running
              WHERE running.task_type = job_tasks.task_type
                AND running.status = ?
            )
          )
        ORDER BY created_at ASC
        LIMIT 1
        "#,
    )
    .bind(STATUS_QUEUED)
    .bind(Utc::now().to_rfc3339())
    .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
    .bind(TASK_RETRY_RECENT_FAILURES)
    .bind(STATUS_RUNNING)
    .fetch_optional(&mut *tx)
    .await
    .context("select queued task")?;

    let Some(task_id) = task_id else {
        tx.commit().await.context("commit empty claim tx")?;
        return Ok(None);
    };

    let now = Utc::now().to_rfc3339();
    let updated = sqlx::query(
        r#"
        UPDATE job_tasks
        SET status = ?, started_at = ?, runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
        WHERE id = ? AND status = ?
        "#,
    )
    .bind(STATUS_RUNNING)
    .bind(now.as_str())
    .bind(state.runtime_owner_id.as_str())
    .bind(now.as_str())
    .bind(now.as_str())
    .bind(&task_id)
    .bind(STATUS_QUEUED)
    .execute(&mut *tx)
    .await
    .context("update queued task to running")?;

    if updated.rows_affected() == 0 {
        tx.commit().await.context("commit failed claim tx")?;
        return Ok(None);
    }

    let task = sqlx::query_as::<_, TaskRow>(
        r#"
        SELECT id, task_type, source, requested_by, payload_json, cancel_requested
        FROM job_tasks
        WHERE id = ?
        LIMIT 1
        "#,
    )
    .bind(&task_id)
    .fetch_one(&mut *tx)
    .await
    .context("reload claimed task")?;

    let running_event_payload = serde_json::to_string(&json!({
        "task_id": task.id,
        "status": STATUS_RUNNING,
    }))
    .context("serialize task running event payload")?;
    sqlx::query(
        r#"
        INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
        VALUES (?, ?, ?, ?, ?)
        "#,
    )
    .bind(local_id::generate_local_id())
    .bind(&task.id)
    .bind("task.running")
    .bind(running_event_payload)
    .bind(now.as_str())
    .execute(&mut *tx)
    .await
    .context("insert task running event")?;

    tx.commit().await.context("commit claim tx")?;
    drop(sqlite_write);

    Ok(Some(task))
}

async fn process_task(state: Arc<AppState>, task: TaskRow) -> Result<()> {
    let canceled_backfill_payload =
        if task.cancel_requested != 0 && task.task_type == TASK_RELEASE_READING_BACKFILL {
            if let Ok(payload) = serde_json::from_str::<Value>(&task.payload_json) {
                pause_release_reading_backfill_for_task(state.as_ref(), &task.id, &payload).await?;
                Some(payload)
            } else {
                None
            }
        } else {
            None
        };
    if task.cancel_requested != 0 {
        if is_webhook_push_task_type(task.task_type.as_str()) {
            let _ = reschedule_task_if_owned(
                state.as_ref(),
                &task.id,
                Utc::now(),
                json!({"reason": "cancel_requested", "task_type": task.task_type}),
            )
            .await?;
            return Ok(());
        }
        if !finalize_task_if_owned(
            state.as_ref(),
            &task.id,
            STATUS_CANCELED,
            None,
            None,
            state.runtime_owner_id.as_str(),
        )
        .await?
        {
            return Ok(());
        }
        append_task_event(
            state.as_ref(),
            &task.id,
            "task.completed",
            json!({"task_id": task.id, "status": STATUS_CANCELED}),
        )
        .await?;
        if let Some(payload) = canceled_backfill_payload.as_ref() {
            enqueue_release_reading_backfill_follow_up_if_queued(state.as_ref(), payload).await?;
        }
        return Ok(());
    }

    let payload: Value = serde_json::from_str(&task.payload_json)
        .with_context(|| format!("invalid payload json for task {}", task.id))?;

    let context = ai::LlmCallContext {
        source: format!("job.{}", task.source),
        requested_by: task.requested_by.clone(),
        parent_task_id: Some(task.id.clone()),
        parent_task_type: Some(task.task_type.clone()),
        parent_translation_batch_id: None,
        parent_brief_id: None,
    };
    let heartbeat = spawn_task_lease_heartbeat(state.clone(), task.id.clone());
    let result = ai::with_llm_call_context(
        context,
        crate::metrics::observe_worker(
            "jobs",
            "attempt",
            execute_task(state.as_ref(), &task.id, &task.task_type, &payload),
        ),
    )
    .await;

    if is_task_cancel_requested(state.as_ref(), &task.id)
        .await
        .unwrap_or(false)
    {
        if is_webhook_push_task_type(task.task_type.as_str()) {
            let rescheduled = reschedule_task_if_owned(
                state.as_ref(),
                &task.id,
                Utc::now(),
                json!({"reason": "cancel_requested", "task_type": task.task_type}),
            )
            .await;
            heartbeat.stop().await;
            let _ = rescheduled?;
            return Ok(());
        }
        let finalized = finalize_task_if_owned(
            state.as_ref(),
            &task.id,
            STATUS_CANCELED,
            None,
            None,
            state.runtime_owner_id.as_str(),
        )
        .await;
        heartbeat.stop().await;
        let finalized = finalized?;
        if !finalized {
            return Ok(());
        }
        append_task_event(
            state.as_ref(),
            &task.id,
            "task.completed",
            json!({"task_id": task.id, "status": STATUS_CANCELED}),
        )
        .await?;
        if task.task_type == TASK_RELEASE_READING_BACKFILL {
            enqueue_release_reading_backfill_follow_up_if_queued(state.as_ref(), &payload).await?;
        }
        return Ok(());
    }

    match result {
        Ok(result_json) => {
            let finalized = finalize_task_if_owned(
                state.as_ref(),
                &task.id,
                STATUS_SUCCEEDED,
                Some(result_json),
                None,
                state.runtime_owner_id.as_str(),
            )
            .await;
            heartbeat.stop().await;
            let finalized = finalized?;
            if !finalized {
                return Ok(());
            }
            append_task_event(
                state.as_ref(),
                &task.id,
                "task.completed",
                json!({"task_id": task.id, "status": STATUS_SUCCEEDED}),
            )
            .await?;
            if task.task_type == TASK_RELEASE_READING_BACKFILL {
                enqueue_release_reading_backfill_follow_up_if_queued(state.as_ref(), &payload)
                    .await?;
            }
            if task.task_type == TASK_WEBHOOK_PUSH_MANAGE
                && let Some(user_id) = payload.get("user_id").and_then(Value::as_str)
                && let Err(error) =
                    webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), user_id).await
            {
                tracing::warn!(
                    task_id = task.id,
                    user_id,
                    ?error,
                    "completed webhook task left a pending reconcile demand"
                );
            }
        }
        Err(err) => {
            if let Some(failure) = err.downcast_ref::<SyncAllSocialBusinessFailure>() {
                let finalized = finalize_sync_all_social_failure(
                    state.as_ref(),
                    &task.id,
                    failure,
                    state.runtime_owner_id.as_str(),
                )
                .await;
                heartbeat.stop().await;
                let finalized = finalized?;
                if !finalized {
                    return Ok(());
                }
                return Ok(());
            }

            if is_sqlite_write_deadline_error(err.as_ref())
                || is_sqlite_background_admission_error(err.as_ref())
            {
                heartbeat.stop().await;
                defer_task_after_sqlite_write_backpressure(state.as_ref(), &task, &payload).await?;
                return Ok(());
            }

            if task.task_type == TASK_RELEASE_EVIDENCE
                && let Some(failure) = err.downcast_ref::<ReleaseEvidenceFailure>()
                && failure.retryable
            {
                let retry_count = payload
                    .get("retry_count")
                    .and_then(Value::as_u64)
                    .and_then(|value| u8::try_from(value).ok())
                    .unwrap_or(0);
                if i64::from(retry_count) + 1 < RELEASE_EVIDENCE_MAX_ATTEMPTS {
                    let available_at =
                        Utc::now() + release_evidence_retry_delay(i64::from(retry_count) + 1);
                    heartbeat.stop().await;
                    let _ = reschedule_task_with_retry_count_if_owned(
                        state.as_ref(),
                        &task.id,
                        available_at,
                        retry_count.saturating_add(1),
                        json!({
                            "reason": "release_evidence_retry",
                            "error_code": failure.code.clone(),
                        }),
                    )
                    .await?;
                    return Ok(());
                }
            }

            let message = err.to_string();
            if task.task_type == TASK_RELEASE_READING_BACKFILL
                && let Some(run_id) = payload.get("run_id").and_then(Value::as_str)
                && let Err(cleanup_error) = finish_release_reading_backfill(
                    state.as_ref(),
                    &task.id,
                    run_id,
                    "failed",
                    Some("worker_error"),
                )
                .await
            {
                tracing::error!(
                    task_id = task.id,
                    run_id,
                    ?cleanup_error,
                    "failed to release release-reading backfill lease after worker error"
                );
            }
            let finalized = finalize_task_if_owned(
                state.as_ref(),
                &task.id,
                STATUS_FAILED,
                None,
                Some(message.clone()),
                state.runtime_owner_id.as_str(),
            )
            .await;
            heartbeat.stop().await;
            let finalized = finalized?;
            if !finalized {
                return Ok(());
            }
            append_task_event(
                state.as_ref(),
                &task.id,
                "task.completed",
                json!({"task_id": task.id, "status": STATUS_FAILED, "error": message}),
            )
            .await?;
            if task.task_type == TASK_RELEASE_READING_BACKFILL {
                enqueue_release_reading_backfill_follow_up_if_queued(state.as_ref(), &payload)
                    .await?;
            }
            if task.task_type == TASK_WEBHOOK_PUSH_MANAGE
                && let Some(user_id) = payload.get("user_id").and_then(Value::as_str)
                && let Err(error) =
                    webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), user_id).await
            {
                tracing::warn!(
                    task_id = task.id,
                    user_id,
                    ?error,
                    "failed webhook task left a pending reconcile demand"
                );
            }
        }
    }

    Ok(())
}

#[derive(Debug)]
struct SyncAllSocialBusinessFailure {
    result: Value,
    message: String,
    error_kind: &'static str,
    severity: &'static str,
    recoverable: bool,
    retryable: bool,
    retry_after: Option<&'static str>,
}

impl std::fmt::Display for SyncAllSocialBusinessFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for SyncAllSocialBusinessFailure {}

async fn finalize_sync_all_social_failure(
    state: &AppState,
    task_id: &str,
    failure: &SyncAllSocialBusinessFailure,
    runtime_owner_id: &str,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let result_json = serde_json::to_string(&failure.result).context("serialize task result")?;
    let completion_payload = serde_json::to_string(&json!({
        "task_id": task_id,
        "status": STATUS_FAILED,
        "error": failure.message,
        "error_kind": failure.error_kind,
        "severity": failure.severity,
        "recoverable": failure.recoverable,
        "retryable": failure.retryable,
        "retry_after": failure.retry_after,
    }))
    .context("serialize sync_all failure completion event")?;
    let (sqlite_write, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "job_task_finalize_sync_all_social_failure",
            SqliteWritePriority::Foreground,
        )
        .await
        .context("begin sync_all social failure finalization tx")?;
    let updated = sqlx::query(
        r#"
        UPDATE job_tasks
        SET status = ?,
            result_json = ?,
            error_message = ?,
            finished_at = ?,
            runtime_owner_id = NULL,
            lease_heartbeat_at = NULL,
            updated_at = ?
        WHERE id = ?
          AND status = ?
          AND runtime_owner_id = ?
        "#,
    )
    .bind(STATUS_FAILED)
    .bind(result_json.as_str())
    .bind(failure.message.as_str())
    .bind(now.as_str())
    .bind(now.as_str())
    .bind(task_id)
    .bind(STATUS_RUNNING)
    .bind(runtime_owner_id)
    .execute(&mut *tx)
    .await
    .context("finalize sync_all social failure task")?;
    if updated.rows_affected() == 0 {
        tx.commit()
            .await
            .context("commit unchanged sync_all social failure tx")?;
        drop(sqlite_write);
        return Ok(false);
    }

    sqlx::query(
        r#"
        INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
        VALUES (?, ?, ?, ?, ?)
        "#,
    )
    .bind(local_id::generate_local_id())
    .bind(task_id)
    .bind("task.completed")
    .bind(completion_payload.as_str())
    .bind(now.as_str())
    .execute(&mut *tx)
    .await
    .context("insert sync_all social failure completion event")?;
    tx.commit()
        .await
        .context("commit sync_all social failure finalization tx")?;
    drop(sqlite_write);
    TASK_CLAIM_ADMISSION.wake();
    Ok(true)
}

async fn defer_task_after_sqlite_write_backpressure(
    state: &AppState,
    task: &TaskRow,
    payload: &Value,
) -> Result<bool> {
    let previous_retry_count = payload
        .get("retry_count")
        .and_then(Value::as_u64)
        .map(|value| value.min(u64::from(u8::MAX)) as u8)
        .unwrap_or(0);
    let retry_count = previous_retry_count.saturating_add(1);
    let available_at = Utc::now() + chrono::Duration::seconds(15);
    let rescheduled = if task.task_type == TASK_RELEASE_READING_BACKFILL {
        if let Some(run_id) = payload.get("run_id").and_then(Value::as_str) {
            // The task requeue and run-lease release share one writer
            // transaction. A queued task can therefore never observe the
            // old run lease after a backpressure recovery.
            reschedule_release_reading_backfill_with_retry_count_if_owned(
                state,
                &task.id,
                available_at,
                retry_count,
                run_id,
                json!({
                    "reason": "sqlite_write_backpressure",
                    "retry_count": retry_count,
                }),
            )
            .await?
        } else {
            reschedule_task_with_retry_count_if_owned(
                state,
                &task.id,
                available_at,
                retry_count,
                json!({
                    "reason": "sqlite_write_backpressure",
                    "retry_count": retry_count,
                }),
            )
            .await?
        }
    } else {
        reschedule_task_with_retry_count_if_owned(
            state,
            &task.id,
            available_at,
            retry_count,
            json!({
                "reason": "sqlite_write_backpressure",
                "retry_count": retry_count,
            }),
        )
        .await?
    };
    if rescheduled {
        tracing::warn!(
            task_id = task.id,
            task_type = task.task_type,
            retry_count,
            available_at = %available_at.to_rfc3339(),
            "background task deferred after sqlite write backpressure"
        );
    }
    Ok(rescheduled)
}

async fn reset_release_reading_backfill_run_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: &str,
    now: &str,
    lease_owner: &str,
    lease_task_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE release_reading_backfill_runs SET status = 'queued', lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND lease_owner = ? AND (? IS NULL OR lease_task_id = ?)",
    )
    .bind(now)
    .bind(run_id)
    .bind(lease_owner)
    .bind(lease_task_id)
    .bind(lease_task_id)
    .execute(&mut **tx)
    .await
    .context("requeue release reading backfill after sqlite backpressure")?;
    Ok(())
}

#[cfg(test)]
async fn reset_release_reading_backfill_run_after_backpressure(
    state: &AppState,
    payload: &Value,
) -> Result<()> {
    let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
        return Ok(());
    };
    let now = Utc::now().to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_requeue_backpressure",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release reading backfill backpressure recovery")?;
    reset_release_reading_backfill_run_in_transaction(
        tx.as_transaction_mut(),
        run_id,
        &now,
        state.runtime_owner_id.as_str(),
        payload.get("task_id").and_then(Value::as_str),
    )
    .await?;
    tx.commit()
        .await
        .context("commit release reading backfill backpressure recovery")?;
    Ok(())
}

async fn execute_task(
    state: &AppState,
    task_id: &str,
    task_type: &str,
    payload: &Value,
) -> Result<Value> {
    if task_type != TASK_RELEASE_EVIDENCE
        && let Some(user_id) = payload.get("user_id").and_then(Value::as_str)
        && !user_is_background_eligible(state, user_id).await?
    {
        return Ok(json!({
            "skipped": true,
            "skip_reason": "account_inactive",
            "user_id": user_id,
        }));
    }
    match task_type {
        crate::postgres_tasks::TASK_SYNC_STARRED => {
            let user_id = payload_local_id(payload, "user_id")?;
            let res = sync::sync_starred_delta_for_user(state, user_id.as_str()).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_SYNC_STARRED_DELTA => {
            let user_id = payload_local_id(payload, "user_id")?;
            let github_connection_id = payload
                .get("github_connection_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("star delta task missing github_connection_id"))?;
            let res =
                sync::sync_starred_delta(state, user_id.as_str(), github_connection_id).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_SYNC_STARRED_RECONCILE => {
            let epoch_id = payload
                .get("epoch_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("star reconcile task missing epoch_id"))?;
            let res = sync::sync_starred_reconciliation_slice(state, epoch_id).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        crate::postgres_tasks::TASK_SYNC_RELEASES => {
            let user_id = payload_local_id(payload, "user_id")?;
            let res = sync::sync_releases(state, user_id.as_str()).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_SYNC_ACCESS_REFRESH => {
            let user_id = payload_local_id(payload, "user_id")?;
            let res = if payload
                .get("dashboard_adaptive_release_freshness")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                sync::sync_access_refresh_with_dashboard_freshness(state, task_id, user_id.as_str())
                    .await?
            } else {
                sync::sync_access_refresh(state, task_id, user_id.as_str()).await?
            };
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS => {
            let user_id = payload_local_id(payload, "user_id")?;
            let res = sync::sync_notifications(state, user_id.as_str()).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_SYNC_ALL => {
            let user_id = payload_local_id(payload, "user_id")?;
            execute_sync_all_task_with(
                state,
                task_id,
                user_id.as_str(),
                |state, user_id| Box::pin(sync::sync_starred(state, user_id)),
                |state, user_id| Box::pin(sync::sync_releases(state, user_id)),
                |state, user_id| Box::pin(sync::sync_social_activity(state, user_id)),
                |state, user_id| Box::pin(sync::sync_notifications(state, user_id)),
            )
            .await
        }
        crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS => {
            let res = sync::sync_subscriptions(state, task_id, payload).await?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_BRIEF_GENERATE => {
            let user_id = payload_local_id(payload, "user_id")?;
            let preferences = briefs::load_daily_brief_preferences(state, user_id.as_str()).await?;
            let key_date = payload_date(payload, "key_date")?
                .unwrap_or(briefs::key_date_for_now(&preferences, Utc::now())?);
            let window = briefs::compute_daily_window_for_key_date(&preferences, key_date)?;
            if !briefs::daily_brief_window_is_closed(&window, Utc::now()) {
                return Err(anyhow!("daily brief window open"));
            }
            let snapshot =
                ai::generate_daily_brief_snapshot_for_key_date(state, user_id.as_str(), key_date)
                    .await?;
            Ok(json!({
                "brief_id": snapshot.id,
                "content_length": snapshot.content_markdown.chars().count(),
                "date": snapshot.date,
                "window_start_utc": snapshot.window_start,
                "window_end_utc": snapshot.window_end,
                "effective_time_zone": snapshot.effective_time_zone,
                "effective_local_boundary": snapshot.effective_local_boundary,
                "scheduled_local_time": briefs::format_daily_brief_local_time(preferences.local_time),
                "release_count": snapshot.release_ids.len(),
            }))
        }
        TASK_BRIEF_DAILY_SLOT => execute_daily_slot_task(state, task_id, payload).await,
        TASK_BRIEF_HISTORY_RECOMPUTE => execute_brief_history_recompute_task(state, task_id).await,
        TASK_BRIEF_REFRESH_CONTENT => execute_brief_refresh_content_task(state, task_id).await,
        TASK_RELEASE_READING_BACKFILL => {
            execute_release_reading_backfill_task(state, task_id, payload).await
        }
        TASK_RELEASE_EVIDENCE => execute_release_evidence_task(state, task_id, payload).await,
        TASK_RETRY_RECENT_FAILURES => {
            execute_recent_failures_retry_task(state, task_id, payload).await
        }
        TASK_WEBHOOK_PUSH_MANAGE => {
            webhook_push::execute_manage_task(state, task_id, payload).await
        }
        TASK_WEBHOOK_PUSH_AUDIT => webhook_push::execute_audit_task(state, task_id, payload).await,
        TASK_TRANSLATE_RELEASE => {
            let user_id = payload_local_id(payload, "user_id")?;
            let release_id = payload_string(payload, "release_id")?;
            let res = api::translate_release_for_user(state, user_id.as_str(), &release_id)
                .await
                .map_err(|err| anyhow!("translate_release failed: {}", err.code()))?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_TRANSLATE_RELEASE_BATCH => {
            let user_id = payload_local_id(payload, "user_id")?;
            let release_ids = payload_i64_array(payload, "release_ids")?;
            let res = api::translate_releases_batch_for_user(state, user_id.as_str(), &release_ids)
                .await
                .map_err(|err| anyhow!("translate_releases_batch failed: {}", err.code()))?;
            Ok(translate_batch_task_result_json(res.items))
        }
        TASK_SUMMARIZE_RELEASE_SMART_BATCH => {
            let user_id = payload_local_id(payload, "user_id")?;
            let release_ids = payload_i64_array(payload, "release_ids")?;
            if content_processing::current_mode(&state.pool)
                .await
                .map_err(|err| anyhow!("load content processing mode failed: {err}"))?
                == content_processing::ContentProcessingMode::Global
            {
                let res = api::summarize_releases_smart_batch_for_user(
                    state,
                    user_id.as_str(),
                    &release_ids,
                )
                .await
                .map_err(|err| anyhow!("global smart preheat failed: {}", err.code()))?;
                return Ok(translate_batch_task_result_json(res.items));
            }
            let request_ids = translations::enqueue_release_smart_translation_requests(
                state,
                user_id.as_str(),
                &release_ids,
            )
            .await
            .map_err(|err| anyhow!("enqueue release smart translation failed: {}", err.code()))?;
            Ok(json!({"queued": true, "request_ids": request_ids}))
        }
        TASK_TRANSLATE_RELEASE_DETAIL => {
            let user_id = payload_local_id(payload, "user_id")?;
            let release_id = payload_string(payload, "release_id")?;
            let res = api::translate_release_detail_for_user(state, user_id.as_str(), &release_id)
                .await
                .map_err(|err| anyhow!("translate_release_detail failed: {}", err.code()))?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        TASK_TRANSLATE_NOTIFICATION => {
            let user_id = payload_local_id(payload, "user_id")?;
            let thread_id = payload_string(payload, "thread_id")?;
            let res = api::translate_notification_for_user(state, user_id, &thread_id)
                .await
                .map_err(|err| anyhow!("translate_notification failed: {}", err.code()))?;
            Ok(serde_json::to_value(res).unwrap_or_else(|_| json!({"ok": true})))
        }
        _ => Err(anyhow!("unsupported task_type: {task_type}")),
    }
}

async fn user_is_background_eligible(state: &AppState, user_id: &str) -> Result<bool> {
    let eligible = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM users WHERE id = ? AND is_disabled = 0 AND paused_at IS NULL",
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await
    .context("check user background eligibility")?;
    Ok(eligible != 0)
}

type TaskStepFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

fn sync_all_social_failure_kind(failure: &sync::SocialSyncFailure) -> &'static str {
    if failure.sqlite_backpressure {
        "sqlite_write_backpressure"
    } else if failure.source_degraded {
        "social_source_degraded"
    } else {
        "social_sync_failed"
    }
}

fn sync_all_social_failure_metadata(
    failure: &sync::SocialSyncFailure,
) -> (&'static str, bool, &'static str, Option<&'static str>) {
    sync::social_sync_failure_metadata(failure.sqlite_backpressure, failure.source_degraded)
}

async fn execute_sync_all_task_with<SyncStarred, SyncReleases, SyncSocial, SyncNotifications>(
    state: &AppState,
    task_id: &str,
    user_id: &str,
    sync_starred: SyncStarred,
    sync_releases: SyncReleases,
    sync_social: SyncSocial,
    sync_notifications: SyncNotifications,
) -> Result<Value>
where
    SyncStarred: for<'a> Fn(&'a AppState, &'a str) -> TaskStepFuture<'a, sync::SyncStarredResult>,
    SyncReleases: for<'a> Fn(&'a AppState, &'a str) -> TaskStepFuture<'a, sync::SyncReleasesResult>,
    SyncSocial:
        for<'a> Fn(&'a AppState, &'a str) -> TaskStepFuture<'a, sync::SyncSocialActivityResult>,
    SyncNotifications:
        for<'a> Fn(&'a AppState, &'a str) -> TaskStepFuture<'a, sync::SyncNotificationsResult>,
{
    let starred = sync_starred(state, user_id).await?;
    if is_task_cancel_requested(state, task_id)
        .await
        .unwrap_or(false)
    {
        return Ok(json!({"canceled": true}));
    }

    let releases = sync_releases(state, user_id).await?;
    if is_task_cancel_requested(state, task_id)
        .await
        .unwrap_or(false)
    {
        return Ok(json!({"canceled": true}));
    }

    let (social, social_failure) = match sync_social(state, user_id).await {
        Ok(result) => {
            if let Some(failure) = sync::social_sync_failure_from_result(&result) {
                tracing::warn!(
                    user_id,
                    error_kind = sync_all_social_failure_kind(&failure),
                    error = %failure.message,
                    "task sync_all: social activity sync completed with upstream source errors"
                );
                (result, Some(failure))
            } else {
                (result, None)
            }
        }
        Err(err) => {
            let failure = sync::social_sync_failure_from_error(&err);
            tracing::warn!(
                ?err,
                user_id,
                error_kind = sync_all_social_failure_kind(&failure),
                "task sync_all: social activity sync failed, continuing with notifications"
            );
            let social = sync::social_activity_result_from_error(&err);
            (social, Some(failure))
        }
    };
    if is_task_cancel_requested(state, task_id)
        .await
        .unwrap_or(false)
    {
        return Ok(json!({"canceled": true}));
    }

    let notifications = sync_notifications(state, user_id).await?;
    let mut result = json!({
        "starred": starred,
        "releases": releases,
        "social": social,
        "notifications": notifications,
    });
    if let Some(failure) = social_failure {
        result["social_error"] = Value::String(failure.message.clone());
        let error_kind = sync_all_social_failure_kind(&failure);
        let (severity, recoverable, _, retry_after) = sync_all_social_failure_metadata(&failure);
        return Err(anyhow::Error::new(SyncAllSocialBusinessFailure {
            result,
            message: failure.message,
            error_kind,
            severity,
            recoverable,
            retryable: recoverable,
            retry_after,
        }));
    }
    Ok(result)
}

async fn execute_daily_slot_task(
    state: &AppState,
    task_id: &str,
    payload: &Value,
) -> Result<Value> {
    let hour_utc = payload_i64(payload, "hour_utc")?;
    let task_created_at = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT created_at
        FROM job_tasks
        WHERE id = ?
        LIMIT 1
        "#,
    )
    .bind(task_id)
    .fetch_one(&state.pool)
    .await
    .context("failed to load daily slot task metadata")?;
    let now_utc = Utc::now();
    let slot_reference_utc =
        payload_slot_reference_utc(payload, task_created_at.as_deref(), now_utc);
    let target_hour_key = slot_reference_utc.format("%Y-%m-%dT%H").to_string();
    let due_users =
        load_due_daily_slot_users(state, payload, slot_reference_utc, target_hour_key.as_str())
            .await?;

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "collect",
            "hour_utc": hour_utc,
            "hour_key": target_hour_key,
            "total_users": due_users.len(),
        }),
    )
    .await?;

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut canceled = false;

    for (index, user) in due_users.iter().enumerate() {
        if is_task_cancel_requested(state, task_id)
            .await
            .unwrap_or(false)
        {
            canceled = true;
            break;
        }

        if !user_is_background_eligible(state, user.user_id.as_str()).await? {
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "skip",
                    "index": index + 1,
                    "total": due_users.len(),
                    "user_id": user.user_id,
                    "skip_reason": "account_inactive",
                }),
            )
            .await?;
            continue;
        }

        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "generate",
                "index": index + 1,
                "total": due_users.len(),
                "user_id": user.user_id,
                "last_active_at": user.last_active_at,
                "key_date": user.window.key_date,
                "local_boundary": user.window.effective_local_boundary,
                "scheduled_local_time": briefs::format_daily_brief_local_time(user.preferences.local_time),
                "time_zone": user.preferences.time_zone,
                "window_start_utc": user.window.start_utc.to_rfc3339(),
                "window_end_utc": user.window.end_utc.to_rfc3339(),
            }),
        )
        .await?;

        match ai::generate_daily_brief_snapshot_for_window(
            state,
            user.user_id.as_str(),
            &user.window,
            "scheduled",
        )
        .await
        {
            Ok(snapshot) => {
                succeeded += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "user_succeeded",
                        "user_id": user.user_id,
                        "key_date": user.window.key_date,
                        "brief_id": snapshot.id,
                        "content_length": snapshot.content_markdown.chars().count(),
                        "local_boundary": snapshot.effective_local_boundary,
                        "scheduled_local_time": briefs::format_daily_brief_local_time(user.preferences.local_time),
                        "time_zone": snapshot.effective_time_zone,
                        "window_start_utc": snapshot.window_start,
                        "window_end_utc": snapshot.window_end,
                        "release_count": snapshot.release_ids.len(),
                    }),
                )
                .await?;
            }
            Err(err) => {
                failed += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "user_failed",
                        "user_id": user.user_id,
                        "key_date": user.window.key_date,
                        "local_boundary": user.window.effective_local_boundary,
                        "scheduled_local_time": briefs::format_daily_brief_local_time(user.preferences.local_time),
                        "time_zone": user.preferences.time_zone,
                        "error": err.to_string(),
                    }),
                )
                .await?;
            }
        }
    }

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "summary",
            "total": due_users.len(),
            "succeeded": succeeded,
            "failed": failed,
            "canceled": canceled,
        }),
    )
    .await?;

    if canceled {
        return Ok(json!({
            "hour_utc": hour_utc,
            "total": due_users.len(),
            "succeeded": succeeded,
            "failed": failed,
            "canceled": true,
        }));
    }

    if failed > 0 && succeeded == 0 {
        return Err(anyhow!(
            "daily slot {hour_utc:02} failed for all users (failed={failed}, total={})",
            due_users.len()
        ));
    }

    Ok(json!({
        "hour_utc": hour_utc,
        "total": due_users.len(),
        "succeeded": succeeded,
        "failed": failed,
    }))
}

async fn collect_due_daily_slot_user_snapshots(
    state: &AppState,
    slot_reference_utc: DateTime<Utc>,
    target_hour_key: &str,
) -> Result<Vec<DailySlotUserSnapshot>> {
    let schedule_local_time = briefs::load_effective_daily_brief_local_time(state).await?;
    let users = sqlx::query_as::<_, DailySlotUserRow>(
        r#"
        SELECT
          id,
          daily_brief_time_zone,
          last_active_at
        FROM users
        WHERE is_disabled = 0
          AND paused_at IS NULL
        ORDER BY
          CASE WHEN last_active_at IS NULL THEN 1 ELSE 0 END ASC,
          last_active_at DESC,
          id ASC
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .context("failed to query users for daily slot")?;

    let mut due_users = Vec::new();
    for row in users {
        let preferences = briefs::DailyBriefPreferences {
            local_time: schedule_local_time,
            time_zone: briefs::resolve_daily_brief_time_zone(
                briefs::default_daily_brief_time_zone(&state.config),
                row.daily_brief_time_zone.as_deref(),
            ),
        };
        let reference_local =
            briefs::convert_daily_brief_utc_to_local(&preferences.time_zone, slot_reference_utc)
                .with_context(|| format!("failed to convert slot reference for user {}", row.id))?;
        let scheduled_local = briefs::resolve_daily_brief_local_datetime(
            &preferences.time_zone,
            NaiveDateTime::new(reference_local.date_naive(), preferences.local_time),
        )
        .with_context(|| format!("failed to compute scheduled local time for user {}", row.id))?;
        if scheduled_local
            .with_timezone(&Utc)
            .format("%Y-%m-%dT%H")
            .to_string()
            != target_hour_key
        {
            continue;
        }
        let key_date = scheduled_local.date_naive() - chrono::Duration::days(1);
        let window = briefs::compute_daily_window_for_key_date(&preferences, key_date)
            .with_context(|| format!("failed to compute natural-day window for user {}", row.id))?;
        due_users.push(DailySlotUserSnapshot {
            user_id: row.id,
            last_active_at: row.last_active_at,
            key_date: window.key_date.to_string(),
            local_boundary: briefs::format_daily_brief_local_time(preferences.local_time),
            scheduled_local_time: Some(briefs::format_daily_brief_local_time(
                preferences.local_time,
            )),
            effective_local_boundary: Some(window.effective_local_boundary.clone()),
            time_zone: preferences.time_zone,
            window_start_utc: window.start_utc.to_rfc3339(),
            window_end_utc: window.end_utc.to_rfc3339(),
        });
    }

    Ok(due_users)
}

async fn load_due_daily_slot_users(
    state: &AppState,
    payload: &Value,
    slot_reference_utc: DateTime<Utc>,
    target_hour_key: &str,
) -> Result<Vec<DueDailySlotUser>> {
    if let Some(snapshots) = payload_daily_slot_user_snapshots(payload)? {
        return snapshots
            .into_iter()
            .map(due_daily_slot_user_from_snapshot)
            .collect();
    }

    collect_due_daily_slot_user_snapshots(state, slot_reference_utc, target_hour_key)
        .await?
        .into_iter()
        .map(due_daily_slot_user_from_snapshot)
        .collect()
}

fn payload_daily_slot_user_snapshots(
    payload: &Value,
) -> Result<Option<Vec<DailySlotUserSnapshot>>> {
    let Some(users) = payload.get("users") else {
        return Ok(None);
    };
    serde_json::from_value::<Vec<DailySlotUserSnapshot>>(users.clone())
        .map(Some)
        .context("payload field users must be daily slot snapshot array")
}

fn due_daily_slot_user_from_snapshot(snapshot: DailySlotUserSnapshot) -> Result<DueDailySlotUser> {
    let key_date =
        NaiveDate::parse_from_str(snapshot.key_date.as_str(), "%Y-%m-%d").with_context(|| {
            format!(
                "invalid daily slot snapshot key_date for user {}",
                snapshot.user_id
            )
        })?;
    let _local_time = briefs::parse_daily_brief_local_time(snapshot.local_boundary.as_str())
        .with_context(|| {
            format!(
                "invalid daily slot snapshot local_boundary for user {}",
                snapshot.user_id
            )
        })?;
    let scheduled_local_time = snapshot
        .scheduled_local_time
        .unwrap_or_else(|| snapshot.local_boundary.clone());
    let effective_local_boundary = snapshot
        .effective_local_boundary
        .unwrap_or_else(|| snapshot.local_boundary.clone());
    briefs::parse_daily_brief_local_time(effective_local_boundary.as_str()).with_context(|| {
        format!(
            "invalid daily slot snapshot effective_local_boundary for user {}",
            snapshot.user_id
        )
    })?;
    let scheduled_local_time = briefs::parse_daily_brief_local_time(scheduled_local_time.as_str())
        .with_context(|| {
            format!(
                "invalid daily slot snapshot scheduled_local_time for user {}",
                snapshot.user_id
            )
        })?;
    let time_zone =
        briefs::parse_daily_brief_time_zone(snapshot.time_zone.as_str()).with_context(|| {
            format!(
                "invalid daily slot snapshot time_zone for user {}",
                snapshot.user_id
            )
        })?;
    let tz = Tz::from_str(time_zone.as_str()).with_context(|| {
        format!(
            "invalid daily slot snapshot time_zone for user {}",
            snapshot.user_id
        )
    })?;
    let start_utc = DateTime::parse_from_rfc3339(snapshot.window_start_utc.as_str())
        .with_context(|| {
            format!(
                "invalid daily slot snapshot window_start_utc for user {}",
                snapshot.user_id
            )
        })?
        .with_timezone(&Utc);
    let end_utc = DateTime::parse_from_rfc3339(snapshot.window_end_utc.as_str())
        .with_context(|| {
            format!(
                "invalid daily slot snapshot window_end_utc for user {}",
                snapshot.user_id
            )
        })?
        .with_timezone(&Utc);

    Ok(DueDailySlotUser {
        user_id: snapshot.user_id,
        last_active_at: snapshot.last_active_at,
        preferences: briefs::DailyBriefPreferences {
            local_time: scheduled_local_time,
            time_zone: time_zone.clone(),
        },
        window: briefs::DailyWindow {
            key_date,
            display_date: key_date.to_string(),
            end_local: end_utc.with_timezone(&tz).fixed_offset(),
            start_utc,
            end_utc,
            effective_time_zone: time_zone,
            effective_local_boundary,
        },
    })
}

async fn update_release_reading_backfill_item(
    state: &AppState,
    task_id: &str,
    item: &ReleaseReadingBackfillItemRow,
    status: &str,
    error_text: Option<&str>,
) -> Result<()> {
    update_release_reading_backfill_item_checked(state, task_id, item, status, error_text, None)
        .await
}

async fn update_release_reading_backfill_item_checked(
    state: &AppState,
    task_id: &str,
    item: &ReleaseReadingBackfillItemRow,
    status: &str,
    error_text: Option<&str>,
    expected_work_item_id: Option<&str>,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_item",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release reading backfill item update")?;
    let updated = sqlx::query(
        r#"
        UPDATE release_reading_backfill_items
        SET status = ?, error_text = ?, attempt_count = attempt_count + 1, updated_at = ?
        WHERE run_id = ? AND release_id = ?
          AND EXISTS (
            SELECT 1
            FROM release_reading_backfill_runs
            WHERE id = ? AND status = 'running' AND lease_owner = ? AND lease_task_id = ?
          )
          AND (
            ? IS NULL
            OR EXISTS (
                SELECT 1
                FROM content_work_items
                WHERE id = ? AND status = 'ready'
            )
          )
        "#,
    )
    .bind(status)
    .bind(error_text)
    .bind(&now)
    .bind(&item.run_id)
    .bind(item.release_id)
    .bind(&item.run_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(task_id)
    .bind(expected_work_item_id)
    .bind(expected_work_item_id)
    .execute(&mut *tx)
    .await
    .context("persist release reading backfill item state")?;
    if updated.rows_affected() == 0 {
        let lease_is_owned = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM release_reading_backfill_runs WHERE id = ? AND status = 'running' AND lease_owner = ? AND lease_task_id = ?)",
        )
        .bind(&item.run_id)
        .bind(state.runtime_owner_id.as_str())
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await
        .context("check release reading backfill lease after missing item")?
            != 0;
        let item_exists = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM release_reading_backfill_items WHERE run_id = ? AND release_id = ?)",
        )
        .bind(&item.run_id)
        .bind(item.release_id)
        .fetch_one(&mut *tx)
        .await
        .context("check release reading backfill item after missing item")?
            != 0;
        let mut classified_stale = false;
        if lease_is_owned && expected_work_item_id.is_some() && item_exists {
            // The response was ready when it was observed, but the source
            // work item was superseded before this transaction acquired the
            // writer. Keep the race terminal and auditable instead of
            // counting an obsolete projection as a successful backfill.
            let stale = sqlx::query(
                r#"
                UPDATE release_reading_backfill_items
                SET status = 'failed', error_text = 'stale_result',
                    attempt_count = attempt_count + 1, updated_at = ?
                WHERE run_id = ? AND release_id = ?
                  AND EXISTS (
                    SELECT 1
                    FROM release_reading_backfill_runs
                    WHERE id = ? AND status = 'running'
                      AND lease_owner = ? AND lease_task_id = ?
                  )
                "#,
            )
            .bind(&now)
            .bind(&item.run_id)
            .bind(item.release_id)
            .bind(&item.run_id)
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .context("classify stale release reading backfill result")?;
            if stale.rows_affected() == 0 {
                tx.rollback().await.ok();
                return Err(anyhow!(
                    "release reading backfill stale result update matched no rows"
                ));
            }
            classified_stale = true;
        } else if lease_is_owned && !item_exists {
            // A concurrent repo-release delete cascaded the target row. Keep
            // the run lease and let the terminal sweep account for the missing
            // target as failed instead of wedging the run until lease expiry.
            tx.commit()
                .await
                .context("commit deleted release reading backfill target")?;
            return Ok(());
        }
        if !classified_stale {
            tx.rollback().await.ok();
            return Err(anyhow!(
                "release reading backfill lease lost (owned={lease_is_owned}, item_exists={item_exists}, expected_work_item={})",
                expected_work_item_id.is_some()
            ));
        }
    }
    sqlx::query(
        r#"
        UPDATE release_reading_backfill_runs
        SET succeeded = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'succeeded'),
            failed = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'failed'),
            waiting = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'waiting'),
            skipped = (SELECT COUNT(*) FROM release_reading_backfill_items WHERE run_id = ? AND status = 'skipped'),
            cursor_published_at = ?,
            cursor_release_id = ?,
            updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(&item.run_id)
    .bind(&item.run_id)
    .bind(&item.run_id)
    .bind(&item.run_id)
    .bind(&item.published_at)
    .bind(item.release_id)
    .bind(&now)
    .bind(&item.run_id)
    .execute(&mut *tx)
    .await
    .context("update release reading backfill counters")?;
    tx.commit()
        .await
        .context("commit release reading backfill item update")?;
    Ok(())
}

async fn finish_release_reading_backfill(
    state: &AppState,
    task_id: &str,
    run_id: &str,
    status: &str,
    error_text: Option<&str>,
) -> Result<Value> {
    let now = Utc::now().to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_finish",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release reading backfill finish")?;
    let updated = sqlx::query(
        r#"
        UPDATE release_reading_backfill_runs
        SET status = ?, error_text = ?, lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ?
        WHERE id = ? AND status = 'running' AND lease_owner = ? AND lease_task_id = ?
        "#,
    )
    .bind(status)
    .bind(error_text)
    .bind(&now)
    .bind(run_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(task_id)
    .execute(&mut *tx)
    .await
    .context("persist release reading backfill terminal state")?;
    if updated.rows_affected() > 0 && error_text == Some("target_release_deleted") {
        let counts = sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(
            r#"
            SELECT
              COUNT(*) AS total_items,
              COALESCE(SUM(CASE WHEN status = 'succeeded' THEN 1 ELSE 0 END), 0),
              COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0),
              COALESCE(SUM(CASE WHEN status = 'waiting' THEN 1 ELSE 0 END), 0),
              COALESCE(SUM(CASE WHEN status = 'skipped' THEN 1 ELSE 0 END), 0)
            FROM release_reading_backfill_items
            WHERE run_id = ?
            "#,
        )
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await
        .context("count surviving release reading backfill targets")?;
        let run_counts = sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(
            "SELECT total, succeeded, failed, waiting, skipped FROM release_reading_backfill_runs WHERE id = ?",
        )
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await
        .context("load release reading backfill counters")?;
        let accounted_before_delete = run_counts.1 + run_counts.2 + run_counts.3 + run_counts.4;
        let missing = (run_counts.0
            - if counts.0 > 0 {
                counts.0
            } else {
                accounted_before_delete
            })
        .max(0);
        let (succeeded, failed, waiting, skipped) = if counts.0 > 0 {
            (counts.1, counts.2 + missing, counts.3, counts.4)
        } else {
            (0, run_counts.2 + missing, 0, 0)
        };
        sqlx::query(
            r#"
            UPDATE release_reading_backfill_runs
            SET succeeded = ?, failed = ?, waiting = ?, skipped = ?
            WHERE id = ?
            "#,
        )
        .bind(succeeded)
        .bind(failed)
        .bind(waiting)
        .bind(skipped)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .context("account deleted release reading backfill targets")?;
    }
    let summary = sqlx::query_as::<_, ReleaseReadingBackfillRunRow>(
        r#"
        SELECT id, window_start_utc, window_end_utc, status,
               total, succeeded, failed, waiting, skipped,
               lease_owner, lease_task_id, lease_expires_at
        FROM release_reading_backfill_runs
        WHERE id = ?
        "#,
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await
    .context("load release reading backfill summary")?;
    tx.commit()
        .await
        .context("commit release reading backfill finish")?;
    Ok(json!({
        "run_id": summary.id,
        "status": summary.status,
        "window_start_utc": summary.window_start_utc,
        "window_end_utc": summary.window_end_utc,
        "total": summary.total,
        "succeeded": summary.succeeded,
        "failed": summary.failed,
        "waiting": summary.waiting,
        "skipped": summary.skipped,
    }))
}

async fn release_reading_backfill_response_is_current_ready(
    state: &AppState,
    response: &content_processing::GlobalSubmissionResponse,
) -> Result<bool> {
    if !matches!(
        response.status.as_str(),
        "ready" | "completed" | "succeeded"
    ) || response.result.get("status").and_then(Value::as_str) == Some("incompatible")
    {
        return Ok(false);
    }
    let work_status = sqlx::query_scalar::<_, String>(
        "SELECT status FROM content_work_items WHERE id = ? LIMIT 1",
    )
    .bind(&response.work_item_id)
    .fetch_optional(&state.pool)
    .await
    .context("load release reading backfill response work status")?;
    Ok(work_status.as_deref() == Some("ready"))
}

async fn execute_release_reading_backfill_task(
    state: &AppState,
    task_id: &str,
    payload: &Value,
) -> Result<Value> {
    let run_id = payload
        .get("run_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("release reading backfill task missing run_id"))?;
    let now = Utc::now();
    let lease_expires_at = (now + chrono::Duration::minutes(30)).to_rfc3339();
    let (_writer, mut claim_tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_claim",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin release reading backfill claim")?;
    let claimed = sqlx::query(
        r#"
        UPDATE release_reading_backfill_runs
        SET status = 'running', lease_owner = ?, lease_task_id = ?, lease_expires_at = ?, updated_at = ?
        WHERE id = ?
          AND (
            status IN ('queued', 'waiting')
            OR (status = 'running' AND (lease_expires_at IS NULL OR lease_expires_at < ?))
          )
          AND EXISTS (
            SELECT 1 FROM job_tasks
            WHERE id = ? AND status = 'running' AND runtime_owner_id = ?
          )
        "#,
    )
    .bind(state.runtime_owner_id.as_str())
    .bind(task_id)
    .bind(&lease_expires_at)
    .bind(now.to_rfc3339())
    .bind(run_id)
    .bind(now.to_rfc3339())
    .bind(task_id)
    .bind(state.runtime_owner_id.as_str())
    .execute(&mut *claim_tx)
    .await
    .context("claim release reading backfill run")?;
    claim_tx
        .commit()
        .await
        .context("commit release reading backfill claim")?;
    drop(_writer);
    if claimed.rows_affected() == 0 {
        return Ok(json!({"run_id": run_id, "status": "already_active_or_finished"}));
    }

    let mut processed_batches = 0_i64;
    loop {
        if is_task_cancel_requested(state, task_id)
            .await
            .unwrap_or(false)
        {
            return finish_release_reading_backfill(
                state,
                task_id,
                run_id,
                "paused",
                Some("cancel_requested"),
            )
            .await;
        }
        let items = sqlx::query_as::<_, ReleaseReadingBackfillItemRow>(
            r#"
            SELECT run_id, release_id, authorized_user_id, published_at
            FROM release_reading_backfill_items
            WHERE run_id = ? AND status = 'pending'
            ORDER BY published_at ASC, release_id ASC
            LIMIT ?
            "#,
        )
        .bind(run_id)
        .bind(RELEASE_READING_BACKFILL_BATCH_SIZE)
        .fetch_all(&state.pool)
        .await
        .context("load release reading backfill batch")?;
        if items.is_empty() {
            let (total, failed, waiting, terminal_items): (i64, i64, i64, i64) = sqlx::query_as(
                r#"
                SELECT total, failed, waiting,
                       (SELECT COUNT(*)
                        FROM release_reading_backfill_items
                        WHERE run_id = ?
                          AND status IN ('succeeded', 'failed', 'waiting', 'skipped'))
                FROM release_reading_backfill_runs
                WHERE id = ?
                "#,
            )
            .bind(run_id)
            .bind(run_id)
            .fetch_one(&state.pool)
            .await
            .context("load release reading backfill terminal counts")?;
            let targets_disappeared = terminal_items < total;
            return finish_release_reading_backfill(
                state,
                task_id,
                run_id,
                if targets_disappeared || failed > 0 {
                    "failed"
                } else if waiting > 0 {
                    "waiting"
                } else {
                    "succeeded"
                },
                targets_disappeared.then_some("target_release_deleted"),
            )
            .await;
        }
        processed_batches += 1;
        for item in items {
            if is_task_cancel_requested(state, task_id)
                .await
                .unwrap_or(false)
            {
                return finish_release_reading_backfill(
                    state,
                    task_id,
                    run_id,
                    "paused",
                    Some("cancel_requested"),
                )
                .await;
            }
            let Some(user_id) = item.authorized_user_id.as_deref() else {
                update_release_reading_backfill_item(
                    state,
                    task_id,
                    &item,
                    "skipped",
                    Some("no_authorized_user"),
                )
                .await?;
                continue;
            };
            if !user_is_background_eligible(state, user_id).await? {
                update_release_reading_backfill_item(
                    state,
                    task_id,
                    &item,
                    "skipped",
                    Some("account_inactive"),
                )
                .await?;
                continue;
            }
            let result = match api::global_release_request_item(
                state,
                user_id,
                item.release_id,
                "release_smart",
                "release_reading_backfill",
            )
            .await
            {
                Ok(request) => content_processing::submit_item(state, user_id, "wait", &request)
                    .await
                    .map(|(_, response)| response),
                Err(error) => Err(error),
            };
            match result {
                Ok(response)
                    if release_reading_backfill_response_is_current_ready(state, &response)
                        .await? =>
                {
                    update_release_reading_backfill_item_checked(
                        state,
                        task_id,
                        &item,
                        "succeeded",
                        None,
                        Some(response.work_item_id.as_str()),
                    )
                    .await?;
                }
                Ok(response)
                    if matches!(
                        response.status.as_str(),
                        "ready" | "completed" | "succeeded"
                    ) =>
                {
                    update_release_reading_backfill_item(
                        state,
                        task_id,
                        &item,
                        "failed",
                        Some("stale_result"),
                    )
                    .await?;
                }
                Ok(response)
                    if matches!(
                        response.status.as_str(),
                        "queued" | "running" | "deferred_provider"
                    ) =>
                {
                    update_release_reading_backfill_item(
                        state,
                        task_id,
                        &item,
                        "waiting",
                        Some(response.status.as_str()),
                    )
                    .await?;
                }
                Ok(response) => {
                    update_release_reading_backfill_item(
                        state,
                        task_id,
                        &item,
                        "failed",
                        Some(response.status.as_str()),
                    )
                    .await?;
                }
                Err(error)
                    if matches!(
                        error.code(),
                        "not_found" | "reauth_required" | "account_disabled"
                    ) =>
                {
                    update_release_reading_backfill_item(
                        state,
                        task_id,
                        &item,
                        "skipped",
                        Some(error.code()),
                    )
                    .await?;
                }
                Err(error) => {
                    update_release_reading_backfill_item(
                        state,
                        task_id,
                        &item,
                        "failed",
                        Some(error.code()),
                    )
                    .await?;
                }
            }
        }
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({"task_id": task_id, "stage": "release_reading_batch", "batch": processed_batches, "batch_size": RELEASE_READING_BACKFILL_BATCH_SIZE}),
        )
        .await?;
    }
}

async fn execute_brief_history_recompute_task(state: &AppState, task_id: &str) -> Result<Value> {
    let rows = ai::load_brief_history_recompute_candidates(state).await?;
    let total = i64::try_from(rows.len())
        .context("brief history recompute candidate count overflowed i64")?;
    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "collect",
            "total_briefs": total,
        }),
    )
    .await?;

    if total == 0 {
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "summary",
                "total": 0,
                "processed": 0,
                "succeeded": 0,
                "failed": 0,
                "canceled": false,
            }),
        )
        .await?;
        return Ok(json!({
            "total": 0,
            "processed": 0,
            "succeeded": 0,
            "failed": 0,
            "canceled": false,
        }));
    }

    let mut processed = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut canceled = false;

    for row in rows {
        if is_task_cancel_requested(state, task_id)
            .await
            .unwrap_or(false)
        {
            canceled = true;
            break;
        }

        if !user_is_background_eligible(state, row.user_id.as_str()).await? {
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "skip",
                    "total": total,
                    "brief_id": row.id,
                    "user_id": row.user_id,
                    "date": row.date,
                    "skip_reason": "account_inactive",
                }),
            )
            .await?;
            continue;
        }

        processed += 1;
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "recompute",
                "index": processed,
                "total": total,
                "brief_id": row.id,
                "user_id": row.user_id,
                "date": row.date,
            }),
        )
        .await?;

        match ai::recompute_legacy_brief_snapshot(state, row.id.as_str()).await {
            Ok(snapshot) => {
                succeeded += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "brief_succeeded",
                        "index": processed,
                        "total": total,
                        "brief_id": snapshot.id,
                        "date": snapshot.date,
                        "window_start_utc": snapshot.window_start,
                        "window_end_utc": snapshot.window_end,
                        "time_zone": snapshot.effective_time_zone,
                        "local_boundary": snapshot.effective_local_boundary,
                        "release_count": snapshot.release_ids.len(),
                    }),
                )
                .await?;
            }
            Err(err) => {
                let failed_at = Utc::now().to_rfc3339();
                mark_brief_generation_source(
                    state,
                    row.id.as_str(),
                    "history_recompute_failed",
                    failed_at.as_str(),
                    "brief_history_recompute_failure_mark",
                )
                .await?;
                failed += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "brief_failed",
                        "index": processed,
                        "total": total,
                        "brief_id": row.id,
                        "user_id": row.user_id,
                        "date": row.date,
                        "error": err.to_string(),
                    }),
                )
                .await?;
            }
        }
    }

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "summary",
            "total": total,
            "processed": processed,
            "succeeded": succeeded,
            "failed": failed,
            "canceled": canceled,
        }),
    )
    .await?;

    if canceled {
        return Ok(json!({
            "total": total,
            "processed": processed,
            "succeeded": succeeded,
            "failed": failed,
            "canceled": true,
        }));
    }

    if failed > 0 && succeeded == 0 {
        return Err(anyhow!(
            "brief history recompute failed for all legacy briefs (failed={failed}, total={total})"
        ));
    }

    if let Err(err) = enqueue_brief_refresh_content_if_needed(state).await {
        tracing::warn!(
            ?err,
            "failed to enqueue brief content refresh after history recompute"
        );
    }

    Ok(json!({
        "total": total,
        "processed": processed,
        "succeeded": succeeded,
        "failed": failed,
        "canceled": false,
    }))
}

async fn execute_brief_refresh_content_task(state: &AppState, task_id: &str) -> Result<Value> {
    let rows = ai::load_brief_content_refresh_candidates(state).await?;
    let total =
        i64::try_from(rows.len()).context("brief refresh candidate count overflowed i64")?;
    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "collect",
            "total_briefs": total,
        }),
    )
    .await?;

    if total == 0 {
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "summary",
                "total": 0,
                "processed": 0,
                "succeeded": 0,
                "failed": 0,
                "canceled": false,
            }),
        )
        .await?;
        return Ok(json!({
            "total": 0,
            "processed": 0,
            "succeeded": 0,
            "failed": 0,
            "canceled": false,
        }));
    }

    let mut processed = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut canceled = false;

    for row in rows {
        if is_task_cancel_requested(state, task_id)
            .await
            .unwrap_or(false)
        {
            canceled = true;
            break;
        }

        if !user_is_background_eligible(state, row.user_id.as_str()).await? {
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "skip",
                    "total": total,
                    "brief_id": row.id,
                    "user_id": row.user_id,
                    "date": row.date,
                    "skip_reason": "account_inactive",
                }),
            )
            .await?;
            continue;
        }

        processed += 1;
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "refresh",
                "index": processed,
                "total": total,
                "brief_id": row.id,
                "user_id": row.user_id,
                "date": row.date,
            }),
        )
        .await?;

        match ai::refresh_existing_brief_snapshot_content(state, row.id.as_str(), "content_refresh")
            .await
        {
            Ok(snapshot) => {
                succeeded += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "brief_succeeded",
                        "index": processed,
                        "total": total,
                        "brief_id": snapshot.id,
                        "date": snapshot.date,
                        "window_start_utc": snapshot.window_start,
                        "window_end_utc": snapshot.window_end,
                        "time_zone": snapshot.effective_time_zone,
                        "local_boundary": snapshot.effective_local_boundary,
                        "release_count": snapshot.release_ids.len(),
                    }),
                )
                .await?;
            }
            Err(err) => {
                let failed_at = Utc::now().to_rfc3339();
                mark_brief_generation_source(
                    state,
                    row.id.as_str(),
                    "content_refresh_failed",
                    failed_at.as_str(),
                    "brief_content_refresh_failure_mark",
                )
                .await?;
                failed += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "brief_failed",
                        "index": processed,
                        "total": total,
                        "brief_id": row.id,
                        "user_id": row.user_id,
                        "date": row.date,
                        "error": err.to_string(),
                    }),
                )
                .await?;
            }
        }
    }

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "summary",
            "total": total,
            "processed": processed,
            "succeeded": succeeded,
            "failed": failed,
            "canceled": canceled,
        }),
    )
    .await?;

    if canceled {
        return Ok(json!({
            "total": total,
            "processed": processed,
            "succeeded": succeeded,
            "failed": failed,
            "canceled": true,
        }));
    }

    if failed > 0 && succeeded == 0 {
        return Err(anyhow!(
            "brief content refresh failed for all candidate briefs (failed={failed}, total={total})"
        ));
    }

    Ok(json!({
        "total": total,
        "processed": processed,
        "succeeded": succeeded,
        "failed": failed,
        "canceled": false,
    }))
}

#[derive(Debug, Clone, Serialize)]
struct RetryKindSummary {
    kind: String,
    total: i64,
    processed: i64,
    succeeded: i64,
    failed: i64,
    skipped: i64,
    timed_out: bool,
    canceled: bool,
    duration_ms: i64,
    current_id: Option<String>,
    last_error: Option<String>,
}

fn retry_kind_empty_summary(kind: &str) -> Value {
    json!({
        "kind": kind,
        "total": 0,
        "processed": 0,
        "succeeded": 0,
        "failed": 0,
        "skipped": 0,
        "timed_out": false,
        "canceled": false,
        "duration_ms": 0,
        "current_id": null,
        "last_error": null,
    })
}

impl RetryKindSummary {
    fn new(kind: &str, total: usize) -> Self {
        Self {
            kind: kind.to_owned(),
            total: i64::try_from(total).unwrap_or(i64::MAX),
            processed: 0,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            timed_out: false,
            canceled: false,
            duration_ms: 0,
            current_id: None,
            last_error: None,
        }
    }
}

async fn recent_failures_retry_cancel_requested(
    state: &AppState,
    task_id: &str,
    kind: &str,
) -> Result<bool> {
    if !is_task_cancel_requested(state, task_id)
        .await
        .unwrap_or(false)
    {
        return Ok(false);
    }
    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "canceled",
            "kind": kind,
        }),
    )
    .await?;
    Ok(true)
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RetryBriefCandidateRow {
    id: String,
    user_id: String,
    date: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
#[cfg(test)]
struct RetryTranslationCandidateRow {
    id: String,
    scope_user_id: String,
    kind: String,
    variant: String,
    entity_id: String,
    target_lang: String,
    source_hash: String,
    source_blocks_json: String,
    target_slots_json: String,
    result_status: Option<String>,
    error_text: Option<String>,
}

async fn load_recent_failed_brief_retry_candidates(
    state: &AppState,
) -> Result<Vec<RetryBriefCandidateRow>> {
    sqlx::query_as::<_, RetryBriefCandidateRow>(
        r#"
        SELECT briefs.id, briefs.user_id, briefs.date
        FROM briefs
        JOIN users ON users.id = briefs.user_id
        WHERE users.is_disabled = 0
          AND users.paused_at IS NULL
          AND briefs.generation_source = 'content_refresh_failed'
          AND briefs.window_start_utc IS NOT NULL
          AND briefs.window_end_utc IS NOT NULL
          AND briefs.effective_time_zone IS NOT NULL
          AND briefs.effective_local_boundary IS NOT NULL
          AND datetime(briefs.updated_at) >= datetime('now', '-1 day')
        ORDER BY briefs.updated_at DESC, briefs.created_at DESC, briefs.id DESC
        LIMIT ?
        "#,
    )
    .bind(RETRY_RECENT_FAILURES_MAX_ITEMS_PER_KIND)
    .fetch_all(&state.pool)
    .await
    .context("failed to load recent failed brief retry candidates")
}

#[cfg(test)]
async fn load_recent_failed_translation_retry_candidates(
    state: &AppState,
    kinds: &[&str],
) -> Result<Vec<RetryTranslationCandidateRow>> {
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        r#"
        SELECT
          translation_work_items.id,
          translation_work_items.scope_user_id,
          translation_work_items.kind,
          translation_work_items.variant,
          translation_work_items.entity_id,
          translation_work_items.target_lang,
          translation_work_items.source_hash,
          translation_work_items.source_blocks_json,
          translation_work_items.target_slots_json,
          translation_work_items.result_status,
          translation_work_items.error_text
        FROM translation_work_items
        JOIN users ON users.id = translation_work_items.scope_user_id
        WHERE users.is_disabled = 0
          AND users.paused_at IS NULL
          AND translation_work_items.kind IN (
        "#,
    );
    {
        let mut separated = query.separated(", ");
        for kind in kinds {
            separated.push_bind(*kind);
        }
    }
    query.push(
        r#")
          AND translation_work_items.status IN ('completed', 'failed')
          AND translation_work_items.result_status IN ('error', 'missing')
          AND datetime(translation_work_items.updated_at) >= datetime('now', '-1 day')
          AND (
            (translation_work_items.result_status = 'missing' AND translation_work_items.error_text IS NULL)
            OR (
              translation_work_items.result_status = 'error'
              AND translation_work_items.error_text IS NOT NULL
              AND (
                lower(translation_work_items.error_text) LIKE '%runtime_lease_expired%'
                OR lower(translation_work_items.error_text) LIKE '%repo scope required; re-login via github oauth%'
                OR lower(translation_work_items.error_text) LIKE '%database is locked%'
                OR lower(translation_work_items.error_text) LIKE '%busy%'
                OR lower(translation_work_items.error_text) LIKE '%timed out%'
                OR lower(translation_work_items.error_text) LIKE '%timeout%'
                OR lower(translation_work_items.error_text) LIKE '%temporarily unavailable%'
                OR lower(translation_work_items.error_text) LIKE '%connection reset%'
                OR lower(translation_work_items.error_text) LIKE '%connection refused%'
                OR (
                  translation_work_items.kind IN ('release_smart', 'release_summary', 'release_detail')
                  AND (
                    lower(translation_work_items.error_text) LIKE '%chat upstream returned 403%'
                    OR (
                      lower(translation_work_items.error_text) LIKE '%403 forbidden%'
                      AND (
                        lower(translation_work_items.error_text) LIKE '%chat%'
                        OR lower(translation_work_items.error_text) LIKE '%upstream%'
                      )
                    )
                  )
                )
              )
            )
          )
        ORDER BY translation_work_items.updated_at DESC, translation_work_items.created_at DESC, translation_work_items.id DESC
        LIMIT "#,
    );
    query.push_bind(RETRY_RECENT_FAILURES_MAX_ITEMS_PER_KIND);

    query
        .build_query_as::<RetryTranslationCandidateRow>()
        .fetch_all(&state.pool)
        .await
        .context("failed to load recent failed translation retry candidates")
}

#[cfg(test)]
fn retry_candidate_is_retryable(row: &RetryTranslationCandidateRow) -> bool {
    match row.result_status.as_deref() {
        Some("error") => {
            if translations::translation_error_is_upstream_chat_403(row.error_text.as_deref()) {
                matches!(
                    row.kind.as_str(),
                    "release_smart" | "release_summary" | "release_detail"
                )
            } else {
                translations::translation_error_is_retryable(row.error_text.as_deref())
            }
        }
        Some("missing") => row.error_text.is_none(),
        _ => false,
    }
}

#[cfg(test)]
fn retry_candidate_request_item(
    row: &RetryTranslationCandidateRow,
) -> Result<translations::TranslationRequestItemInput> {
    let source_blocks = serde_json::from_str::<Vec<translations::TranslationSourceBlock>>(
        row.source_blocks_json.as_str(),
    )
    .with_context(|| format!("invalid source_blocks_json for {}", row.id))?;
    let target_slots = serde_json::from_str::<Vec<String>>(row.target_slots_json.as_str())
        .with_context(|| format!("invalid target_slots_json for {}", row.id))?;
    Ok(translations::TranslationRequestItemInput {
        producer_ref: format!("retry.recent_failures:{}", row.id),
        kind: row.kind.clone(),
        variant: row.variant.clone(),
        entity_id: row.entity_id.clone(),
        target_lang: row.target_lang.clone(),
        max_wait_ms: 0,
        source_blocks,
        target_slots,
    })
}

#[cfg(test)]
async fn retry_candidate_source_is_stale(
    state: &AppState,
    row: &RetryTranslationCandidateRow,
) -> Result<bool> {
    let item = retry_candidate_request_item(row)?;
    let mut tx = state
        .pool
        .begin()
        .await
        .context("failed to begin translation stale-source check tx")?;
    let current_hash = translations::current_server_source_hash_for_item(
        &mut tx,
        row.scope_user_id.as_str(),
        &item,
    )
    .await
    .map_err(|err| anyhow!("failed to check current translation source hash: {}", err))?;
    tx.commit()
        .await
        .context("failed to commit translation stale-source check tx")?;
    Ok(current_hash.is_some_and(|hash| hash != row.source_hash))
}

#[cfg(test)]
fn translation_state_entity_type(kind: &str, variant: &str) -> Option<&'static str> {
    if kind == "release_detail" || matches!((kind, variant), ("release_summary", "feed_body")) {
        return Some("release_detail");
    }
    match kind {
        "release_summary" => Some("release"),
        "release_smart" => Some("release_smart"),
        "notification" => Some("notification"),
        _ => None,
    }
}

#[cfg(test)]
async fn reset_translation_work_item_for_retry(
    state: &AppState,
    row: &RetryTranslationCandidateRow,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let mut tx = state
        .pool
        .begin()
        .await
        .context("failed to begin translation retry reset tx")?;

    sqlx::query(
        r#"
        UPDATE translation_work_items
        SET status = 'queued',
            batch_id = NULL,
            result_status = NULL,
            title_zh = NULL,
            summary_md = NULL,
            body_md = NULL,
            error_text = NULL,
            started_at = NULL,
            finished_at = NULL,
            updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(now.as_str())
    .bind(row.id.as_str())
    .execute(&mut *tx)
    .await
    .context("failed to reset translation work item for retry")?;

    if let Some(entity_type) =
        translation_state_entity_type(row.kind.as_str(), row.variant.as_str())
    {
        sqlx::query(
            r#"
            UPDATE ai_translations
            SET status = 'queued',
                title = NULL,
                summary = NULL,
                error_text = NULL,
                active_work_item_id = ?,
                updated_at = ?
            WHERE user_id = ?
              AND entity_type = ?
              AND entity_id = ?
              AND lang = ?
              AND status IN ('error', 'missing')
            "#,
        )
        .bind(row.id.as_str())
        .bind(now.as_str())
        .bind(row.scope_user_id.as_str())
        .bind(entity_type)
        .bind(row.entity_id.as_str())
        .bind(row.target_lang.as_str())
        .execute(&mut *tx)
        .await
        .context("failed to reset translation state for retry")?;
    }

    tx.commit()
        .await
        .context("failed to commit translation retry reset")?;
    Ok(())
}

async fn retry_recent_failed_briefs(state: &AppState, task_id: &str) -> Result<RetryKindSummary> {
    let rows = load_recent_failed_brief_retry_candidates(state).await?;
    let started = Instant::now();
    let mut summary = RetryKindSummary::new("daily_brief", rows.len());

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "collect",
            "kind": summary.kind,
            "total": summary.total,
            "order": "updated_at DESC, created_at DESC, id DESC",
        }),
    )
    .await?;

    for (index, row) in rows.iter().enumerate() {
        if recent_failures_retry_cancel_requested(state, task_id, summary.kind.as_str()).await? {
            summary.canceled = true;
            break;
        }
        if started.elapsed() >= RETRY_RECENT_FAILURES_KIND_BUDGET {
            summary.timed_out = true;
            break;
        }
        if !user_is_background_eligible(state, row.user_id.as_str()).await? {
            summary.skipped += 1;
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "item_skipped",
                    "kind": summary.kind,
                    "brief_id": row.id,
                    "user_id": row.user_id,
                    "skip_reason": "account_inactive",
                }),
            )
            .await?;
            continue;
        }
        summary.processed += 1;
        summary.current_id = Some(row.id.clone());
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "retry",
                "kind": summary.kind,
                "index": index + 1,
                "total": summary.total,
                "brief_id": row.id,
                "user_id": row.user_id,
                "date": row.date,
            }),
        )
        .await?;

        match ai::refresh_existing_brief_snapshot_content(state, row.id.as_str(), "retry_recent")
            .await
        {
            Ok(snapshot) => {
                summary.succeeded += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "item_succeeded",
                        "kind": summary.kind,
                        "brief_id": snapshot.id,
                    }),
                )
                .await?;
            }
            Err(err) => {
                summary.failed += 1;
                summary.last_error = Some(err.to_string());
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "item_failed",
                        "kind": summary.kind,
                        "brief_id": row.id,
                        "error": err.to_string(),
                    }),
                )
                .await?;
            }
        }
    }

    summary.duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    Ok(summary)
}

#[cfg(test)]
async fn retry_recent_failed_translation_kind(
    state: &AppState,
    task_id: &str,
    kind_name: &str,
    work_kinds: &[&str],
) -> Result<RetryKindSummary> {
    let rows = load_recent_failed_translation_retry_candidates(state, work_kinds).await?;
    let started = Instant::now();
    let mut summary = RetryKindSummary::new(kind_name, rows.len());

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "collect",
            "kind": summary.kind,
            "total": summary.total,
            "order": "updated_at DESC, created_at DESC, id DESC",
        }),
    )
    .await?;

    for (index, row) in rows.iter().enumerate() {
        if recent_failures_retry_cancel_requested(state, task_id, summary.kind.as_str()).await? {
            summary.canceled = true;
            break;
        }
        if started.elapsed() >= RETRY_RECENT_FAILURES_KIND_BUDGET {
            summary.timed_out = true;
            break;
        }
        summary.current_id = Some(row.id.clone());
        if !user_is_background_eligible(state, row.scope_user_id.as_str()).await? {
            summary.skipped += 1;
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "item_skipped",
                    "kind": summary.kind,
                    "work_item_id": row.id,
                    "user_id": row.scope_user_id,
                    "skip_reason": "account_inactive",
                }),
            )
            .await?;
            continue;
        }
        if !retry_candidate_is_retryable(row) {
            summary.skipped += 1;
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "item_skipped",
                    "kind": summary.kind,
                    "work_item_id": row.id,
                    "skip_reason": "non_retryable_terminal_state",
                    "result_status": row.result_status,
                    "error": row.error_text,
                }),
            )
            .await?;
            continue;
        }
        if retry_candidate_source_is_stale(state, row).await? {
            summary.skipped += 1;
            append_task_event(
                state,
                task_id,
                "task.progress",
                json!({
                    "task_id": task_id,
                    "stage": "item_skipped",
                    "kind": summary.kind,
                    "work_item_id": row.id,
                    "skip_reason": "stale_source_hash",
                    "source_hash": row.source_hash,
                }),
            )
            .await?;
            continue;
        }
        summary.processed += 1;
        append_task_event(
            state,
            task_id,
            "task.progress",
            json!({
                "task_id": task_id,
                "stage": "retry",
                "kind": summary.kind,
                "index": index + 1,
                "total": summary.total,
                "work_item_id": row.id,
                "item_kind": row.kind,
                "variant": row.variant,
                "entity_id": row.entity_id,
            }),
        )
        .await?;

        match reset_translation_work_item_for_retry(state, row).await {
            Ok(()) => {
                summary.succeeded += 1;
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "item_succeeded",
                        "kind": summary.kind,
                        "work_item_id": row.id,
                    }),
                )
                .await?;
            }
            Err(err) => {
                summary.failed += 1;
                summary.last_error = Some(err.to_string());
                append_task_event(
                    state,
                    task_id,
                    "task.progress",
                    json!({
                        "task_id": task_id,
                        "stage": "item_failed",
                        "kind": summary.kind,
                        "work_item_id": row.id,
                        "error": err.to_string(),
                    }),
                )
                .await?;
            }
        }
    }

    summary.duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    Ok(summary)
}

async fn execute_recent_failures_retry_task(
    state: &AppState,
    task_id: &str,
    payload: &Value,
) -> Result<Value> {
    let schedule_key = payload
        .get("schedule_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let interval_minutes = payload
        .get("interval_minutes")
        .and_then(Value::as_i64)
        .unwrap_or(admin_runtime::DEFAULT_RETRY_RECENT_FAILURES_INTERVAL_MINUTES);

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "start",
            "schedule_key": schedule_key,
            "interval_minutes": interval_minutes,
            "order": "daily_brief",
        }),
    )
    .await?;

    let daily_brief = retry_recent_failed_briefs(state, task_id).await?;
    let canceled = daily_brief.canceled
        || is_task_cancel_requested(state, task_id)
            .await
            .unwrap_or(false);
    // Translation and release_smart recovery is owned by the structured
    // translation recovery worker. Keep this legacy scheduled task scoped to
    // daily briefs so it cannot infer retryability from error text.
    let polish = RetryKindSummary::new("polish", 0);
    let translation = RetryKindSummary::new("translation", 0);

    append_task_event(
        state,
        task_id,
        "task.progress",
        json!({
            "task_id": task_id,
            "stage": "summary",
            "daily_brief": daily_brief,
            "polish": polish,
            "translation": translation,
            "canceled": canceled,
        }),
    )
    .await?;

    Ok(json!({
        "skipped": false,
        "trigger": payload.get("trigger").and_then(Value::as_str).unwrap_or("schedule"),
        "schedule_key": schedule_key,
        "interval_minutes": interval_minutes,
        "lookback_hours": 24,
        "max_items_per_kind": RETRY_RECENT_FAILURES_MAX_ITEMS_PER_KIND,
        "kind_timeout_seconds": RETRY_RECENT_FAILURES_KIND_BUDGET.as_secs(),
        "order": "daily_brief",
        "translation_recovery": "structured_worker",
        "canceled": canceled,
        "daily_brief": daily_brief,
        "polish": polish,
        "translation": translation,
    }))
}

async fn finalize_task_if_owned(
    state: &AppState,
    task_id: &str,
    status: &str,
    result: Option<Value>,
    error_message: Option<String>,
    runtime_owner_id: &str,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let result_json = result
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .context("serialize task result")?;

    let (sqlite_write, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "job_task_finalize_owned",
            SqliteWritePriority::Foreground,
        )
        .await
        .context("begin owned task finalization transaction")?;
    let updated = sqlx::query(
        r#"
			UPDATE job_tasks
			SET status = ?,
			    result_json = ?,
			    error_message = ?,
			    finished_at = ?,
			    runtime_owner_id = NULL,
			    lease_heartbeat_at = NULL,
			    updated_at = ?
			WHERE id = ?
			  AND status = ?
			  AND runtime_owner_id = ?
			"#,
    )
    .bind(status)
    .bind(result_json.as_deref())
    .bind(error_message.as_deref())
    .bind(now.as_str())
    .bind(now.as_str())
    .bind(task_id)
    .bind(STATUS_RUNNING)
    .bind(runtime_owner_id)
    .execute(&mut *tx)
    .await
    .context("failed to finalize owned task")?;
    if updated.rows_affected() > 0 {
        sqlx::query("DELETE FROM webhook_push_user_operation_leases WHERE task_id = ?")
            .bind(task_id)
            .execute(&mut *tx)
            .await
            .context("failed to release finalized webhook operation lease")?;
    }
    tx.commit()
        .await
        .context("commit owned task finalization transaction")?;
    drop(sqlite_write);
    let updated = updated.rows_affected() > 0;
    if updated {
        TASK_CLAIM_ADMISSION.wake();
    }
    Ok(updated)
}

async fn heartbeat_task_lease(state: &AppState, task_id: &str) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    state
        .sqlite_writer
        .write("job_task_heartbeat", |_| async {
            sqlx::query(
                r#"
                UPDATE job_tasks
                SET lease_heartbeat_at = ?, updated_at = ?
                WHERE id = ?
                  AND status = ?
                  AND runtime_owner_id = ?
                "#,
            )
            .bind(now.as_str())
            .bind(now.as_str())
            .bind(task_id)
            .bind(STATUS_RUNNING)
            .bind(state.runtime_owner_id.as_str())
            .execute(state.sqlite_writer.write_pool_or(&state.pool))
            .await
            .context("failed to heartbeat task lease")?;
            Ok(())
        })
        .await?;
    Ok(())
}

pub async fn recover_runtime_state(state: &AppState) -> Result<()> {
    recover_runtime_state_with_mode(state, runtime::RuntimeRecoveryMode::Sweep).await
}

async fn recover_runtime_state_with_mode(
    state: &AppState,
    mode: runtime::RuntimeRecoveryMode,
) -> Result<()> {
    #[derive(Debug, sqlx::FromRow)]
    struct StaleTaskRow {
        id: String,
        runtime_owner_id: Option<String>,
        lease_heartbeat_at: Option<String>,
    }

    let now = Utc::now();
    let cutoff = runtime::stale_cutoff_timestamp(now);
    let stale_tasks = match mode {
        runtime::RuntimeRecoveryMode::Startup => {
            sqlx::query_as::<_, StaleTaskRow>(
                r#"
                SELECT id, runtime_owner_id, lease_heartbeat_at
                FROM job_tasks
                WHERE status = ?
                  AND (
                    runtime_owner_id IS NULL
                    OR lease_heartbeat_at IS NULL
                    OR julianday(lease_heartbeat_at) <= julianday(?)
                    OR (
                      runtime_owner_id != ?
                      AND NOT EXISTS (
                        SELECT 1
                        FROM runtime_owners
                        WHERE runtime_owner_id = job_tasks.runtime_owner_id
                          AND julianday(lease_heartbeat_at) > julianday(?)
                      )
                    )
                  )
                ORDER BY created_at ASC, id ASC
                "#,
            )
            .bind(STATUS_RUNNING)
            .bind(cutoff.as_str())
            .bind(state.runtime_owner_id.as_str())
            .bind(cutoff.as_str())
            .fetch_all(&state.pool)
            .await
        }
        runtime::RuntimeRecoveryMode::Sweep => {
            sqlx::query_as::<_, StaleTaskRow>(
                r#"
                SELECT id, runtime_owner_id, lease_heartbeat_at
                FROM job_tasks
                WHERE status = ?
                  AND (
                    runtime_owner_id IS NULL
                    OR lease_heartbeat_at IS NULL
                    OR julianday(lease_heartbeat_at) <= julianday(?)
                  )
                ORDER BY created_at ASC, id ASC
                "#,
            )
            .bind(STATUS_RUNNING)
            .bind(cutoff.as_str())
            .fetch_all(&state.pool)
            .await
        }
    }
    .context("failed to load stale runtime tasks")?;

    for task in stale_tasks {
        if !recover_task_if_stale(
            state,
            task.id.as_str(),
            task.runtime_owner_id.as_deref(),
            task.lease_heartbeat_at.as_deref(),
            cutoff.as_str(),
            mode,
        )
        .await?
        {
            continue;
        }
    }

    recover_release_evidence_snapshots(state).await?;

    Ok(())
}

async fn recover_task_if_stale(
    state: &AppState,
    task_id: &str,
    previous_runtime_owner_id: Option<&str>,
    previous_lease_heartbeat_at: Option<&str>,
    cutoff: &str,
    mode: runtime::RuntimeRecoveryMode,
) -> Result<bool> {
    let task_type =
        sqlx::query_scalar::<_, String>("SELECT task_type FROM job_tasks WHERE id = ? LIMIT 1")
            .bind(task_id)
            .fetch_optional(&state.pool)
            .await
            .context("load stale task type")?;
    let now = Utc::now().to_rfc3339();
    let recovery_payload = serde_json::to_string(&json!({
        "task_id": task_id,
        "status": STATUS_FAILED,
        "error": runtime::RUNTIME_LEASE_EXPIRED_ERROR,
        "previous_runtime_owner_id": previous_runtime_owner_id,
        "previous_lease_heartbeat_at": previous_lease_heartbeat_at,
    }))
    .context("serialize stale task recovery event")?;
    state
        .sqlite_writer
        .write("job_task_recover", |_| async {
            let mut tx = state
                .sqlite_writer
                .write_pool_or(&state.pool)
                .begin_with("BEGIN IMMEDIATE")
                .await
                .context("failed to begin stale task recovery transaction")?;
            let updated = match mode {
                runtime::RuntimeRecoveryMode::Startup => sqlx::query(
                    r#"
						UPDATE job_tasks
						SET status = ?,
						    error_message = ?,
						    finished_at = ?,
						    runtime_owner_id = NULL,
						    lease_heartbeat_at = NULL,
						    updated_at = ?
						WHERE id = ?
						  AND status = ?
						  AND runtime_owner_id IS ?
						  AND lease_heartbeat_at IS ?
						  AND (
						    runtime_owner_id IS NULL
						    OR lease_heartbeat_at IS NULL
						    OR julianday(lease_heartbeat_at) <= julianday(?)
						    OR (
						      runtime_owner_id != ?
						      AND NOT EXISTS (
						        SELECT 1
						        FROM runtime_owners
						        WHERE runtime_owner_id = job_tasks.runtime_owner_id
						          AND julianday(lease_heartbeat_at) > julianday(?)
						      )
						    )
						  )
						"#,
                )
                .bind(STATUS_FAILED)
                .bind(runtime::RUNTIME_LEASE_EXPIRED_ERROR)
                .bind(now.as_str())
                .bind(now.as_str())
                .bind(task_id)
                .bind(STATUS_RUNNING)
                .bind(previous_runtime_owner_id)
                .bind(previous_lease_heartbeat_at)
                .bind(cutoff)
                .bind(state.runtime_owner_id.as_str())
                .bind(cutoff)
                .execute(&mut *tx)
                .await
                .context("failed to recover stale startup task")?,
                runtime::RuntimeRecoveryMode::Sweep => sqlx::query(
                    r#"
						UPDATE job_tasks
						SET status = ?,
						    error_message = ?,
						    finished_at = ?,
						    runtime_owner_id = NULL,
						    lease_heartbeat_at = NULL,
						    updated_at = ?
						WHERE id = ?
						  AND status = ?
						  AND runtime_owner_id IS ?
						  AND lease_heartbeat_at IS ?
						  AND (
						    runtime_owner_id IS NULL
						    OR lease_heartbeat_at IS NULL
						    OR julianday(lease_heartbeat_at) <= julianday(?)
						  )
						"#,
                )
                .bind(STATUS_FAILED)
                .bind(runtime::RUNTIME_LEASE_EXPIRED_ERROR)
                .bind(now.as_str())
                .bind(now.as_str())
                .bind(task_id)
                .bind(STATUS_RUNNING)
                .bind(previous_runtime_owner_id)
                .bind(previous_lease_heartbeat_at)
                .bind(cutoff)
                .execute(&mut *tx)
                .await
                .context("failed to recover stale task")?,
            };
            let recovered = updated.rows_affected() > 0;
            if recovered {
                if task_type.as_deref() == Some(TASK_RELEASE_READING_BACKFILL) {
                    let run_id = sqlx::query_scalar::<_, String>(
                        "SELECT json_extract(payload_json, '$.run_id') FROM job_tasks WHERE id = ? LIMIT 1",
                    )
                    .bind(task_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .context("load stale release reading backfill run")?;
                    if let Some(run_id) = run_id {
                        sqlx::query(
                            "UPDATE release_reading_backfill_runs SET status = 'queued', error_text = ?, lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND lease_owner IS ? AND lease_task_id = ?",
                        )
                        .bind(runtime::RUNTIME_LEASE_EXPIRED_ERROR)
                        .bind(now.as_str())
                        .bind(run_id)
                        .bind(previous_runtime_owner_id)
                        .bind(task_id)
                        .execute(&mut *tx)
                        .await
                        .context("requeue stale release reading backfill run")?;
                    }
                } else if task_type.as_deref() == Some(TASK_RELEASE_EVIDENCE) {
                    sqlx::query(
                        "UPDATE release_evidence_snapshots SET status = CASE WHEN attempt_count >= ? THEN 'failed' WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'failed' ELSE 'queued' END, task_id = NULL, lease_owner = NULL, lease_expires_at = NULL, next_retry_at = NULL, last_error_code = CASE WHEN attempt_count >= ? THEN 'release_evidence_attempt_limit' WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'release_evidence_retry_window_expired' ELSE 'runtime_lease_expired' END, last_error_summary = CASE WHEN attempt_count >= ? THEN 'evidence task lease expired after the retry limit' WHEN retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) THEN 'evidence task lease expired after the retry window' ELSE 'evidence task lease expired' END, updated_at = ? WHERE task_id = ? AND status = 'running' AND lease_owner IS ?",
                    )
                    .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
                    .bind(&now)
                    .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
                    .bind(&now)
                    .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
                    .bind(&now)
                    .bind(&now)
                    .bind(task_id)
                    .bind(previous_runtime_owner_id)
                    .execute(&mut *tx)
                    .await
                    .context("requeue stale release evidence snapshot")?;
                    sqlx::query(
                        r#"
                        UPDATE content_work_items
                        SET evidence_status = 'failed', updated_at = ?
                        WHERE evidence_status = 'pending'
                          AND evidence_snapshot_id IN (
                            SELECT id
                            FROM release_evidence_snapshots
                            WHERE status = 'failed'
                              AND last_error_code IN (
                                'release_evidence_attempt_limit',
                                'release_evidence_retry_window_expired'
                              )
                          )
                        "#,
                    )
                    .bind(now.as_str())
                    .execute(&mut *tx)
                    .await
                    .context("mark stale terminal evidence work items failed")?;
                }
                sqlx::query("DELETE FROM webhook_push_user_operation_leases WHERE task_id = ?")
                    .bind(task_id)
                    .execute(&mut *tx)
                    .await
                    .context("failed to release stale webhook operation lease")?;
                sqlx::query(
                    r#"
                    INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                    VALUES (?, ?, ?, ?, ?)
                    "#,
                )
                .bind(local_id::generate_local_id())
                .bind(task_id)
                .bind("task.recovered_failed")
                .bind(recovery_payload.as_str())
                .bind(now.as_str())
                .execute(&mut *tx)
                .await
                .context("failed to insert stale task recovery event")?;
            }
            tx.commit()
                .await
                .context("failed to commit stale task recovery transaction")?;
            Ok(recovered)
        })
        .await
}

async fn pause_release_reading_backfill_for_task(
    state: &AppState,
    task_id: &str,
    payload: &Value,
) -> Result<()> {
    let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
        return Ok(());
    };
    let now = Utc::now().to_rfc3339();
    let (_writer, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "release_reading_backfill_pause_cancelled",
            SqliteWritePriority::Background,
        )
        .await
        .context("begin cancel release reading backfill pause")?;
    sqlx::query(
        "UPDATE release_reading_backfill_runs SET status = 'paused', error_text = 'cancel_requested', lease_owner = NULL, lease_task_id = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND lease_owner = ? AND lease_task_id = ?",
    )
    .bind(now)
    .bind(run_id)
    .bind(state.runtime_owner_id.as_str())
    .bind(task_id)
    .execute(&mut *tx)
    .await
    .context("pause canceled release reading backfill run")?;
    tx.commit()
        .await
        .context("commit cancel release reading backfill pause")?;
    Ok(())
}

pub(crate) async fn is_task_cancel_requested(state: &AppState, task_id: &str) -> Result<bool> {
    let flag = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT cancel_requested
        FROM job_tasks
        WHERE id = ?
        LIMIT 1
        "#,
    )
    .bind(task_id)
    .fetch_optional(&state.pool)
    .await
    .context("failed to query cancel_requested")?;

    Ok(flag.unwrap_or(0) != 0)
}

fn payload_i64(payload: &Value, key: &str) -> Result<i64> {
    payload
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("payload missing integer field: {key}"))
}

fn payload_slot_hour_key(
    payload: &Value,
    task_created_at: Option<&str>,
    now_utc: DateTime<Utc>,
) -> String {
    if let Some(hour_key) = payload
        .get("hour_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    {
        return hour_key;
    }

    let legacy_hour = payload
        .get("hour_utc")
        .and_then(Value::as_i64)
        .filter(|value| (0..=23).contains(value));
    let legacy_created_at = task_created_at
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc));
    if let (Some(hour_utc), Some(created_at)) = (legacy_hour, legacy_created_at) {
        return format!("{}T{:02}", created_at.format("%Y-%m-%d"), hour_utc);
    }

    now_utc.format("%Y-%m-%dT%H").to_string()
}

fn payload_slot_reference_utc(
    payload: &Value,
    task_created_at: Option<&str>,
    now_utc: DateTime<Utc>,
) -> DateTime<Utc> {
    let hour_key = payload_slot_hour_key(payload, task_created_at, now_utc);
    let rfc3339_hour = format!("{hour_key}:00:00Z");
    DateTime::parse_from_rfc3339(&rfc3339_hour)
        .ok()
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|| {
            now_utc
                .with_minute(0)
                .and_then(|value| value.with_second(0))
                .and_then(|value| value.with_nanosecond(0))
                .unwrap_or(now_utc)
        })
}

fn payload_local_id(payload: &Value, key: &str) -> Result<String> {
    let value = payload
        .get(key)
        .ok_or_else(|| anyhow!("payload missing field: {key}"))?;
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|id| id.to_string()))
        .ok_or_else(|| anyhow!("payload field {key} must be string"))
}

fn payload_string(payload: &Value, key: &str) -> Result<String> {
    let value = payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("payload missing string field: {key}"))?;
    Ok(value.to_owned())
}

fn payload_date(payload: &Value, key: &str) -> Result<Option<NaiveDate>> {
    let Some(raw) = payload.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    Ok(Some(NaiveDate::parse_from_str(value, "%Y-%m-%d")?))
}

fn payload_i64_array(payload: &Value, key: &str) -> Result<Vec<i64>> {
    let values = payload
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("payload missing array field: {key}"))?;
    let mut result = Vec::with_capacity(values.len());
    for value in values {
        let Some(id) = value.as_i64() else {
            return Err(anyhow!("payload field {key} must be integer array"));
        };
        result.push(id);
    }
    Ok(result)
}

fn translate_batch_task_result_json(items: Vec<api::TranslateBatchItem>) -> Value {
    let total = i64::try_from(items.len()).unwrap_or(i64::MAX);
    let mut ready = 0_i64;
    let mut missing = 0_i64;
    let mut disabled = 0_i64;
    let mut error = 0_i64;
    for item in &items {
        match item.status.as_str() {
            "ready" => ready += 1,
            "missing" => missing += 1,
            "disabled" => disabled += 1,
            "error" => error += 1,
            _ => {}
        }
    }

    json!({
        "total": total,
        "ready": ready,
        "missing": missing,
        "disabled": disabled,
        "error": error,
        "items": items,
    })
}

fn is_terminal_status(status: &str) -> bool {
    matches!(status, STATUS_SUCCEEDED | STATUS_FAILED | STATUS_CANCELED)
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, sync::Arc};

    use base64::Engine;

    use super::{
        NewTask, RELEASE_EVIDENCE_MAX_ATTEMPTS, RELEASE_READING_BACKFILL_BATCH_SIZE,
        ReleaseEvidenceCollection, ReleaseEvidenceRequest, ReleaseEvidenceResource,
        ReleaseReadingBackfillItemRow, RetryTranslationCandidateRow, SCHEDULER_DISPATCH_LANE,
        STAR_SYNC_DELTA_SCHEDULE_NAME_PREFIX, STAR_SYNC_RECONCILE_SCHEDULE_NAME_PREFIX,
        STATUS_CANCELED, STATUS_FAILED, STATUS_QUEUED, STATUS_RUNNING, STATUS_SUCCEEDED,
        SUBSCRIPTION_SCHEDULE_NAME, ScheduledDispatchPolicy, TASK_BRIEF_DAILY_SLOT,
        TASK_BRIEF_HISTORY_RECOMPUTE, TASK_BRIEF_REFRESH_CONTENT, TASK_RELEASE_EVIDENCE,
        TASK_RELEASE_READING_BACKFILL, TASK_RETRY_RECENT_FAILURES,
        TASK_SUMMARIZE_RELEASE_SMART_BATCH, TASK_SYNC_ALL, TASK_SYNC_STARRED_DELTA,
        TASK_SYNC_STARRED_RECONCILE, TASK_TYPE_RUN_IN_FLIGHT_SQL, TASK_WEBHOOK_PUSH_AUDIT,
        TASK_WEBHOOK_PUSH_MANAGE, TaskRow, TranslationStreamCursor, cancel_task,
        claim_next_queued_task, complete_task, current_recent_failures_retry_schedule_key,
        current_star_sync_delta_schedule_key, current_subscription_schedule_key,
        defer_task_after_sqlite_write_backpressure, dispatch_scheduled_task_atomic,
        enqueue_brief_history_recompute_if_needed, enqueue_brief_refresh_content_if_needed,
        enqueue_hour_slot_if_due, enqueue_recent_failures_retry_if_due,
        enqueue_release_reading_backfill_follow_up_if_queued,
        enqueue_release_reading_backfill_if_needed, enqueue_singleton_task_for_requester,
        enqueue_singleton_task_for_requester_if_generation_pending, enqueue_star_sync_runs_if_due,
        enqueue_subscription_run_if_due, enqueue_task, execute_brief_history_recompute_task,
        execute_brief_refresh_content_task, execute_daily_slot_task, execute_sync_all_task_with,
        finalize_sync_all_social_failure, finalize_task_if_owned, finish_release_reading_backfill,
        heartbeat_task_lease, is_scheduled_task_type, load_due_daily_slot_users,
        load_recent_failed_brief_retry_candidates, load_recent_failed_translation_retry_candidates,
        load_translation_stream_cursor, load_translation_stream_rows, mark_brief_generation_source,
        next_llm_scheduler_stream_event, payload_slot_hour_key, payload_slot_reference_utc,
        recover_release_evidence_snapshots, recover_runtime_state,
        recover_runtime_state_on_startup, recover_task_if_stale, renew_release_evidence_lease,
        reschedule_task_if_owned, reset_release_reading_backfill_run_after_backpressure,
        retry_candidate_is_retryable, rollback_scheduler_dispatch,
        run_account_pause_maintenance_if_due, task_sse_response,
        update_daily_brief_hour_slot_dispatch, update_release_reading_backfill_item,
        update_release_reading_backfill_item_checked, upsert_dispatch_state,
    };
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        routing::any,
    };
    use chrono::{Duration, NaiveTime, TimeZone, Utc};
    use serde_json::{Value, json};
    use sqlx::{
        Row, SqlitePool,
        sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    };
    use tokio_stream::StreamExt;
    use url::Url;

    use crate::{
        config::{AiConfig, AppConfig, GitHubOAuthConfig},
        content_processing,
        crypto::EncryptionKey,
        state::{AppState, build_oauth_client},
        sync, translations,
    };

    fn sse_event_ids(body: &str) -> Vec<&str> {
        body.lines()
            .filter_map(|line| line.strip_prefix("id: "))
            .collect()
    }

    #[tokio::test]
    async fn runtime_owner_heartbeat_recovers_after_writer_pressure() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        let old_heartbeat = "2026-03-06T00:00:00Z";
        crate::runtime::upsert_runtime_owner_for_tests(
            state.as_ref(),
            state.runtime_owner_id.as_str(),
            old_heartbeat,
        )
        .await
        .expect("seed runtime owner");

        let held = state
            .sqlite_writer
            .acquire_with_priority(
                "runtime_owner_heartbeat_hold",
                crate::sqlite_write::SqliteWritePriority::Foreground,
            )
            .await
            .expect("hold sqlite writer");
        let heartbeat = {
            let state = state.clone();
            tokio::spawn(async move {
                crate::runtime::touch_runtime_owner_lease_for_tests(state.as_ref()).await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_background == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("runtime owner heartbeat should wait behind writer pressure");
        drop(held);
        heartbeat
            .await
            .expect("join runtime owner heartbeat")
            .expect("runtime owner heartbeat should recover");

        let updated = sqlx::query_scalar::<_, String>(
            "SELECT lease_heartbeat_at FROM runtime_owners WHERE runtime_owner_id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .fetch_one(&pool)
        .await
        .expect("load runtime owner heartbeat");
        assert_ne!(updated, old_heartbeat);
        assert_eq!(state.sqlite_writer.runtime_status().waiting_background, 0);
    }

    #[tokio::test]
    async fn job_task_heartbeat_recovers_after_writer_pressure() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        let task_id = "heartbeat-pressure-task";
        let old_heartbeat = "2026-03-06T00:00:00Z";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query(
            "UPDATE job_tasks SET runtime_owner_id = ?, lease_heartbeat_at = ? WHERE id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .bind(old_heartbeat)
        .bind(task_id)
        .execute(&pool)
        .await
        .expect("seed task lease");

        let held = state
            .sqlite_writer
            .acquire_with_priority(
                "job_task_heartbeat_hold",
                crate::sqlite_write::SqliteWritePriority::Foreground,
            )
            .await
            .expect("hold sqlite writer");
        let heartbeat = {
            let state = state.clone();
            tokio::spawn(async move { heartbeat_task_lease(state.as_ref(), task_id).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_background == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task heartbeat should wait behind writer pressure");
        drop(held);
        heartbeat
            .await
            .expect("join task heartbeat")
            .expect("task heartbeat should recover");

        let updated = sqlx::query_scalar::<_, String>(
            "SELECT lease_heartbeat_at FROM job_tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load task heartbeat");
        assert_ne!(updated, old_heartbeat);
        assert_eq!(state.sqlite_writer.runtime_status().waiting_background, 0);
    }

    #[tokio::test]
    async fn job_task_reschedule_keeps_foreground_priority_under_writer_pressure() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        let task_id = "foreground-reschedule-pressure-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed foreground reschedule owner");

        let held = state
            .sqlite_writer
            .acquire_with_priority(
                "job_task_reschedule_hold",
                crate::sqlite_write::SqliteWritePriority::Foreground,
            )
            .await
            .expect("hold sqlite writer");
        let background = {
            let state = state.clone();
            tokio::spawn(async move {
                state
                    .sqlite_writer
                    .write("job_task_heartbeat", move |_| async move {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        Ok::<_, anyhow::Error>(())
                    })
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_background == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background heartbeat should wait behind writer pressure");

        let reschedule = {
            let state = state.clone();
            tokio::spawn(async move {
                reschedule_task_if_owned(
                    state.as_ref(),
                    task_id,
                    Utc::now() + Duration::minutes(1),
                    json!({"reason": "writer_pressure"}),
                )
                .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_foreground == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("foreground reschedule should be registered");
        let status = state.sqlite_writer.runtime_status();
        assert_eq!(status.waiting_foreground, 1);
        assert!(status.waiting_background <= 1);
        drop(held);
        assert!(
            reschedule
                .await
                .expect("join foreground reschedule")
                .expect("foreground reschedule should recover")
        );
        background
            .await
            .expect("join background heartbeat")
            .expect("background heartbeat should finish");

        let (status, runtime_owner_id, lease_heartbeat_at): (
            String,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, runtime_owner_id, lease_heartbeat_at FROM job_tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load rescheduled task");
        assert_eq!(status, STATUS_QUEUED);
        assert_eq!(runtime_owner_id, None);
        assert_eq!(lease_heartbeat_at, None);
        let stale_transition_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM job_task_events WHERE task_id = ? AND event_type = 'task.recovered_failed'",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("count stale transitions");
        assert_eq!(stale_transition_count, 0);
    }

    #[tokio::test]
    async fn job_task_finalize_keeps_foreground_priority_under_writer_pressure() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        let task_id = "foreground-finalize-pressure-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query(
            "UPDATE job_tasks SET runtime_owner_id = ?, lease_heartbeat_at = ? WHERE id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .bind(Utc::now().to_rfc3339())
        .bind(task_id)
        .execute(&pool)
        .await
        .expect("seed task owner");

        let held = state
            .sqlite_writer
            .acquire_with_priority(
                "job_task_finalize_hold",
                crate::sqlite_write::SqliteWritePriority::Foreground,
            )
            .await
            .expect("hold sqlite writer");
        let background = {
            let state = state.clone();
            tokio::spawn(async move {
                state
                    .sqlite_writer
                    .write("job_task_heartbeat", move |_| async move {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        Ok::<_, anyhow::Error>(())
                    })
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_background == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background heartbeat should wait behind writer pressure");

        let finalize = {
            let state = state.clone();
            let runtime_owner_id = state.runtime_owner_id.clone();
            tokio::spawn(async move {
                finalize_task_if_owned(
                    state.as_ref(),
                    task_id,
                    STATUS_SUCCEEDED,
                    Some(json!({"ok": true})),
                    None,
                    runtime_owner_id.as_str(),
                )
                .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_foreground == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("foreground finalize should be registered");
        let status = state.sqlite_writer.runtime_status();
        assert_eq!(status.waiting_foreground, 1);
        assert!(status.waiting_background <= 1);
        drop(held);
        assert!(
            finalize
                .await
                .expect("join foreground finalize")
                .expect("foreground finalize should recover")
        );
        background
            .await
            .expect("join background heartbeat")
            .expect("background heartbeat should finish");

        let (status, runtime_owner_id, lease_heartbeat_at, result_json): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, runtime_owner_id, lease_heartbeat_at, result_json FROM job_tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load finalized task");
        assert_eq!(status, STATUS_SUCCEEDED);
        assert_eq!(runtime_owner_id, None);
        assert_eq!(lease_heartbeat_at, None);
        assert_eq!(result_json.as_deref(), Some(r#"{"ok":true}"#));
        let stale_transition_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM job_task_events WHERE task_id = ? AND event_type = 'task.recovered_failed'",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("count stale transitions");
        assert_eq!(stale_transition_count, 0);
    }

    #[tokio::test]
    async fn task_sse_response_resumes_after_last_event_id() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "sse-resume-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_SUCCEEDED,
            0,
        )
        .await;

        for (event_id, payload) in [
            ("sse-event-1", r#"{"stage":"star_refreshed"}"#),
            ("sse-event-2", r#"{"stage":"release_summary"}"#),
        ] {
            sqlx::query(
                r#"
                INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                VALUES (?, ?, 'task.progress', ?, ?)
                "#,
            )
            .bind(event_id)
            .bind(task_id)
            .bind(payload)
            .bind("2026-03-06T00:00:01Z")
            .execute(&pool)
            .await
            .expect("insert task event");
        }
        sqlx::query(
            r#"
            INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
            VALUES (?, ?, 'task.completed', ?, ?)
            "#,
        )
        .bind("sse-event-terminal")
        .bind(task_id)
        .bind(r#"{"status":"succeeded"}"#)
        .bind("2026-03-06T00:00:01Z")
        .execute(&pool)
        .await
        .expect("insert terminal task event");

        let initial_body = to_bytes(
            task_sse_response(state.clone(), task_id.to_owned(), None).into_body(),
            usize::MAX,
        )
        .await
        .expect("collect initial SSE response");
        let initial_text = String::from_utf8(initial_body.to_vec()).expect("valid SSE body");
        assert_eq!(
            sse_event_ids(&initial_text),
            vec!["sse-event-1", "sse-event-2", "sse-event-terminal"]
        );

        let resumed_body = to_bytes(
            task_sse_response(state, task_id.to_owned(), Some("sse-event-1".to_owned()))
                .into_body(),
            usize::MAX,
        )
        .await
        .expect("collect resumed SSE response");
        let resumed_text = String::from_utf8(resumed_body.to_vec()).expect("valid SSE body");
        assert_eq!(
            sse_event_ids(&resumed_text),
            vec!["sse-event-2", "sse-event-terminal"]
        );
    }

    #[tokio::test]
    async fn task_sse_response_replays_from_start_for_unknown_or_foreign_cursor() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "sse-fallback-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_SUCCEEDED,
            0,
        )
        .await;
        seed_task(
            &pool,
            "sse-other-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_SUCCEEDED,
            1,
        )
        .await;

        for (event_id, task) in [
            ("sse-fallback-event-1", task_id),
            ("sse-fallback-event-2", task_id),
            ("sse-foreign-event", "sse-other-task"),
        ] {
            sqlx::query(
                r#"
                INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                VALUES (?, ?, 'task.progress', '{}', ?)
                "#,
            )
            .bind(event_id)
            .bind(task)
            .bind("2026-03-06T00:00:01Z")
            .execute(&pool)
            .await
            .expect("insert task event");
        }
        sqlx::query(
            r#"
            INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
            VALUES (?, ?, 'task.completed', ?, ?)
            "#,
        )
        .bind("sse-fallback-event-terminal")
        .bind(task_id)
        .bind(r#"{"status":"succeeded"}"#)
        .bind("2026-03-06T00:00:01Z")
        .execute(&pool)
        .await
        .expect("insert terminal fallback event");

        for cursor in [
            Some("missing".to_owned()),
            Some("sse-foreign-event".to_owned()),
        ] {
            let body = to_bytes(
                task_sse_response(state.clone(), task_id.to_owned(), cursor).into_body(),
                usize::MAX,
            )
            .await
            .expect("collect fallback SSE response");
            let text = String::from_utf8(body.to_vec()).expect("valid SSE body");
            assert_eq!(
                sse_event_ids(&text),
                vec![
                    "sse-fallback-event-1",
                    "sse-fallback-event-2",
                    "sse-fallback-event-terminal"
                ]
            );
        }
    }

    #[tokio::test]
    async fn task_sse_response_flushes_late_terminal_event_once() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "sse-late-terminal-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_SUCCEEDED,
            0,
        )
        .await;

        sqlx::query(
            r#"
            INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
            VALUES (?, ?, 'task.progress', ?, ?)
            "#,
        )
        .bind("sse-terminal-before-flush")
        .bind(task_id)
        .bind(r#"{"stage":"release_summary"}"#)
        .bind("2026-03-06T00:00:01Z")
        .execute(&pool)
        .await
        .expect("insert initial terminal event");

        let mut stream = task_sse_response(state, task_id.to_owned(), None)
            .into_body()
            .into_data_stream();
        let first_chunk = stream
            .next()
            .await
            .expect("initial terminal event chunk")
            .expect("read initial terminal event chunk");

        sqlx::query(
            r#"
            INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
            VALUES (?, ?, 'task.completed', ?, ?)
            "#,
        )
        .bind("sse-late-terminal-event")
        .bind(task_id)
        .bind(r#"{"status":"succeeded"}"#)
        .bind("2026-03-06T00:00:01Z")
        .execute(&pool)
        .await
        .expect("insert late terminal event");

        let mut body = first_chunk.to_vec();
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.expect("read terminal SSE chunk"));
        }

        let text = String::from_utf8(body).expect("valid SSE body");
        assert_eq!(
            sse_event_ids(&text),
            vec!["sse-terminal-before-flush", "sse-late-terminal-event"]
        );
    }

    #[tokio::test]
    async fn task_sse_response_flushes_terminal_event_after_multiple_pages() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "sse-long-terminal-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_SUCCEEDED,
            0,
        )
        .await;

        for index in 0..205 {
            sqlx::query(
                r#"
                INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                VALUES (?, ?, 'task.progress', '{}', ?)
                "#,
            )
            .bind(format!("sse-long-event-{index:03}"))
            .bind(task_id)
            .bind("2026-03-06T00:00:01Z")
            .execute(&pool)
            .await
            .expect("insert long-history task event");
        }
        sqlx::query(
            r#"
            INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
            VALUES (?, ?, 'task.completed', ?, ?)
            "#,
        )
        .bind("sse-long-terminal-event")
        .bind(task_id)
        .bind(r#"{"status":"succeeded"}"#)
        .bind("2026-03-06T00:00:01Z")
        .execute(&pool)
        .await
        .expect("insert long-history terminal event");

        let body = to_bytes(
            task_sse_response(state, task_id.to_owned(), None).into_body(),
            usize::MAX,
        )
        .await
        .expect("collect long-history SSE response");
        let text = String::from_utf8(body.to_vec()).expect("valid long-history SSE body");
        let ids = sse_event_ids(&text);
        assert_eq!(ids.len(), 206);
        assert_eq!(ids.first(), Some(&"sse-long-event-000"));
        assert_eq!(ids.get(204), Some(&"sse-long-event-204"));
        assert_eq!(ids.last(), Some(&"sse-long-terminal-event"));
    }

    #[tokio::test]
    async fn task_sse_response_recognizes_canceled_and_recovered_terminal_events() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        for (index, (task_id, event_type, status)) in [
            ("sse-canceled-task", "task.canceled", STATUS_CANCELED),
            ("sse-recovered-task", "task.recovered_failed", STATUS_FAILED),
        ]
        .into_iter()
        .enumerate()
        {
            seed_task(
                &pool,
                task_id,
                crate::postgres_tasks::TASK_SYNC_RELEASES,
                status,
                index as i64,
            )
            .await;
            sqlx::query(
                r#"
                INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
                VALUES (?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("{task_id}-event"))
            .bind(task_id)
            .bind(event_type)
            .bind(format!(r#"{{"task_id":"{task_id}","status":"{status}"}}"#))
            .bind("2026-03-06T00:00:01Z")
            .execute(&pool)
            .await
            .expect("insert non-completed terminal event");

            let body = to_bytes(
                task_sse_response(state.clone(), task_id.to_owned(), None).into_body(),
                usize::MAX,
            )
            .await
            .expect("collect non-completed terminal SSE response");
            let text = String::from_utf8(body.to_vec()).expect("valid SSE body");
            let expected_id = format!("{task_id}-event");
            assert_eq!(sse_event_ids(&text), vec![expected_id.as_str()]);
        }
    }

    #[tokio::test]
    async fn requester_singleton_reuses_distinct_webhook_operations() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            "INSERT INTO users (id, github_user_id, login, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind("webhook-user")
        .bind(9001_i64)
        .bind("webhook-user")
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert webhook user");
        let build_task = |operation: &str, repo_id: Option<i64>| NewTask {
            task_type: "webhook.push.manage".to_owned(),
            payload: json!({
                "user_id": "webhook-user",
                "operation": operation,
                "repo_id": repo_id,
            }),
            source: "test".to_owned(),
            requested_by: Some("webhook-user".to_owned()),
            parent_task_id: None,
        };

        let first =
            enqueue_singleton_task_for_requester(state.as_ref(), build_task("register", Some(1)))
                .await
                .expect("enqueue first task");
        let reused =
            enqueue_singleton_task_for_requester(state.as_ref(), build_task("register", Some(1)))
                .await
                .expect("reuse identical task");
        let other_repo =
            enqueue_singleton_task_for_requester(state.as_ref(), build_task("register", Some(2)))
                .await
                .expect("enqueue other repo task");
        let delete =
            enqueue_singleton_task_for_requester(state.as_ref(), build_task("delete", None))
                .await
                .expect("enqueue delete task");

        assert_eq!(first.task_id, reused.task_id);
        assert_eq!(first.task_id, other_repo.task_id);
        assert_eq!(first.task_id, delete.task_id);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM job_tasks WHERE requested_by = 'webhook-user'",
            )
            .fetch_one(&pool)
            .await
            .expect("count webhook tasks"),
            1
        );
    }

    #[tokio::test]
    async fn queued_webhook_cancel_requests_boundary_reschedule() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_011, "queued-webhook-cancel").await;
        let task = enqueue_task(
            state.as_ref(),
            NewTask {
                task_type: TASK_WEBHOOK_PUSH_MANAGE.to_owned(),
                payload: json!({
                    "user_id": "90011",
                    "operation": "reconcile",
                    "repo_id": null,
                }),
                source: "test".to_owned(),
                requested_by: Some("90011".to_owned()),
                parent_task_id: None,
            },
        )
        .await
        .expect("enqueue webhook task");

        assert_eq!(
            cancel_task(state.as_ref(), &task.task_id)
                .await
                .expect("request queued webhook cancellation"),
            STATUS_QUEUED
        );
        let row = sqlx::query_as::<_, (String, i64)>(
            "SELECT status, cancel_requested FROM job_tasks WHERE id = ?",
        )
        .bind(&task.task_id)
        .fetch_one(&pool)
        .await
        .expect("load queued webhook task");
        assert_eq!(row, (STATUS_QUEUED.to_owned(), 1));
    }

    #[test]
    fn current_subscription_schedule_key_uses_configured_minute_buckets() {
        let on_the_hour = Utc
            .with_ymd_and_hms(2026, 3, 6, 14, 5, 12)
            .single()
            .expect("valid datetime");
        let on_the_half_hour = Utc
            .with_ymd_and_hms(2026, 3, 6, 14, 45, 59)
            .single()
            .expect("valid datetime");

        assert_eq!(
            current_subscription_schedule_key(on_the_hour, 10),
            "interval:10:1772805600"
        );
        assert_eq!(
            current_subscription_schedule_key(on_the_half_hour, 10),
            "interval:10:1772808000"
        );
    }

    #[tokio::test]
    async fn subscription_scheduler_waits_for_saved_interval_boundary_without_backfill() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        crate::admin_runtime::update_sync_auto_fetch_interval_minutes(&pool, 30)
            .await
            .expect("seed subscription interval");
        sqlx::query(
            "UPDATE admin_runtime_settings SET sync_auto_fetch_effective_at = ? WHERE id = 1",
        )
        .bind("2026-03-06T10:30:00Z")
        .execute(&pool)
        .await
        .expect("seed subscription effective boundary");

        let before_boundary = enqueue_subscription_run_if_due(
            state.as_ref(),
            Utc.with_ymd_and_hms(2026, 3, 6, 10, 29, 59)
                .single()
                .expect("valid pre-boundary time"),
        )
        .await
        .expect("pre-boundary scheduler check");
        assert!(before_boundary.is_none());

        let at_boundary = enqueue_subscription_run_if_due(
            state.as_ref(),
            Utc.with_ymd_and_hms(2026, 3, 6, 10, 30, 0)
                .single()
                .expect("valid boundary time"),
        )
        .await
        .expect("boundary scheduler check")
        .expect("boundary task");
        let payload =
            sqlx::query_scalar::<_, String>("SELECT payload_json FROM job_tasks WHERE id = ?")
                .bind(at_boundary)
                .fetch_one(&pool)
                .await
                .expect("load boundary task payload");
        let payload: Value = serde_json::from_str(&payload).expect("parse boundary payload");
        assert_eq!(payload["interval_minutes"], json!(30));
        let effective_at: Option<String> = sqlx::query_scalar(
            "SELECT sync_auto_fetch_effective_at FROM admin_runtime_settings WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .expect("load cleared effective boundary");
        assert!(effective_at.is_none());
    }

    #[tokio::test]
    async fn scheduler_in_flight_query_uses_status_first_index() {
        let pool = setup_pool().await;
        let plan_rows = sqlx::query(&format!("EXPLAIN QUERY PLAN {TASK_TYPE_RUN_IN_FLIGHT_SQL}"))
            .bind(STATUS_QUEUED)
            .bind(STATUS_RUNNING)
            .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
            .fetch_all(&pool)
            .await
            .expect("load scheduler in-flight query plan");

        let details = plan_rows
            .iter()
            .map(|row| row.get::<String, _>(3))
            .collect::<Vec<_>>();
        assert!(
            details
                .iter()
                .any(|detail| detail.contains("idx_job_tasks_status_created_at")),
            "scheduler in-flight query must use the existing status-first index: {details:?}"
        );
        assert!(
            !details
                .iter()
                .any(|detail| detail.contains("idx_job_tasks_task_type_created_at")),
            "scheduler in-flight query must not fall back to the task-type history index: {details:?}"
        );
    }

    #[tokio::test]
    async fn scheduler_in_flight_query_stays_bounded_with_historical_tasks() {
        let pool =
            setup_pool_with_max_connections_and_wal(4, std::time::Duration::from_millis(25)).await;
        sqlx::query(
            r#"
            WITH RECURSIVE sequence(value) AS (
                SELECT 0
                UNION ALL
                SELECT value + 1 FROM sequence WHERE value < 20_000
            )
            INSERT INTO job_tasks (
              id, task_type, status, source, payload_json, created_at, updated_at
            )
            SELECT
              printf('scheduler-fixture-%05d', value),
              'scheduler.fixture',
              CASE WHEN value % 2 = 0 THEN 'queued' ELSE 'succeeded' END,
              'test',
              '{}',
              printf('2026-03-06T00:%02d:%02dZ', (value / 60) % 60, value % 60),
              printf('2026-03-06T00:%02d:%02dZ', (value / 60) % 60, value % 60)
            FROM sequence
            "#,
        )
        .execute(&pool)
        .await
        .expect("seed historical scheduler tasks");
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, payload_json, created_at, updated_at
            ) VALUES ('scheduler-fixture-target', ?, ?, 'test', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')
            "#,
        )
        .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
        .bind(STATUS_QUEUED)
        .execute(&pool)
        .await
        .expect("seed target scheduler task");

        let mut samples = Vec::with_capacity(25);
        for _ in 0..25 {
            let started = std::time::Instant::now();
            let exists = sqlx::query_scalar::<_, i64>(TASK_TYPE_RUN_IN_FLIGHT_SQL)
                .bind(STATUS_QUEUED)
                .bind(STATUS_RUNNING)
                .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
                .fetch_one(&pool)
                .await
                .expect("run scheduler in-flight query");
            assert_eq!(exists, 1);
            samples.push(started.elapsed());
        }
        samples.sort_unstable();
        let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        eprintln!("scheduler in-flight query p95: {} ms", p95.as_millis());
        assert!(
            p95 <= std::time::Duration::from_millis(250),
            "scheduler in-flight query p95 exceeded budget: {p95:?}"
        );
    }

    #[tokio::test]
    async fn scheduler_rollback_releases_writer_connection_for_reuse() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        sqlx::query(
            "CREATE TABLE scheduler_rollback_probe (id INTEGER PRIMARY KEY, value TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .expect("create scheduler rollback probe");

        let (permit, mut tx) = state
            .sqlite_writer
            .begin_immediate(&pool, "scheduler_rollback_probe")
            .await
            .expect("begin scheduler rollback transaction");
        sqlx::query("INSERT INTO scheduler_rollback_probe (id, value) VALUES (1, 'rolled back')")
            .execute(&mut **tx.as_transaction_mut())
            .await
            .expect("insert rollback probe row");
        let query_error = match sqlx::query("SELECT * FROM scheduler_rollback_probe_missing")
            .fetch_one(&mut **tx.as_transaction_mut())
            .await
        {
            Ok(_) => panic!("missing probe query must fail"),
            Err(error) => error,
        };
        let error = rollback_scheduler_dispatch(
            tx,
            anyhow::Error::new(query_error).context("forced scheduler query interruption"),
        )
        .await;
        drop(permit);
        assert!(
            error
                .to_string()
                .contains("forced scheduler query interruption")
        );

        let rolled_back_count =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM scheduler_rollback_probe")
                .fetch_one(&pool)
                .await
                .expect("count rolled back probe rows");
        assert_eq!(rolled_back_count, 0);

        let (permit, mut tx) = state
            .sqlite_writer
            .begin_immediate(&pool, "scheduler_rollback_probe_reuse")
            .await
            .expect("reuse writer after scheduler rollback");
        sqlx::query("INSERT INTO scheduler_rollback_probe (id, value) VALUES (2, 'committed')")
            .execute(&mut **tx.as_transaction_mut())
            .await
            .expect("insert after scheduler rollback");
        tx.commit().await.expect("commit after scheduler rollback");
        drop(permit);

        let committed_count =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM scheduler_rollback_probe")
                .fetch_one(&pool)
                .await
                .expect("count committed probe rows");
        assert_eq!(committed_count, 1);
    }

    #[tokio::test]
    async fn scheduler_dispatch_rolls_back_task_event_and_marker_together() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            CREATE TRIGGER scheduler_rollback_abort_marker
            BEFORE INSERT ON scheduled_task_dispatch_state
            BEGIN
              SELECT RAISE(ABORT, 'forced scheduler marker failure');
            END
            "#,
        )
        .execute(&pool)
        .await
        .expect("create scheduler marker failure trigger");

        let result = dispatch_scheduled_task_atomic(
            state.as_ref(),
            "scheduler-rollback-test",
            "schedule-key-1",
            NewTask {
                task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS.to_owned(),
                payload: json!({"source": "rollback-test"}),
                source: "scheduler".to_owned(),
                requested_by: None,
                parent_task_id: None,
            },
            ScheduledDispatchPolicy::SkipActiveSubscription,
            false,
            None,
        )
        .await;
        let error = result.expect_err("marker failure must abort scheduler dispatch");
        assert!(
            format!("{error:#}").contains("forced scheduler marker failure"),
            "unexpected scheduler rollback error: {error:#}"
        );

        let task_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND source = 'scheduler'",
        )
        .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
        .fetch_one(&pool)
        .await
        .expect("count rolled back scheduler tasks");
        assert_eq!(task_count, 0);

        let event_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM job_task_events")
            .fetch_one(&pool)
            .await
            .expect("count rolled back scheduler events");
        assert_eq!(event_count, 0);

        let marker_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind("scheduler-rollback-test")
        .fetch_one(&pool)
        .await
        .expect("count rolled back scheduler markers");
        assert_eq!(marker_count, 0);
    }

    #[tokio::test]
    async fn concurrent_subscription_ticks_commit_one_task_and_marker() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        crate::admin_runtime::update_sync_auto_fetch_interval_minutes(&pool, 30)
            .await
            .expect("seed subscription interval");
        sqlx::query(
            "UPDATE admin_runtime_settings SET sync_auto_fetch_effective_at = ? WHERE id = 1",
        )
        .bind("2026-03-06T10:30:00Z")
        .execute(&pool)
        .await
        .expect("seed subscription effective boundary");
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 10, 30, 0)
            .single()
            .expect("valid scheduler time");
        let mut handles = Vec::new();
        for _ in 0..8 {
            let state = state.clone();
            handles.push(tokio::spawn(async move {
                enqueue_subscription_run_if_due(state.as_ref(), now).await
            }));
        }
        for handle in handles {
            let result = handle.await.expect("join concurrent scheduler tick");
            if let Err(error) = result {
                assert!(
                    error
                        .to_string()
                        .contains("background writer admission denied"),
                    "unexpected scheduler error: {error:#}"
                );
            }
        }

        let task_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND source = 'scheduler'",
        )
        .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
        .fetch_one(&pool)
        .await
        .expect("count subscription tasks");
        assert_eq!(task_count, 1);
        let marker = sqlx::query_as::<_, (String, String)>(
            "SELECT last_dispatch_key, last_task_id FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(SUBSCRIPTION_SCHEDULE_NAME)
        .fetch_one(&pool)
        .await
        .expect("read subscription dispatch marker");
        assert_eq!(marker.0, current_subscription_schedule_key(now, 30));
        let marker_task_count =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM job_tasks WHERE id = ?")
                .bind(marker.1)
                .fetch_one(&pool)
                .await
                .expect("count marker task");
        assert_eq!(marker_task_count, 1);
    }

    #[tokio::test]
    async fn scheduler_dispatch_coalesces_while_shared_lane_is_in_flight() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        crate::admin_runtime::update_sync_auto_fetch_interval_minutes(&pool, 30)
            .await
            .expect("seed subscription interval");
        sqlx::query(
            "UPDATE admin_runtime_settings SET sync_auto_fetch_effective_at = ? WHERE id = 1",
        )
        .bind("2026-03-06T10:30:00Z")
        .execute(&pool)
        .await
        .expect("seed subscription effective boundary");
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 10, 30, 0)
            .single()
            .expect("valid scheduler time");
        let held_lane = state
            .sqlite_writer
            .try_begin_background_lane(SCHEDULER_DISPATCH_LANE)
            .expect("reserve shared scheduler lane");

        let deferred = enqueue_subscription_run_if_due(state.as_ref(), now)
            .await
            .expect("coalesced scheduler tick");
        assert!(deferred.is_none());
        let task_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND source = 'scheduler'",
        )
        .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
        .fetch_one(&pool)
        .await
        .expect("count deferred subscription tasks");
        assert_eq!(task_count, 0);

        drop(held_lane);
        let dispatched = enqueue_subscription_run_if_due(state.as_ref(), now)
            .await
            .expect("retry scheduler tick")
            .expect("subscription task after lane release");
        let marker_task_id = sqlx::query_scalar::<_, String>(
            "SELECT last_task_id FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(SUBSCRIPTION_SCHEDULE_NAME)
        .fetch_one(&pool)
        .await
        .expect("load dispatched subscription marker");
        assert_eq!(marker_task_id, dispatched);
    }

    #[tokio::test]
    async fn scheduler_dispatch_pressure_preserves_foreground_writer() {
        let pool =
            setup_pool_with_max_connections_and_wal(4, std::time::Duration::from_millis(25)).await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 902, "scheduler-pressure").await;
        crate::admin_runtime::update_sync_auto_fetch_interval_minutes(&pool, 30)
            .await
            .expect("seed scheduler pressure interval");
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 10, 30, 0)
            .single()
            .expect("valid scheduler pressure time");
        sqlx::query(
            "UPDATE admin_runtime_settings SET sync_auto_fetch_effective_at = ? WHERE id = 1",
        )
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed scheduler pressure effective boundary");

        let external_lock = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("hold external sqlite writer lock");
        let scheduler_tasks = (0..8)
            .map(|_| {
                let state = state.clone();
                tokio::spawn(
                    async move { enqueue_subscription_run_if_due(state.as_ref(), now).await },
                )
            })
            .collect::<Vec<_>>();

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let status = state.sqlite_writer.runtime_status();
                if status.background_admitted > 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("scheduler dispatch should enter the shared writer lane");

        let foreground_pool = pool.clone();
        let foreground_state = state.clone();
        let foreground_task = tokio::spawn(async move {
            foreground_state
                .sqlite_writer
                .write_foreground("scheduler_pressure_foreground", |_| {
                    let foreground_pool = foreground_pool.clone();
                    async move {
                        sqlx::query(
                            "UPDATE users SET updated_at = CURRENT_TIMESTAMP WHERE id = '902'",
                        )
                        .execute(&foreground_pool)
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    }
                })
                .await
        });

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if state.sqlite_writer.runtime_status().waiting_foreground > 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("foreground writer should wait behind the external sqlite lock");

        external_lock
            .rollback()
            .await
            .expect("release external sqlite writer lock");
        foreground_task
            .await
            .expect("join foreground scheduler pressure task")
            .expect("foreground writer should succeed after lock release");

        let mut committed_dispatches = 0usize;
        for task in scheduler_tasks {
            match task.await.expect("join scheduler pressure task") {
                Ok(Some(_)) => committed_dispatches += 1,
                Ok(None) => {}
                Err(error) => {
                    let error_chain = format!("{error:#}");
                    assert!(
                        !error_chain.contains("database is locked"),
                        "scheduler pressure must not leak raw sqlite lock errors: {error_chain}"
                    );
                }
            }
        }
        if committed_dispatches == 0 {
            let retry_task = enqueue_subscription_run_if_due(state.as_ref(), now)
                .await
                .expect("scheduler should retry after foreground pressure clears")
                .expect("scheduler should eventually commit after pressure clears");
            committed_dispatches = 1;
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM job_tasks WHERE id = ?")
                    .bind(retry_task)
                    .fetch_one(&pool)
                    .await
                    .expect("count retried scheduler task"),
                1
            );
        }
        assert!(
            committed_dispatches <= 1,
            "shared scheduler admission must commit at most one task"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND source = 'scheduler'",
            )
            .bind(crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
            .fetch_one(&pool)
            .await
            .expect("count scheduler pressure tasks"),
            i64::try_from(committed_dispatches).expect("dispatch count fits i64")
        );
    }

    #[tokio::test]
    async fn star_scheduler_runs_delta_before_queuing_a_reconciliation_slice() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 601, "star-scheduler").await;
        let encrypted = state
            .encryption_key
            .encrypt_str("test-token")
            .expect("encrypt github access token");
        sqlx::query(
            r#"
            INSERT INTO github_connections (
              id,
              user_id,
              github_user_id,
              login,
              access_token_ciphertext,
              access_token_nonce,
              scopes,
              linked_at,
              updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("star-scheduler-connection")
        .bind("601")
        .bind(40_601_i64)
        .bind("star-scheduler")
        .bind(encrypted.ciphertext)
        .bind(encrypted.nonce)
        .bind("read:user")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-06T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed github connection");
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 10, 0, 0)
            .single()
            .expect("valid scheduler time");

        let first = enqueue_star_sync_runs_if_due(state.as_ref(), now)
            .await
            .expect("enqueue initial star work");
        assert_eq!(first.len(), 1);
        let first_type =
            sqlx::query_scalar::<_, String>("SELECT task_type FROM job_tasks WHERE id = ?")
                .bind(first[0].as_str())
                .fetch_one(&pool)
                .await
                .expect("load delta task type");
        assert_eq!(first_type, TASK_SYNC_STARRED_DELTA);

        sqlx::query("UPDATE job_tasks SET status = ?, finished_at = ? WHERE id = ?")
            .bind(STATUS_SUCCEEDED)
            .bind(now.to_rfc3339())
            .bind(first[0].as_str())
            .execute(&pool)
            .await
            .expect("complete delta task");

        let (r1, r2, r3, r4, r5, r6, r7, r8) = tokio::join!(
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
            enqueue_star_sync_runs_if_due(state.as_ref(), now + Duration::seconds(20)),
        );
        let mut reconciliation_tasks = Vec::new();
        for result in [r1, r2, r3, r4, r5, r6, r7, r8] {
            match result {
                Ok(task_ids) => reconciliation_tasks.extend(task_ids),
                Err(error) => assert!(
                    crate::sqlite_write::is_sqlite_background_admission_error(error.as_ref()),
                    "unexpected reconciliation dispatch error: {error:#}"
                ),
            }
        }
        assert_eq!(reconciliation_tasks.len(), 1);
        let second_type =
            sqlx::query_scalar::<_, String>("SELECT task_type FROM job_tasks WHERE id = ?")
                .bind(reconciliation_tasks[0].as_str())
                .fetch_one(&pool)
                .await
                .expect("load reconciliation task type");
        assert_eq!(second_type, TASK_SYNC_STARRED_RECONCILE);
        let active_epochs = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM star_sync_epochs WHERE status = 'queued'",
        )
        .fetch_one(&pool)
        .await
        .expect("count active star epochs");
        assert_eq!(active_epochs, 1);
        let dispatch_marker = sqlx::query_as::<_, (String, String)>(
            "SELECT last_dispatch_key, last_task_id FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(format!(
            "{STAR_SYNC_RECONCILE_SCHEDULE_NAME_PREFIX}:star-scheduler-connection"
        ))
        .fetch_one(&pool)
        .await
        .expect("load reconciliation dispatch marker");
        assert!(dispatch_marker.0.starts_with("epoch:"));
        assert_eq!(dispatch_marker.1, reconciliation_tasks[0]);
    }

    #[tokio::test]
    async fn star_scheduler_links_delta_marker_to_orphaned_active_task() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 602, "star-orphan-marker").await;
        let encrypted = state
            .encryption_key
            .encrypt_str("test-token")
            .expect("encrypt github access token");
        sqlx::query(
            r#"
            INSERT INTO github_connections (
              id, user_id, github_user_id, login, access_token_ciphertext,
              access_token_nonce, scopes, linked_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("star-orphan-connection")
        .bind("602")
        .bind(40_602_i64)
        .bind("star-orphan-marker")
        .bind(encrypted.ciphertext)
        .bind(encrypted.nonce)
        .bind("read:user")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-06T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed orphan marker github connection");
        seed_task(
            &pool,
            "star-orphan-active",
            TASK_SYNC_STARRED_DELTA,
            STATUS_QUEUED,
            1,
        )
        .await;
        sqlx::query("UPDATE job_tasks SET payload_json = ? WHERE id = 'star-orphan-active'")
            .bind(
                json!({
                    "user_id": "602",
                    "github_connection_id": "star-orphan-connection",
                    "trigger": "schedule",
                })
                .to_string(),
            )
            .execute(&pool)
            .await
            .expect("attach orphan active task connection");

        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 10, 0, 0)
            .single()
            .expect("valid orphan marker scheduler time");
        let dispatched = enqueue_star_sync_runs_if_due(state.as_ref(), now)
            .await
            .expect("coalesce orphan active star task");
        assert!(dispatched.is_empty());

        let marker = sqlx::query_as::<_, (String, String)>(
            "SELECT last_dispatch_key, last_task_id FROM scheduled_task_dispatch_state WHERE schedule_name = ?",
        )
        .bind(format!(
            "{STAR_SYNC_DELTA_SCHEDULE_NAME_PREFIX}:star-orphan-connection"
        ))
        .fetch_one(&pool)
        .await
        .expect("read linked orphan marker");
        assert_eq!(marker.0, current_star_sync_delta_schedule_key(now, 30));
        assert_eq!(marker.1, "star-orphan-active");
        let task_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM job_tasks WHERE id = 'star-orphan-active'",
        )
        .fetch_one(&pool)
        .await
        .expect("count orphan active task");
        assert_eq!(task_count, 1);
    }

    #[test]
    fn current_recent_failures_retry_schedule_key_uses_configured_minute_buckets() {
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 14, 15, 59)
            .single()
            .expect("valid datetime");

        assert_eq!(
            current_recent_failures_retry_schedule_key(now, 10),
            "interval:10:1772806200"
        );
        assert_eq!(
            current_recent_failures_retry_schedule_key(now, 0),
            "interval:1:1772806500"
        );
    }

    #[test]
    fn payload_slot_hour_key_prefers_enqueued_hour_key() {
        let fallback_now = Utc
            .with_ymd_and_hms(2026, 4, 13, 10, 45, 0)
            .single()
            .expect("valid datetime");

        assert_eq!(
            payload_slot_hour_key(
                &json!({
                    "hour_utc": 9,
                    "hour_key": "2026-04-13T09",
                }),
                None,
                fallback_now,
            ),
            "2026-04-13T09"
        );
        assert_eq!(
            payload_slot_hour_key(&json!({ "hour_utc": 10 }), None, fallback_now),
            "2026-04-13T10"
        );
    }

    #[test]
    fn payload_slot_hour_key_reconstructs_legacy_slot_from_task_created_at() {
        let fallback_now = Utc
            .with_ymd_and_hms(2026, 4, 13, 10, 45, 0)
            .single()
            .expect("valid datetime");

        assert_eq!(
            payload_slot_hour_key(
                &json!({ "hour_utc": 9 }),
                Some("2026-04-12T09:00:03Z"),
                fallback_now,
            ),
            "2026-04-12T09"
        );
    }

    #[test]
    fn payload_slot_reference_utc_uses_enqueued_hour_key() {
        let fallback_now = Utc
            .with_ymd_and_hms(2026, 4, 13, 10, 45, 27)
            .single()
            .expect("valid datetime");

        assert_eq!(
            payload_slot_reference_utc(
                &json!({
                    "hour_utc": 9,
                    "hour_key": "2026-04-12T09",
                }),
                None,
                fallback_now,
            ),
            Utc.with_ymd_and_hms(2026, 4, 12, 9, 0, 0)
                .single()
                .expect("valid datetime")
        );
        assert_eq!(
            payload_slot_reference_utc(&json!({ "hour_utc": 10 }), None, fallback_now),
            Utc.with_ymd_and_hms(2026, 4, 13, 10, 0, 0)
                .single()
                .expect("valid datetime")
        );
    }

    #[test]
    fn payload_slot_reference_utc_uses_task_created_at_for_legacy_payload() {
        let fallback_now = Utc
            .with_ymd_and_hms(2026, 4, 13, 10, 45, 27)
            .single()
            .expect("valid datetime");

        assert_eq!(
            payload_slot_reference_utc(
                &json!({ "hour_utc": 9 }),
                Some("2026-04-12T09:00:03Z"),
                fallback_now,
            ),
            Utc.with_ymd_and_hms(2026, 4, 12, 9, 0, 0)
                .single()
                .expect("valid datetime")
        );
    }

    #[tokio::test]
    async fn enqueue_hour_slot_if_due_snapshots_due_users_into_payload() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-04-13T00:00:00Z";

        crate::admin_runtime::update_daily_brief_schedule_local_time(
            &pool,
            &state.config,
            NaiveTime::from_hms_opt(8, 0, 0).expect("valid schedule"),
        )
        .await
        .expect("set global daily brief schedule");

        sqlx::query(
            r#"
            UPDATE daily_brief_hour_slots
            SET enabled = 1, last_dispatch_at = NULL, updated_at = ?
            WHERE hour_utc = 0
            "#,
        )
        .bind(now)
        .execute(&pool)
        .await
        .expect("enable midnight slot");

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_local_time, daily_brief_time_zone, daily_brief_utc_time,
              last_active_at, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("slot-user")
        .bind(1001_i64)
        .bind("slot-user")
        .bind("08:00")
        .bind("Asia/Shanghai")
        .bind("00:00")
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert slot user");

        let task_id = enqueue_hour_slot_if_due(
            state.as_ref(),
            Utc.with_ymd_and_hms(2026, 4, 13, 0, 0, 0)
                .single()
                .expect("valid datetime"),
        )
        .await
        .expect("enqueue slot task")
        .expect("task id");

        let payload = sqlx::query_scalar::<_, String>(
            r#"
            SELECT payload_json
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load slot task payload");
        let payload: Value = serde_json::from_str(&payload).expect("parse payload");
        let users = payload["users"].as_array().expect("users array");
        assert_eq!(users.len(), 1);
        assert_eq!(payload["hour_key"], json!("2026-04-13T00"));
        assert_eq!(users[0]["user_id"], json!("slot-user"));
        assert_eq!(users[0]["key_date"], json!("2026-04-12"));
        assert_eq!(users[0]["local_boundary"], json!("08:00"));
        assert_eq!(users[0]["scheduled_local_time"], json!("08:00"));
        assert_eq!(users[0]["effective_local_boundary"], json!("00:00"));
        assert_eq!(users[0]["time_zone"], json!("Asia/Shanghai"));
        assert_eq!(
            users[0]["window_start_utc"],
            json!("2026-04-11T16:00:00+00:00")
        );
        assert_eq!(
            users[0]["window_end_utc"],
            json!("2026-04-12T16:00:00+00:00")
        );
    }

    #[tokio::test]
    async fn enqueue_hour_slot_if_due_snapshots_resolved_dst_gap_boundary() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-08T00:00:00Z";

        crate::admin_runtime::update_daily_brief_schedule_local_time(
            &pool,
            &state.config,
            NaiveTime::from_hms_opt(2, 0, 0).expect("valid schedule"),
        )
        .await
        .expect("set dst-gap daily brief schedule");

        sqlx::query(
            r#"
            UPDATE daily_brief_hour_slots
            SET enabled = 1,
                last_dispatch_at = NULL,
                updated_at = ?
            WHERE hour_utc = ?
            "#,
        )
        .bind(now)
        .bind(7_i64)
        .execute(&pool)
        .await
        .expect("reset dst slot");

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_local_time, daily_brief_time_zone, daily_brief_utc_time,
              last_active_at, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("slot-user-dst-gap")
        .bind(1003_i64)
        .bind("slot-user-dst-gap")
        .bind("02:00")
        .bind("America/New_York")
        .bind("07:00")
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert dst-gap user");

        let task_id = enqueue_hour_slot_if_due(
            state.as_ref(),
            Utc.with_ymd_and_hms(2026, 3, 8, 7, 0, 0)
                .single()
                .expect("valid datetime"),
        )
        .await
        .expect("enqueue dst-gap slot task")
        .expect("task id");

        let payload = sqlx::query_scalar::<_, String>(
            r#"
            SELECT payload_json
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind(&task_id)
        .fetch_one(&pool)
        .await
        .expect("load dst-gap slot task payload");
        let payload: Value = serde_json::from_str(&payload).expect("parse payload");
        let users = payload["users"].as_array().expect("users array");
        assert_eq!(users.len(), 1);
        assert_eq!(users[0]["local_boundary"], json!("02:00"));
        assert_eq!(users[0]["scheduled_local_time"], json!("02:00"));
        assert_eq!(users[0]["effective_local_boundary"], json!("00:00"));

        let due_users = load_due_daily_slot_users(
            state.as_ref(),
            &payload,
            Utc.with_ymd_and_hms(2026, 3, 8, 7, 0, 0)
                .single()
                .expect("valid datetime"),
            "2026-03-08T07",
        )
        .await
        .expect("load due users from payload");
        assert_eq!(due_users.len(), 1);
        assert_eq!(due_users[0].preferences.local_time.to_string(), "02:00:00");
        assert_eq!(due_users[0].window.effective_local_boundary, "00:00");
    }

    #[tokio::test]
    async fn execute_daily_slot_task_prefers_payload_snapshots_over_live_user_settings() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-04-13T00:00:00Z";

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_local_time, daily_brief_time_zone, daily_brief_utc_time,
              last_active_at, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("slot-user-live")
        .bind(1002_i64)
        .bind("slot-user-live")
        .bind("08:00")
        .bind("Asia/Shanghai")
        .bind("00:00")
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert live due user");

        seed_task(
            &pool,
            "task-daily-slot-payload-snapshots",
            TASK_BRIEF_DAILY_SLOT,
            STATUS_RUNNING,
            0,
        )
        .await;

        let result = execute_daily_slot_task(
            state.as_ref(),
            "task-daily-slot-payload-snapshots",
            &json!({
                "hour_utc": 0,
                "hour_key": "2026-04-13T00",
                "users": [],
            }),
        )
        .await
        .expect("execute daily slot task");

        assert_eq!(result["total"], json!(0));
        assert_eq!(result["succeeded"], json!(0));
        assert_eq!(result["failed"], json!(0));
    }

    #[test]
    fn scheduled_task_types_include_subscription_sync() {
        assert!(is_scheduled_task_type(TASK_BRIEF_DAILY_SLOT));
        assert!(is_scheduled_task_type(
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS
        ));
        assert!(is_scheduled_task_type(TASK_RETRY_RECENT_FAILURES));
        assert!(is_scheduled_task_type(TASK_WEBHOOK_PUSH_AUDIT));
        assert!(!is_scheduled_task_type("translate.release"));
        assert!(!is_scheduled_task_type(TASK_SUMMARIZE_RELEASE_SMART_BATCH));
    }

    #[tokio::test]
    async fn enqueue_recent_failures_retry_skips_when_previous_run_is_active() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = Utc
            .with_ymd_and_hms(2026, 3, 6, 14, 15, 59)
            .single()
            .expect("valid datetime");

        seed_task(
            &pool,
            "retry-running",
            TASK_RETRY_RECENT_FAILURES,
            STATUS_RUNNING,
            0,
        )
        .await;

        let task_id = enqueue_recent_failures_retry_if_due(state.as_ref(), now)
            .await
            .expect("enqueue retry task")
            .expect("skipped task id");

        let row = sqlx::query(
            r#"
            SELECT status, payload_json, result_json
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind(&task_id)
        .fetch_one(&pool)
        .await
        .expect("load skipped retry task");
        assert_eq!(row.get::<String, _>("status"), super::STATUS_SUCCEEDED);

        let payload: Value =
            serde_json::from_str(&row.get::<String, _>("payload_json")).expect("parse payload");
        assert_eq!(payload["interval_minutes"], json!(10));
        assert_eq!(payload["max_items_per_kind"], json!(100));
        assert_eq!(payload["kind_timeout_seconds"], json!(600));
        assert_eq!(
            payload["order"],
            json!("updated_at DESC, created_at DESC, id DESC")
        );

        let result: Value = serde_json::from_str(
            row.get::<Option<String>, _>("result_json")
                .as_deref()
                .expect("result json"),
        )
        .expect("parse result");
        assert_eq!(result["skipped"], json!(true));
        assert_eq!(result["skip_reason"], json!("previous_run_active"));
        assert_eq!(result["interval_minutes"], json!(10));
        assert_eq!(result["daily_brief"]["kind"], json!("daily_brief"));
        assert_eq!(result["polish"]["kind"], json!("polish"));
        assert_eq!(result["translation"]["kind"], json!("translation"));

        let schedule_key = current_recent_failures_retry_schedule_key(now, 10);
        let dispatch = sqlx::query_as::<_, (String, String)>(
            r#"
            SELECT last_dispatch_key, last_task_id
            FROM scheduled_task_dispatch_state
            WHERE schedule_name = ?
            "#,
        )
        .bind(super::RETRY_RECENT_FAILURES_SCHEDULE_NAME)
        .fetch_one(&pool)
        .await
        .expect("load retry dispatch state");
        assert_eq!(dispatch.0, schedule_key);
        assert_eq!(dispatch.1, task_id);

        let duplicate = enqueue_recent_failures_retry_if_due(state.as_ref(), now)
            .await
            .expect("dedupe retry task");
        assert!(duplicate.is_none());
    }

    #[test]
    fn translate_batch_task_result_json_includes_summary_and_items() {
        let result = super::translate_batch_task_result_json(vec![
            crate::api::TranslateBatchItem {
                id: "101".to_owned(),
                lang: "zh-CN".to_owned(),
                status: "ready".to_owned(),
                title: Some("Ready".to_owned()),
                summary: Some("ok".to_owned()),
                error: None,
                failure_class: None,
            },
            crate::api::TranslateBatchItem {
                id: "102".to_owned(),
                lang: "zh-CN".to_owned(),
                status: "missing".to_owned(),
                title: None,
                summary: None,
                error: Some("missing".to_owned()),
                failure_class: None,
            },
            crate::api::TranslateBatchItem {
                id: "103".to_owned(),
                lang: "zh-CN".to_owned(),
                status: "disabled".to_owned(),
                title: None,
                summary: None,
                error: Some("disabled".to_owned()),
                failure_class: None,
            },
            crate::api::TranslateBatchItem {
                id: "104".to_owned(),
                lang: "zh-CN".to_owned(),
                status: "error".to_owned(),
                title: None,
                summary: None,
                error: Some("boom".to_owned()),
                failure_class: None,
            },
        ]);

        assert_eq!(result["total"], json!(4));
        assert_eq!(result["ready"], json!(1));
        assert_eq!(result["missing"], json!(1));
        assert_eq!(result["disabled"], json!(1));
        assert_eq!(result["error"], json!(1));
        assert_eq!(
            result["items"].as_array().map(Vec::len),
            Some(4),
            "items should remain available for legacy readers"
        );
    }

    #[test]
    fn next_llm_scheduler_stream_event_only_emits_when_max_concurrency_changes() {
        let changed_at = Utc
            .with_ymd_and_hms(2026, 3, 28, 10, 0, 0)
            .single()
            .expect("valid datetime");
        let unchanged_at = Utc
            .with_ymd_and_hms(2026, 3, 28, 10, 1, 0)
            .single()
            .expect("valid datetime");
        let mut last_max_concurrency = 2_i64;

        assert!(
            next_llm_scheduler_stream_event(
                &mut last_max_concurrency,
                crate::ai::LlmSchedulerRuntimeStatus {
                    max_concurrency: 2,
                    available_slots: 0,
                    waiting_calls: 3,
                    in_flight_calls: 2,
                },
                unchanged_at,
            )
            .is_none()
        );

        let payload = next_llm_scheduler_stream_event(
            &mut last_max_concurrency,
            crate::ai::LlmSchedulerRuntimeStatus {
                max_concurrency: 5,
                available_slots: 3,
                waiting_calls: 1,
                in_flight_calls: 2,
            },
            changed_at,
        )
        .expect("scheduler change should emit event");

        assert_eq!(last_max_concurrency, 5);
        assert_eq!(payload.max_concurrency, 5);
        assert_eq!(payload.available_slots, 3);
        assert_eq!(payload.waiting_calls, 1);
        assert_eq!(payload.in_flight_calls, 2);
        assert_eq!(payload.event_type, "llm.scheduler.updated");
        assert_eq!(payload.created_at, "2026-03-28T10:00:00+00:00");
    }

    #[tokio::test]
    async fn claim_next_queued_task_defers_subscription_when_one_is_running() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "sync-running",
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
            STATUS_RUNNING,
            0,
        )
        .await;
        seed_task(
            &pool,
            "sync-queued",
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
            STATUS_QUEUED,
            1,
        )
        .await;
        seed_task(
            &pool,
            "brief-queued",
            TASK_BRIEF_DAILY_SLOT,
            STATUS_QUEUED,
            2,
        )
        .await;

        let claimed = claim_next_queued_task(state.as_ref())
            .await
            .expect("claim queued task")
            .expect("task claimed");
        assert_eq!(claimed.id, "brief-queued");
        assert_eq!(claimed.task_type, TASK_BRIEF_DAILY_SLOT);
    }

    #[tokio::test]
    async fn claim_next_queued_task_defers_recent_failures_retry_when_one_is_running() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "retry-running",
            TASK_RETRY_RECENT_FAILURES,
            STATUS_RUNNING,
            0,
        )
        .await;
        seed_task(
            &pool,
            "retry-queued",
            TASK_RETRY_RECENT_FAILURES,
            STATUS_QUEUED,
            1,
        )
        .await;
        seed_task(
            &pool,
            "brief-queued",
            TASK_BRIEF_DAILY_SLOT,
            STATUS_QUEUED,
            2,
        )
        .await;

        let claimed = claim_next_queued_task(state.as_ref())
            .await
            .expect("claim queued task")
            .expect("task claimed");
        assert_eq!(claimed.id, "brief-queued");
        assert_eq!(claimed.task_type, TASK_BRIEF_DAILY_SLOT);
    }

    #[tokio::test]
    async fn claim_next_queued_task_allows_subscription_when_no_run_is_active() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "sync-queued",
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
            STATUS_QUEUED,
            0,
        )
        .await;

        let claimed = claim_next_queued_task(state.as_ref())
            .await
            .expect("claim queued task")
            .expect("task claimed");
        assert_eq!(claimed.id, "sync-queued");
        assert_eq!(
            claimed.task_type,
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS
        );
    }

    #[tokio::test]
    async fn recover_runtime_state_marks_stale_running_tasks_failed() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "stale-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind("old-runtime-owner")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-06T00:00:00Z")
        .bind("stale-task")
        .execute(&pool)
        .await
        .expect("mark task stale");
        seed_user(&pool, 90_999, "stale-user").await;
        sqlx::query(
            "INSERT INTO webhook_push_user_operation_leases (user_id, task_id, expires_at) VALUES (?, ?, ?)",
        )
        .bind("90999")
        .bind("stale-task")
        .bind("2026-03-06T00:10:00Z")
        .execute(&pool)
        .await
        .expect("seed stale webhook lease");

        recover_runtime_state(state.as_ref())
            .await
            .expect("recover runtime state");

        let row = sqlx::query(
            r#"
            SELECT status, error_message, runtime_owner_id, lease_heartbeat_at
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind("stale-task")
        .fetch_one(&pool)
        .await
        .expect("load recovered task");

        assert_eq!(row.get::<String, _>("status"), STATUS_FAILED);
        assert_eq!(
            row.get::<Option<String>, _>("error_message").as_deref(),
            Some(crate::runtime::RUNTIME_LEASE_EXPIRED_ERROR)
        );
        assert_eq!(row.get::<Option<String>, _>("runtime_owner_id"), None);
        assert_eq!(row.get::<Option<String>, _>("lease_heartbeat_at"), None);
        let lease_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM webhook_push_user_operation_leases WHERE task_id = ?",
        )
        .bind("stale-task")
        .fetch_one(&pool)
        .await
        .expect("load recovered webhook lease");
        assert_eq!(lease_count, 0);

        let event_type = sqlx::query_scalar::<_, String>(
            r#"
            SELECT event_type
            FROM job_task_events
            WHERE task_id = ?
            ORDER BY rowid DESC
            LIMIT 1
            "#,
        )
        .bind("stale-task")
        .fetch_one(&pool)
        .await
        .expect("load recovery event");
        assert_eq!(event_type, "task.recovered_failed");
    }

    #[tokio::test]
    async fn recovered_task_cannot_be_finalized_by_stale_worker() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "stale-worker-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        recover_runtime_state(state.as_ref())
            .await
            .expect("recover runtime state");

        let finalized = finalize_task_if_owned(
            state.as_ref(),
            "stale-worker-task",
            STATUS_SUCCEEDED,
            Some(json!({"stale": true})),
            None,
            state.runtime_owner_id.as_str(),
        )
        .await
        .expect("finalize stale worker task");

        assert!(!finalized);
        let status =
            sqlx::query_scalar::<_, String>(r#"SELECT status FROM job_tasks WHERE id = ?"#)
                .bind("stale-worker-task")
                .fetch_one(&pool)
                .await
                .expect("load recovered task status");
        assert_eq!(status, STATUS_FAILED);

        let event_types = sqlx::query_scalar::<_, String>(
            r#"
            SELECT event_type
            FROM job_task_events
            WHERE task_id = ?
            ORDER BY rowid ASC
            "#,
        )
        .bind("stale-worker-task")
        .fetch_all(&pool)
        .await
        .expect("load recovered task events");
        assert_eq!(event_types, vec!["task.recovered_failed"]);
    }

    #[tokio::test]
    async fn finalize_owned_webhook_task_clears_operation_lease() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "finalize-webhook-lease-cleanup";
        seed_task(&pool, task_id, TASK_WEBHOOK_PUSH_MANAGE, STATUS_RUNNING, 0).await;
        seed_user(&pool, 90_102, "finalize-lease-user").await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE job_tasks SET runtime_owner_id = ?, lease_heartbeat_at = ? WHERE id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .bind(&now)
        .bind(task_id)
        .execute(&pool)
        .await
        .expect("assign webhook task owner");
        sqlx::query(
            "INSERT INTO webhook_push_user_operation_leases (user_id, task_id, expires_at) VALUES (?, ?, ?)",
        )
        .bind("90102")
        .bind(task_id)
        .bind((Utc::now() + Duration::minutes(10)).to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed webhook operation lease");

        assert!(
            finalize_task_if_owned(
                state.as_ref(),
                task_id,
                STATUS_FAILED,
                None,
                Some("release backpressure".to_owned()),
                state.runtime_owner_id.as_str(),
            )
            .await
            .expect("finalize webhook task")
        );

        let lease_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM webhook_push_user_operation_leases WHERE task_id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load finalized webhook operation lease");
        assert_eq!(lease_count, 0);
    }

    #[tokio::test]
    async fn reschedule_owned_webhook_task_clears_operation_lease() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "reschedule-webhook-lease-cleanup";
        seed_task(&pool, task_id, TASK_WEBHOOK_PUSH_MANAGE, STATUS_RUNNING, 0).await;
        seed_user(&pool, 90_103, "reschedule-lease-user").await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("assign webhook task owner");
        sqlx::query(
            "INSERT INTO webhook_push_user_operation_leases (user_id, task_id, expires_at) VALUES (?, ?, ?)",
        )
        .bind("90103")
        .bind(task_id)
        .bind((Utc::now() + Duration::minutes(10)).to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed webhook operation lease");

        assert!(
            reschedule_task_if_owned(
                state.as_ref(),
                task_id,
                Utc::now() + Duration::seconds(1),
                json!({"reason": "operation_lease_busy"}),
            )
            .await
            .expect("reschedule webhook task")
        );

        let status = sqlx::query_scalar::<_, String>("SELECT status FROM job_tasks WHERE id = ?")
            .bind(task_id)
            .fetch_one(&pool)
            .await
            .expect("load rescheduled webhook task");
        assert_eq!(status, STATUS_QUEUED);
        let lease_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM webhook_push_user_operation_leases WHERE task_id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load rescheduled webhook operation lease");
        assert_eq!(lease_count, 0);
    }

    #[tokio::test]
    async fn recovered_task_cannot_be_completed_by_stale_worker() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "stale-complete-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;

        recover_runtime_state(state.as_ref())
            .await
            .expect("recover runtime state");

        let completed = complete_task(
            state.as_ref(),
            "stale-complete-task",
            STATUS_SUCCEEDED,
            Some(json!({"stale": true})),
            None,
        )
        .await
        .expect("complete stale worker task");

        assert!(!completed);
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM job_tasks WHERE id = 'stale-complete-task'",
        )
        .fetch_one(&pool)
        .await
        .expect("load recovered task status");
        assert_eq!(status, STATUS_FAILED);
        let event_types = sqlx::query_scalar::<_, String>(
            "SELECT event_type FROM job_task_events WHERE task_id = 'stale-complete-task' ORDER BY rowid ASC",
        )
        .fetch_all(&pool)
        .await
        .expect("load recovered task events");
        assert_eq!(event_types, vec!["task.recovered_failed"]);
    }

    #[tokio::test]
    async fn stale_recovery_requires_the_original_lease_snapshot() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "lease-revived-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?
            WHERE id = ?
            "#,
        )
        .bind("worker-a")
        .bind("2026-03-06T00:00:00Z")
        .bind("lease-revived-task")
        .execute(&pool)
        .await
        .expect("seed stale lease");
        sqlx::query(r#"UPDATE job_tasks SET lease_heartbeat_at = ? WHERE id = ?"#)
            .bind("2026-03-06T00:02:00Z")
            .bind("lease-revived-task")
            .execute(&pool)
            .await
            .expect("revive lease");

        let recovered = recover_task_if_stale(
            state.as_ref(),
            "lease-revived-task",
            Some("worker-a"),
            Some("2026-03-06T00:00:00Z"),
            "2026-03-06T00:01:00Z",
            super::runtime::RuntimeRecoveryMode::Sweep,
        )
        .await
        .expect("recover task");

        assert!(!recovered);
        let status =
            sqlx::query_scalar::<_, String>(r#"SELECT status FROM job_tasks WHERE id = ?"#)
                .bind("lease-revived-task")
                .fetch_one(&pool)
                .await
                .expect("load revived task status");
        assert_eq!(status, STATUS_RUNNING);
    }

    #[tokio::test]
    async fn stale_release_evidence_recovery_fails_linked_work_item_at_terminal_limit() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "stale-evidence-task";
        let snapshot_id = "stale-evidence-snapshot";
        seed_task(&pool, task_id, TASK_RELEASE_EVIDENCE, STATUS_RUNNING, 0).await;
        sqlx::query(
            "UPDATE job_tasks SET payload_json = ?, runtime_owner_id = ?, lease_heartbeat_at = ? WHERE id = ?",
        )
        .bind(json!({"snapshot_id": snapshot_id}).to_string())
        .bind("old-owner")
        .bind("2026-03-06T00:00:00Z")
        .bind(task_id)
        .execute(&pool)
        .await
        .expect("seed stale evidence task lease");
        sqlx::query(
            r#"
            INSERT INTO release_evidence_snapshots (
              id, request_key, release_id, repo_id, repo_full_name, audience,
              audience_user_id, source_revision, base_tag, head_tag, status,
              attempt_count, retry_expires_at, task_id, lease_owner,
              lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, 90, 91, 'acme/stale-evidence', 'public', NULL,
                      'stale-revision', 'v1.0.0', 'v1.1.0', 'running', ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(snapshot_id)
        .bind("stale-evidence-request")
        .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
        .bind((Utc::now() + Duration::hours(1)).to_rfc3339())
        .bind(task_id)
        .bind("old-owner")
        .bind((Utc::now() - Duration::minutes(1)).to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed stale evidence snapshot");
        sqlx::query(
            r#"
            INSERT INTO content_work_items (
              id, canonical_resource_type, canonical_resource_id, pipeline,
              variant, target_lang, source_hash, protocol_version, model_profile,
              source_snapshot_json, configuration_fingerprint, status,
              evidence_snapshot_id, evidence_status, created_at, updated_at
            ) VALUES ('stale-evidence-work', 'release', '90', 'polishing',
                      'public', 'zh-CN', 'stale-source', ?, 'test-model', '{}',
                      'test-config', 'queued', ?, 'pending', ?, ?)
            "#,
        )
        .bind(content_processing::GLOBAL_PROTOCOL_VERSION)
        .bind(snapshot_id)
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed stale evidence work item");

        assert!(
            recover_task_if_stale(
                state.as_ref(),
                task_id,
                Some("old-owner"),
                Some("2026-03-06T00:00:00Z"),
                "2026-03-06T00:01:00Z",
                super::runtime::RuntimeRecoveryMode::Sweep,
            )
            .await
            .expect("recover stale evidence task")
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM release_evidence_snapshots WHERE id = ?",
            )
            .bind(snapshot_id)
            .fetch_one(&pool)
            .await
            .expect("load stale evidence status"),
            STATUS_FAILED
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT evidence_status FROM content_work_items WHERE id = 'stale-evidence-work'",
            )
            .fetch_one(&pool)
            .await
            .expect("load stale evidence work status"),
            "failed"
        );
    }

    #[tokio::test]
    async fn concurrent_recovery_appends_only_one_terminal_event() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "concurrent-recovery-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;

        let (first, second) = tokio::join!(
            recover_runtime_state(state.as_ref()),
            recover_runtime_state(state.as_ref()),
        );
        first.expect("first recovery");
        second.expect("second recovery");

        let event_count = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_task_events
            WHERE task_id = ? AND event_type = 'task.recovered_failed'
            "#,
        )
        .bind("concurrent-recovery-task")
        .fetch_one(&pool)
        .await
        .expect("count recovery events");
        assert_eq!(event_count, 1);
    }

    #[tokio::test]
    async fn recover_runtime_state_keeps_live_current_owner_tasks_running() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "live-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(state.runtime_owner_id.as_str())
        .bind(now.as_str())
        .bind(now.as_str())
        .bind("live-task")
        .execute(&pool)
        .await
        .expect("mark task live");

        recover_runtime_state(state.as_ref())
            .await
            .expect("recover runtime state");

        let status =
            sqlx::query_scalar::<_, String>(r#"SELECT status FROM job_tasks WHERE id = ?"#)
                .bind("live-task")
                .fetch_one(&pool)
                .await
                .expect("load live task status");
        assert_eq!(status, STATUS_RUNNING);
    }

    #[tokio::test]
    async fn recover_runtime_state_keeps_live_foreign_owner_tasks_running() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "foreign-live-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind("other-runtime-owner")
        .bind(now.as_str())
        .bind(now.as_str())
        .bind("foreign-live-task")
        .execute(&pool)
        .await
        .expect("mark foreign-owner task live");

        recover_runtime_state(state.as_ref())
            .await
            .expect("recover runtime state");

        let row = sqlx::query(
            r#"
            SELECT status, runtime_owner_id, lease_heartbeat_at
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind("foreign-live-task")
        .fetch_one(&pool)
        .await
        .expect("load foreign-owner task status");

        assert_eq!(row.get::<String, _>("status"), STATUS_RUNNING);
        assert_eq!(
            row.get::<Option<String>, _>("runtime_owner_id").as_deref(),
            Some("other-runtime-owner")
        );
        assert_eq!(
            row.get::<Option<String>, _>("lease_heartbeat_at")
                .as_deref(),
            Some(now.as_str())
        );
    }

    #[tokio::test]
    async fn recover_runtime_state_on_startup_reclaims_foreign_owner_tasks_without_live_owner_lease()
     {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "startup-foreign-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind("other-runtime-owner")
        .bind(now.as_str())
        .bind(now.as_str())
        .bind("startup-foreign-task")
        .execute(&pool)
        .await
        .expect("mark startup foreign-owner task live");

        recover_runtime_state_on_startup(state.as_ref())
            .await
            .expect("startup recover runtime state");

        let row = sqlx::query(
            r#"
            SELECT status, error_message, runtime_owner_id, lease_heartbeat_at
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind("startup-foreign-task")
        .fetch_one(&pool)
        .await
        .expect("load recovered startup task");

        assert_eq!(row.get::<String, _>("status"), STATUS_FAILED);
        assert_eq!(
            row.get::<Option<String>, _>("error_message").as_deref(),
            Some(crate::runtime::RUNTIME_LEASE_EXPIRED_ERROR)
        );
        assert_eq!(row.get::<Option<String>, _>("runtime_owner_id"), None);
        assert_eq!(row.get::<Option<String>, _>("lease_heartbeat_at"), None);
    }

    #[tokio::test]
    async fn recover_runtime_state_on_startup_keeps_live_foreign_owner_tasks_running() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());

        seed_task(
            &pool,
            "startup-live-foreign-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE job_tasks
            SET runtime_owner_id = ?, lease_heartbeat_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind("other-runtime-owner")
        .bind(now.as_str())
        .bind(now.as_str())
        .bind("startup-live-foreign-task")
        .execute(&pool)
        .await
        .expect("mark startup foreign-owner task live");
        crate::runtime::upsert_runtime_owner_for_tests(
            state.as_ref(),
            "other-runtime-owner",
            now.as_str(),
        )
        .await
        .expect("upsert runtime owner");

        recover_runtime_state_on_startup(state.as_ref())
            .await
            .expect("startup recover runtime state");

        let row = sqlx::query(
            r#"
            SELECT status, runtime_owner_id, lease_heartbeat_at
            FROM job_tasks
            WHERE id = ?
            "#,
        )
        .bind("startup-live-foreign-task")
        .fetch_one(&pool)
        .await
        .expect("load startup live foreign task");

        assert_eq!(row.get::<String, _>("status"), STATUS_RUNNING);
        assert_eq!(
            row.get::<Option<String>, _>("runtime_owner_id").as_deref(),
            Some("other-runtime-owner")
        );
        assert_eq!(
            row.get::<Option<String>, _>("lease_heartbeat_at")
                .as_deref(),
            Some(now.as_str())
        );
    }

    #[tokio::test]
    async fn translation_stream_cursor_defaults_for_empty_tables() {
        let pool = setup_pool().await;

        let cursor = load_translation_stream_cursor(&pool, "translation_requests")
            .await
            .expect("load empty translation cursor");

        assert_eq!(cursor, TranslationStreamCursor::default());
    }

    #[tokio::test]
    async fn translation_stream_rows_follow_updated_at_and_id_cursor() {
        let pool = setup_pool().await;
        seed_user(&pool, 1, "octo").await;
        seed_translation_request(&pool, "req-1", "queued", "2026-03-07T00:00:00Z").await;
        seed_translation_request(&pool, "req-2", "running", "2026-03-07T00:00:00Z").await;
        seed_translation_request(&pool, "req-3", "completed", "2026-03-07T00:00:01Z").await;

        let rows = load_translation_stream_rows(
            &pool,
            "translation_requests",
            &TranslationStreamCursor {
                updated_at: "2026-03-07T00:00:00Z".to_owned(),
                entity_id: "req-1".to_owned(),
            },
        )
        .await
        .expect("load translation rows from cursor");

        let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
        let statuses = rows
            .iter()
            .map(|row| row.status.as_str())
            .collect::<Vec<_>>();

        assert_eq!(ids, vec!["req-2", "req-3"]);
        assert_eq!(statuses, vec!["running", "completed"]);
    }

    #[tokio::test]
    async fn execute_sync_all_task_continues_notifications_when_social_sync_fails() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "task-sync-all-social-fail",
            TASK_SYNC_ALL,
            STATUS_RUNNING,
            0,
        )
        .await;

        let error = execute_sync_all_task_with(
            state.as_ref(),
            "task-sync-all-social-fail",
            "1",
            |_, _| Box::pin(async { Ok(sync::SyncStarredResult { repos: 4 }) }),
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncReleasesResult {
                        repos: 2,
                        releases: 5,
                    })
                })
            },
            |_, _| Box::pin(async { Err(anyhow::anyhow!("social unavailable")) }),
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncNotificationsResult {
                        notifications: 7,
                        since: Some("2026-03-07T00:00:00Z".to_owned()),
                    })
                })
            },
        )
        .await
        .expect_err("sync_all should preserve a nonrecoverable social failure");
        let failure = error
            .downcast_ref::<super::SyncAllSocialBusinessFailure>()
            .expect("typed sync_all social failure");

        assert_eq!(failure.result["starred"]["repos"], json!(4));
        assert_eq!(failure.result["releases"]["releases"], json!(5));
        assert_eq!(failure.result["social"]["events"], json!(0));
        assert_eq!(failure.result["notifications"]["notifications"], json!(7));
        assert_eq!(failure.result["social_error"], json!("social unavailable"));
        assert_eq!(failure.error_kind, "social_sync_failed");
        assert_eq!(failure.severity, "error");
        assert!(!failure.recoverable);
        assert!(!failure.retryable);
        assert_eq!(failure.retry_after, None);
    }

    #[tokio::test]
    async fn execute_sync_all_task_classifies_completed_social_source_errors_as_recoverable() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "task-sync-all-social-source-error",
            TASK_SYNC_ALL,
            STATUS_RUNNING,
            0,
        )
        .await;

        let error = execute_sync_all_task_with(
            state.as_ref(),
            "task-sync-all-social-source-error",
            "1",
            |_, _| Box::pin(async { Ok(sync::SyncStarredResult { repos: 4 }) }),
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncReleasesResult {
                        repos: 2,
                        releases: 5,
                    })
                })
            },
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncSocialActivityResult {
                        source_errors: vec![
                            "followers(conn:github, http_500): GitHub returned 500".to_owned(),
                        ],
                        ..Default::default()
                    })
                })
            },
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncNotificationsResult {
                        notifications: 7,
                        since: Some("2026-03-07T00:00:00Z".to_owned()),
                    })
                })
            },
        )
        .await
        .expect_err("sync_all should preserve a recoverable social source degradation");
        let failure = error
            .downcast_ref::<super::SyncAllSocialBusinessFailure>()
            .expect("typed sync_all social source failure");

        assert_eq!(failure.result["notifications"]["notifications"], json!(7));
        assert_eq!(
            failure.result["social_error"],
            json!("followers(conn:github, http_500): GitHub returned 500")
        );
        assert_eq!(failure.error_kind, "social_source_degraded");
        assert_eq!(failure.severity, "warning");
        assert!(failure.recoverable);
        assert!(failure.retryable);
        assert_eq!(failure.retry_after, Some("next_sync_subscriptions_run"));
    }

    #[tokio::test]
    async fn execute_sync_all_task_classifies_social_writer_pressure_as_recoverable() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "task-sync-all-social-writer-pressure",
            TASK_SYNC_ALL,
            STATUS_RUNNING,
            0,
        )
        .await;

        let error = execute_sync_all_task_with(
            state.as_ref(),
            "task-sync-all-social-writer-pressure",
            "1",
            |_, _| Box::pin(async { Ok(sync::SyncStarredResult { repos: 4 }) }),
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncReleasesResult {
                        repos: 2,
                        releases: 5,
                    })
                })
            },
            |_, _| {
                Box::pin(async {
                    Err::<sync::SyncSocialActivityResult, _>(anyhow::Error::new(
                        crate::sqlite_write::SqliteWriteDeadlineError {
                            lane: "background",
                            priority: "background",
                            phase: "writer_admission",
                            deadline_ms: 2500,
                        },
                    ))
                })
            },
            |_, _| {
                Box::pin(async {
                    Ok(sync::SyncNotificationsResult {
                        notifications: 7,
                        since: Some("2026-03-07T00:00:00Z".to_owned()),
                    })
                })
            },
        )
        .await
        .expect_err("sync_all should preserve recoverable social writer pressure");
        let failure = error
            .downcast_ref::<super::SyncAllSocialBusinessFailure>()
            .expect("typed recoverable sync_all social failure");

        assert_eq!(failure.result["notifications"]["notifications"], json!(7));
        assert_eq!(failure.error_kind, "sqlite_write_backpressure");
        assert_eq!(failure.severity, "warning");
        assert!(failure.recoverable);
        assert!(failure.retryable);
        assert_eq!(failure.retry_after, Some("next_sync_subscriptions_run"));
    }

    #[tokio::test]
    async fn sync_all_social_failure_finalizes_task_failed_with_partial_result() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "task-sync-all-social-terminal-failure";
        seed_task(&pool, task_id, TASK_SYNC_ALL, STATUS_RUNNING, 0).await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed sync_all task owner");

        let failure = super::SyncAllSocialBusinessFailure {
            result: json!({
                "starred": {"repos": 4},
                "releases": {"repos": 2, "releases": 5},
                "social": {"events": 0},
                "notifications": {"notifications": 7},
                "social_error": "social unavailable",
            }),
            message: "social unavailable".to_owned(),
            error_kind: "social_sync_failed",
            severity: "error",
            recoverable: false,
            retryable: false,
            retry_after: None,
        };

        assert!(
            finalize_sync_all_social_failure(
                state.as_ref(),
                task_id,
                &failure,
                state.runtime_owner_id.as_str(),
            )
            .await
            .expect("finalize sync_all social failure")
        );

        let (status, error_message, result_json): (String, Option<String>, Option<String>) =
            sqlx::query_as("SELECT status, error_message, result_json FROM job_tasks WHERE id = ?")
                .bind(task_id)
                .fetch_one(&pool)
                .await
                .expect("load finalized sync_all task");
        assert_eq!(status, STATUS_FAILED);
        assert_eq!(error_message.as_deref(), Some("social unavailable"));
        let result: Value = serde_json::from_str(
            result_json
                .as_deref()
                .expect("sync_all partial result should be retained"),
        )
        .expect("parse retained sync_all result");
        assert_eq!(result["notifications"]["notifications"], json!(7));

        let event_payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM job_task_events WHERE task_id = ? AND event_type = 'task.completed' ORDER BY rowid DESC LIMIT 1",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load sync_all failure completion event");
        let event: Value = serde_json::from_str(&event_payload).expect("parse completion event");
        assert_eq!(event["status"], json!(STATUS_FAILED));
        assert_eq!(event["error_kind"], json!("social_sync_failed"));
        assert_eq!(event["severity"], json!("error"));
        assert_eq!(event["recoverable"], json!(false));
        assert_eq!(event["retryable"], json!(false));
        assert_eq!(event["retry_after"], Value::Null);
    }

    #[tokio::test]
    async fn sync_all_social_recoverable_failure_completion_payload_preserves_retry_metadata() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "task-sync-all-social-recoverable-failure";
        seed_task(&pool, task_id, TASK_SYNC_ALL, STATUS_RUNNING, 0).await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed recoverable sync_all task owner");

        let failure = super::SyncAllSocialBusinessFailure {
            result: json!({
                "social": {"events": 3},
                "notifications": {"notifications": 7},
                "social_error": "sqlite writer admission deadline exhausted",
            }),
            message: "sqlite writer admission deadline exhausted".to_owned(),
            error_kind: "sqlite_write_backpressure",
            severity: "warning",
            recoverable: true,
            retryable: true,
            retry_after: Some("next_sync_subscriptions_run"),
        };

        assert!(
            finalize_sync_all_social_failure(
                state.as_ref(),
                task_id,
                &failure,
                state.runtime_owner_id.as_str(),
            )
            .await
            .expect("finalize recoverable sync_all social failure")
        );

        let event_payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM job_task_events WHERE task_id = ? AND event_type = 'task.completed' ORDER BY rowid DESC LIMIT 1",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load recoverable sync_all failure completion event");
        let event: Value =
            serde_json::from_str(&event_payload).expect("parse recoverable completion event");
        assert_eq!(event["error_kind"], json!("sqlite_write_backpressure"));
        assert_eq!(event["severity"], json!("warning"));
        assert_eq!(event["recoverable"], json!(true));
        assert_eq!(event["retryable"], json!(true));
        assert_eq!(event["retry_after"], json!("next_sync_subscriptions_run"));
    }

    #[tokio::test]
    async fn sync_all_social_source_degradation_completion_payload_preserves_warning_metadata() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "task-sync-all-social-source-degraded";
        seed_task(&pool, task_id, TASK_SYNC_ALL, STATUS_RUNNING, 0).await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed source-degraded sync_all task owner");

        let failure = super::SyncAllSocialBusinessFailure {
            result: json!({
                "social": {"events": 0},
                "social_error": "followers(conn:github, http_500): GitHub returned 500",
            }),
            message: "followers(conn:github, http_500): GitHub returned 500".to_owned(),
            error_kind: "social_source_degraded",
            severity: "warning",
            recoverable: true,
            retryable: true,
            retry_after: Some("next_sync_subscriptions_run"),
        };

        assert!(
            finalize_sync_all_social_failure(
                state.as_ref(),
                task_id,
                &failure,
                state.runtime_owner_id.as_str(),
            )
            .await
            .expect("finalize source-degraded sync_all failure")
        );

        let event_payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM job_task_events WHERE task_id = ? AND event_type = 'task.completed' ORDER BY rowid DESC LIMIT 1",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load source-degraded sync_all failure completion event");
        let event: Value =
            serde_json::from_str(&event_payload).expect("parse source-degraded completion event");
        assert_eq!(event["error_kind"], json!("social_source_degraded"));
        assert_eq!(event["severity"], json!("warning"));
        assert_eq!(event["recoverable"], json!(true));
        assert_eq!(event["retryable"], json!(true));
        assert_eq!(event["retry_after"], json!("next_sync_subscriptions_run"));
    }

    async fn setup_pool() -> SqlitePool {
        let database_path = std::env::temp_dir().join(format!(
            "octo-rill-test-{}.db",
            crate::local_id::generate_local_id(),
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("create sqlite memory db");
        crate::database_migrations::run(&pool)
            .await
            .expect("run migrations");
        pool
    }

    async fn setup_pool_with_max_connections_and_wal(
        max_connections: u32,
        busy_timeout: std::time::Duration,
    ) -> SqlitePool {
        let database_path = std::env::temp_dir().join(format!(
            "octo-rill-jobs-busy-test-{}.db",
            crate::local_id::generate_local_id(),
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(busy_timeout);
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options)
            .await
            .expect("create sqlite db");
        crate::database_migrations::run(&pool)
            .await
            .expect("run migrations");
        crate::api::ensure_owned_repo_visual_columns(&pool)
            .await
            .expect("ensure owned repo visual columns");
        pool
    }

    fn setup_state(pool: SqlitePool) -> Arc<AppState> {
        let encryption_key =
            EncryptionKey::from_base64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
                .expect("build encryption key");
        let config = AppConfig {
            bind_addr: "127.0.0.1:58090"
                .parse::<SocketAddr>()
                .expect("parse bind addr"),
            public_base_url: Url::parse("http://127.0.0.1:58090").expect("parse public base url"),
            database_url: "sqlite::memory:".to_owned(),
            database_pool_max_connections: 8,
            static_dir: None,
            task_log_dir: std::env::temp_dir().join("octo-rill-task-logs-jobs-tests"),
            job_worker_concurrency: 4,
            encryption_key: encryption_key.clone(),
            github: GitHubOAuthConfig {
                client_id: "test-client-id".to_owned(),
                client_secret: "test-client-secret".to_owned(),
                redirect_url: Url::parse("http://127.0.0.1:58090/auth/callback")
                    .expect("parse github redirect"),
            },
            linuxdo: None,
            ai: None,
            ai_max_concurrency: 1,
            ai_daily_at_local: None,
            app_default_time_zone: crate::briefs::DEFAULT_DAILY_BRIEF_TIME_ZONE.to_owned(),
            logging: crate::observability::LoggingThresholds::default(),
        };
        let github_oauth = build_oauth_client(&config).expect("build oauth client");
        let webauthn = crate::state::build_webauthn(&config).expect("build webauthn");
        Arc::new(AppState {
            llm_scheduler: Arc::new(crate::ai::LlmScheduler::new(config.ai_max_concurrency)),
            translation_scheduler: Arc::new(
                crate::translations::TranslationSchedulerController::new(
                    crate::translations::TranslationRuntimeConfig::default(),
                ),
            ),
            config,
            pool,
            sqlite_writer: crate::sqlite_write::SqliteWriteCoordinator::new(),
            api_key_last_used_touches: crate::api_keys::ApiKeyLastUsedTouchQueue::new(),
            http: reqwest::Client::new(),
            github_rest_http: reqwest::Client::new(),
            github_rest_api_base: Url::parse("https://api.github.com/")
                .expect("parse github rest api base"),
            github_graphql_url: Url::parse("https://api.github.com/graphql")
                .expect("parse github graphql url"),
            github_oauth,
            linuxdo_oauth: None,
            webauthn,
            encryption_key,
            runtime_owner_id: "jobs-test-runtime-owner".to_owned(),
        })
    }

    async fn seed_user(pool: &SqlitePool, id: i64, login: &str) {
        let now = "2026-03-07T00:00:00Z";
        sqlx::query(
            r#"
            INSERT INTO users (id, github_user_id, login, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?)
            "#,
        )
        .bind(id.to_string())
        .bind(40_000_000_i64 + id)
        .bind(login)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("seed user");
    }

    #[tokio::test]
    async fn sqlite_write_backpressure_persists_background_task_deferral() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_task(
            &pool,
            "sqlite-deadline-task",
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind(state.runtime_owner_id.as_str())
            .bind("sqlite-deadline-task")
            .execute(&pool)
            .await
            .expect("seed deferred task owner");
        let payload = json!({"retry_count": 3});
        sqlx::query("UPDATE job_tasks SET payload_json = ? WHERE id = ?")
            .bind(payload.to_string())
            .bind("sqlite-deadline-task")
            .execute(&pool)
            .await
            .expect("set deferred task retry count");
        let task = TaskRow {
            id: "sqlite-deadline-task".to_owned(),
            task_type: crate::postgres_tasks::TASK_SYNC_RELEASES.to_owned(),
            source: "scheduler".to_owned(),
            requested_by: None,
            payload_json: payload.to_string(),
            cancel_requested: 0,
        };
        let before = Utc::now();

        let rescheduled =
            defer_task_after_sqlite_write_backpressure(state.as_ref(), &task, &payload)
                .await
                .expect("defer task after sqlite deadline");

        assert!(rescheduled);
        let (status, retry_count, available_at): (String, i64, String) = sqlx::query_as(
            "SELECT status, json_extract(payload_json, '$.retry_count'), available_at FROM job_tasks WHERE id = ?",
        )
        .bind(&task.id)
        .fetch_one(&pool)
        .await
        .expect("load deferred task state");
        assert_eq!(status, STATUS_QUEUED);
        assert_eq!(retry_count, 4);
        let available_at = chrono::DateTime::parse_from_rfc3339(&available_at)
            .expect("parse deferred task deadline");
        assert!(available_at > before + Duration::seconds(14));

        let event_type = sqlx::query_scalar::<_, String>(
            "SELECT event_type FROM job_task_events WHERE task_id = ? ORDER BY rowid DESC LIMIT 1",
        )
        .bind(&task.id)
        .fetch_one(&pool)
        .await
        .expect("load task deferral event");
        assert_eq!(event_type, "task.rescheduled");
    }

    #[tokio::test]
    async fn sqlite_write_backpressure_does_not_reschedule_reclaimed_task() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "sqlite-reclaimed-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        let payload = json!({"retry_count": 3});
        sqlx::query("UPDATE job_tasks SET payload_json = ?, runtime_owner_id = ? WHERE id = ?")
            .bind(payload.to_string())
            .bind("new-runtime-owner")
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed reclaimed task owner");
        let task = TaskRow {
            id: task_id.to_owned(),
            task_type: crate::postgres_tasks::TASK_SYNC_RELEASES.to_owned(),
            source: "scheduler".to_owned(),
            requested_by: None,
            payload_json: payload.to_string(),
            cancel_requested: 0,
        };

        let rescheduled =
            defer_task_after_sqlite_write_backpressure(state.as_ref(), &task, &payload)
                .await
                .expect("defer reclaimed task after sqlite deadline");

        assert!(!rescheduled);
        let (status, runtime_owner_id, retry_count): (String, Option<String>, i64) =
            sqlx::query_as(
                "SELECT status, runtime_owner_id, json_extract(payload_json, '$.retry_count') FROM job_tasks WHERE id = ?",
            )
            .bind(task_id)
            .fetch_one(&pool)
            .await
            .expect("load reclaimed task state");
        assert_eq!(status, STATUS_RUNNING);
        assert_eq!(runtime_owner_id.as_deref(), Some("new-runtime-owner"));
        assert_eq!(retry_count, 3);
        let rescheduled_event_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM job_task_events WHERE task_id = ? AND event_type = 'task.rescheduled'",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("count reclaimed task reschedule events");
        assert_eq!(rescheduled_event_count, 0);
    }

    #[tokio::test]
    async fn owned_task_reschedule_does_not_reschedule_reclaimed_task() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let task_id = "owned-reschedule-reclaimed-task";
        seed_task(
            &pool,
            task_id,
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            STATUS_RUNNING,
            0,
        )
        .await;
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = ?")
            .bind("new-runtime-owner")
            .bind(task_id)
            .execute(&pool)
            .await
            .expect("seed reclaimed task owner");

        let rescheduled = reschedule_task_if_owned(
            state.as_ref(),
            task_id,
            Utc::now() + Duration::minutes(1),
            json!({"reason": "cancel_requested"}),
        )
        .await
        .expect("reschedule reclaimed task");

        assert!(!rescheduled);
        let (status, runtime_owner_id): (String, Option<String>) =
            sqlx::query_as("SELECT status, runtime_owner_id FROM job_tasks WHERE id = ?")
                .bind(task_id)
                .fetch_one(&pool)
                .await
                .expect("load reclaimed task state");
        assert_eq!(status, STATUS_RUNNING);
        assert_eq!(runtime_owner_id.as_deref(), Some("new-runtime-owner"));
    }

    #[tokio::test]
    async fn webhook_audit_partial_dispatch_reschedules_same_task() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 1, "dispatch-fails").await;
        seed_user(&pool, 2, "dispatch-succeeds").await;
        sqlx::query(
            "UPDATE users SET include_own_releases = 1, webhook_push_desired_state = 'enabled' WHERE id IN ('1', '2')",
        )
        .execute(&pool)
        .await
        .expect("enable webhook audit users");
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, payload_json, created_at, updated_at
            ) VALUES ('audit-retry', 'webhook.push.audit', 'running', 'scheduler', '{}', ?, ?)
            "#,
        )
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert audit task");
        sqlx::query("UPDATE job_tasks SET runtime_owner_id = ? WHERE id = 'audit-retry'")
            .bind(state.runtime_owner_id.as_str())
            .execute(&pool)
            .await
            .expect("claim audit task for test runtime");
        sqlx::raw_sql(
            r#"
            CREATE TRIGGER fail_one_webhook_dispatch
            BEFORE INSERT ON job_tasks
            WHEN NEW.task_type = 'webhook.push.manage' AND NEW.requested_by = '1'
            BEGIN
              SELECT RAISE(ABORT, 'forced audit dispatch failure');
            END;
            "#,
        )
        .execute(&pool)
        .await
        .expect("install dispatch failure trigger");

        let result = crate::webhook_push::execute_audit_task(
            state.as_ref(),
            "audit-retry",
            &json!({"retry_count": 0}),
        )
        .await
        .expect("audit should reschedule after partial dispatch");
        assert_eq!(result["rescheduled"], json!(true));
        assert_eq!(result["retry_count"], json!(1));

        let (status, retry_count, available_at): (String, i64, Option<String>) = sqlx::query_as(
            "SELECT status, json_extract(payload_json, '$.retry_count'), available_at FROM job_tasks WHERE id = 'audit-retry'",
        )
        .fetch_one(&pool)
        .await
        .expect("read rescheduled audit task");
        assert_eq!(status, STATUS_QUEUED);
        assert_eq!(retry_count, 1);
        let available_at = available_at.expect("audit retry should have a delay");
        let retry_at = chrono::DateTime::parse_from_rfc3339(&available_at)
            .expect("parse audit retry timestamp");
        assert!(retry_at > chrono::Utc::now());

        let dispatched_users = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM job_tasks WHERE task_type = 'webhook.push.manage' AND requested_by = '2' AND status = 'queued'",
        )
        .fetch_one(&pool)
        .await
        .expect("count successful dispatches");
        assert_eq!(dispatched_users, 1);
    }

    #[tokio::test]
    async fn webhook_reconcile_dispatch_captures_generation_and_coalesces_singleton() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 3, "demand-user").await;
        sqlx::query(
            "UPDATE users SET include_own_releases = 1, webhook_push_enabled = 1, webhook_push_desired_state = 'enabled' WHERE id = '3'",
        )
        .execute(&pool)
        .await
        .expect("enable demand user");
        sqlx::query(
            r#"
            INSERT INTO webhook_push_reconcile_demands (
              user_id, requested_generation, completed_generation, requested_at, updated_at
            ) VALUES ('3', 7, 4, '2026-03-07T00:00:00Z', '2026-03-07T00:00:00Z')
            "#,
        )
        .execute(&pool)
        .await
        .expect("seed pending reconcile demand");

        let first = crate::webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), "3")
            .await
            .expect("dispatch pending reconcile demand")
            .expect("demand should dispatch");
        let second = crate::webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), "3")
            .await
            .expect("reuse pending reconcile demand")
            .expect("pending demand should still see singleton task");
        assert_eq!(first.task_id, second.task_id);
        assert!(second.reused);

        let (payload_json, task_count): (String, i64) = sqlx::query_as(
            "SELECT payload_json, (SELECT COUNT(*) FROM job_tasks WHERE task_type = 'webhook.push.manage' AND requested_by = '3' AND status IN ('queued', 'running')) FROM job_tasks WHERE id = ?",
        )
        .bind(first.task_id.as_str())
        .fetch_one(&pool)
        .await
        .expect("read dispatched reconcile task");
        let payload: Value = serde_json::from_str(&payload_json).expect("parse task payload");
        assert_eq!(payload["demand_generation"], json!(7));
        assert_eq!(payload["retry_repo_ids"], json!([]));
        assert_eq!(payload["scheduled"], json!(false));
        assert_eq!(task_count, 1);

        sqlx::query(
            "UPDATE webhook_push_reconcile_demands SET requested_generation = 8 WHERE user_id = '3'",
        )
        .execute(&pool)
        .await
        .expect("advance reconcile demand generation");
        let stale = enqueue_singleton_task_for_requester_if_generation_pending(
            state.as_ref(),
            NewTask {
                task_type: TASK_WEBHOOK_PUSH_MANAGE.to_owned(),
                payload: json!({
                    "user_id": "3",
                    "operation": "reconcile",
                    "demand_generation": 7,
                }),
                source: "stale-generation-test".to_owned(),
                requested_by: Some("3".to_owned()),
                parent_task_id: None,
            },
            7,
        )
        .await
        .expect("stale generation enqueue check");
        assert!(stale.is_some(), "existing singleton should be reused");
        assert_eq!(stale.expect("existing task").task_id, first.task_id);

        sqlx::query("UPDATE job_tasks SET status = 'succeeded' WHERE id = ?")
            .bind(first.task_id.as_str())
            .execute(&pool)
            .await
            .expect("finish stale generation task");
        let stale = enqueue_singleton_task_for_requester_if_generation_pending(
            state.as_ref(),
            NewTask {
                task_type: TASK_WEBHOOK_PUSH_MANAGE.to_owned(),
                payload: json!({
                    "user_id": "3",
                    "operation": "reconcile",
                    "demand_generation": 7,
                }),
                source: "stale-generation-test".to_owned(),
                requested_by: Some("3".to_owned()),
                parent_task_id: None,
            },
            7,
        )
        .await
        .expect("stale generation insert check");
        assert!(stale.is_none(), "old generation must not enqueue new work");
        sqlx::query(
            "UPDATE webhook_push_reconcile_demands SET requested_generation = 7 WHERE user_id = '3'",
        )
        .execute(&pool)
        .await
        .expect("restore reconcile demand generation");

        sqlx::query(
            "UPDATE webhook_push_reconcile_demands SET completed_generation = requested_generation WHERE user_id = '3'",
        )
        .execute(&pool)
        .await
        .expect("complete seeded reconcile demand");
        assert!(
            crate::webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), "3")
                .await
                .expect("check completed reconcile demand")
                .is_none()
        );

        sqlx::query(
            "UPDATE job_tasks SET status = 'succeeded', finished_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .bind(first.task_id.as_str())
        .execute(&pool)
        .await
        .expect("finish initial reconcile task");
        sqlx::query(
            "UPDATE webhook_push_reconcile_demands SET completed_generation = 6 WHERE user_id = '3'",
        )
        .execute(&pool)
        .await
        .expect("restore pending reconcile demand");
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, requested_by, payload_json, created_at, updated_at,
              finished_at, error_message
            ) VALUES ('failed-generation', 'webhook.push.manage', 'failed', 'worker', '3',
              '{"demand_generation":7,"retry_count":0}', ?, ?, ?, 'pat_invalid')
            "#,
        )
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed exhausted generation failure");
        assert!(
            crate::webhook_push::dispatch_pending_reconcile_demands(state.as_ref(), "3")
                .await
                .expect("check exhausted reconcile demand")
                .is_none()
        );
    }

    async fn seed_translation_request(
        pool: &SqlitePool,
        request_id: &str,
        status: &str,
        updated_at: &str,
    ) {
        let started_at = match status {
            "queued" => None,
            _ => Some(updated_at),
        };
        let finished_at = match status {
            "completed" | "failed" => Some(updated_at),
            _ => None,
        };
        let result_status = match status {
            "completed" => Some("ready"),
            "failed" => Some("error"),
            _ => None,
        };
        let error_text = matches!(status, "failed").then_some("boom");

        sqlx::query(
            r#"
            INSERT INTO translation_requests (
              id, mode, source, request_origin, requested_by, scope_user_id, producer_ref, kind,
              variant, entity_id, target_lang, max_wait_ms, source_hash, source_blocks_json,
              target_slots_json, status, result_status, title_zh, summary_md, body_md, error_text,
              created_at, started_at, finished_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(request_id)
        .bind("async")
        .bind("feed.auto_translate")
        .bind("user")
        .bind(1_i64)
        .bind(1_i64)
        .bind(format!("feed.auto_translate:release:{request_id}"))
        .bind("release_summary")
        .bind("feed_card")
        .bind(request_id)
        .bind("zh-CN")
        .bind(1000_i64)
        .bind("hash")
        .bind("[]")
        .bind("[]")
        .bind(status)
        .bind(result_status)
        .bind(matches!(status, "completed").then_some("标题"))
        .bind(matches!(status, "completed").then_some("摘要"))
        .bind(Option::<&str>::None)
        .bind(error_text)
        .bind(updated_at)
        .bind(started_at)
        .bind(finished_at)
        .bind(updated_at)
        .execute(pool)
        .await
        .expect("seed translation request");
    }

    #[tokio::test]
    async fn enqueue_task_waits_for_foreground_writer_backpressure() {
        let pool = setup_pool().await;
        let state = setup_state(pool);
        let held_writer = state
            .sqlite_writer
            .acquire_with_priority(
                "test_background_pressure",
                crate::sqlite_write::SqliteWritePriority::Background,
            )
            .await
            .expect("hold sqlite writer");

        let enqueue_state = state.clone();
        let enqueue = tokio::spawn(async move {
            enqueue_task(
                enqueue_state.as_ref(),
                NewTask {
                    task_type: TASK_SYNC_ALL.to_owned(),
                    payload: json!({"trigger": "test"}),
                    source: "manual".to_owned(),
                    requested_by: None,
                    parent_task_id: None,
                },
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            !enqueue.is_finished(),
            "enqueue should wait behind the coordinated writer instead of bypassing it"
        );

        drop(held_writer);
        let task = enqueue
            .await
            .expect("join enqueue")
            .expect("enqueue after writer release");
        assert_eq!(task.task_type, TASK_SYNC_ALL);
        assert_eq!(task.status, STATUS_QUEUED);
    }

    #[tokio::test]
    async fn update_daily_brief_hour_slot_dispatch_waits_for_sqlite_write_lock() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(10)).await;
        let state = setup_state(pool.clone());

        let mut hold_tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin hold writer tx");
        sqlx::query("UPDATE daily_brief_hour_slots SET updated_at = ? WHERE hour_utc = ?")
            .bind("2026-04-13T00:00:01Z")
            .bind(0_i64)
            .execute(&mut *hold_tx)
            .await
            .expect("hold sqlite writer lock");

        let state_for_update = state.clone();
        let update_task = tokio::spawn(async move {
            update_daily_brief_hour_slot_dispatch(
                state_for_update.as_ref(),
                0,
                "2026-04-13T00:00:00Z",
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(70)).await;
        hold_tx.rollback().await.expect("rollback hold writer tx");

        update_task
            .await
            .expect("join slot dispatch task")
            .expect("slot dispatch update should succeed after writer release");

        let dispatch_at: Option<String> = sqlx::query_scalar(
            r#"
            SELECT last_dispatch_at
            FROM daily_brief_hour_slots
            WHERE hour_utc = ?
            "#,
        )
        .bind(0_i64)
        .fetch_one(&pool)
        .await
        .expect("load slot dispatch state");
        assert_eq!(dispatch_at.as_deref(), Some("2026-04-13T00:00:00Z"));
    }

    #[tokio::test]
    async fn upsert_dispatch_state_waits_for_sqlite_write_lock() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(10)).await;
        let state = setup_state(pool.clone());

        let mut hold_tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin hold writer tx");
        sqlx::query("UPDATE daily_brief_hour_slots SET updated_at = ? WHERE hour_utc = ?")
            .bind("2026-04-13T00:00:01Z")
            .bind(0_i64)
            .execute(&mut *hold_tx)
            .await
            .expect("hold sqlite writer lock");

        let state_for_upsert = state.clone();
        let dispatch_task = tokio::spawn(async move {
            upsert_dispatch_state(
                state_for_upsert.as_ref(),
                "test.schedule",
                "interval:10:1772805600",
                "task-dispatch-state",
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(70)).await;
        hold_tx.rollback().await.expect("rollback hold writer tx");

        dispatch_task
            .await
            .expect("join dispatch state task")
            .expect("dispatch state upsert should succeed after writer release");

        let row = sqlx::query_as::<_, (String, String)>(
            r#"
            SELECT last_dispatch_key, last_task_id
            FROM scheduled_task_dispatch_state
            WHERE schedule_name = ?
            "#,
        )
        .bind("test.schedule")
        .fetch_one(&pool)
        .await
        .expect("load dispatch state");
        assert_eq!(row.0, "interval:10:1772805600");
        assert_eq!(row.1, "task-dispatch-state");
    }

    #[tokio::test]
    async fn mark_brief_generation_source_waits_for_sqlite_write_lock() {
        let pool =
            setup_pool_with_max_connections_and_wal(2, std::time::Duration::from_millis(10)).await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_100, "brief-writer-lock-user").await;
        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date, window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary, generation_source,
              content_markdown, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-writer-lock")
        .bind("90100")
        .bind("2026-04-13")
        .bind("2026-04-12T00:00:00Z")
        .bind("2026-04-13T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("legacy")
        .bind("placeholder")
        .bind("2026-04-13T00:00:00Z")
        .bind("2026-04-13T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed brief");

        let mut hold_tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin hold writer tx");
        sqlx::query("UPDATE briefs SET updated_at = ? WHERE id = ?")
            .bind("2026-04-13T00:00:01Z")
            .bind("brief-writer-lock")
            .execute(&mut *hold_tx)
            .await
            .expect("hold sqlite writer lock");

        let state_for_mark = state.clone();
        let mark_task = tokio::spawn(async move {
            mark_brief_generation_source(
                state_for_mark.as_ref(),
                "brief-writer-lock",
                "content_refresh_failed",
                "2026-04-13T00:00:02Z",
                "test_brief_failure_mark",
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(70)).await;
        hold_tx.rollback().await.expect("rollback hold writer tx");

        mark_task
            .await
            .expect("join brief mark task")
            .expect("brief failure mark should succeed after writer release");

        let generation_source: String = sqlx::query_scalar(
            r#"
            SELECT generation_source
            FROM briefs
            WHERE id = ?
            "#,
        )
        .bind("brief-writer-lock")
        .fetch_one(&pool)
        .await
        .expect("load brief generation source");
        assert_eq!(generation_source, "content_refresh_failed");
    }

    async fn seed_task(
        pool: &SqlitePool,
        task_id: &str,
        task_type: &str,
        status: &str,
        offset_seconds: i64,
    ) {
        let created_at = format!("2026-03-06T00:00:{offset_seconds:02}Z");
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id,
              task_type,
              status,
              source,
              requested_by,
              parent_task_id,
              payload_json,
              result_json,
              error_message,
              cancel_requested,
              created_at,
              started_at,
              finished_at,
              updated_at,
              log_file_path
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(task_id)
        .bind(task_type)
        .bind(status)
        .bind("test")
        .bind(Option::<i64>::None)
        .bind(Option::<String>::None)
        .bind("{}")
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind(0_i64)
        .bind(created_at.as_str())
        .bind((status == STATUS_RUNNING).then_some(created_at.as_str()))
        .bind(Option::<String>::None)
        .bind(created_at.as_str())
        .bind(Option::<String>::None)
        .execute(pool)
        .await
        .expect("seed task");
    }

    #[tokio::test]
    async fn recent_failed_brief_retry_candidates_are_newest_first_and_limited() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_001, "brief-retry-user").await;
        let now = Utc::now();

        for index in 0..105 {
            let updated_at = (now - Duration::seconds(index)).to_rfc3339();
            let created_at = (now - Duration::seconds(index + 1)).to_rfc3339();
            let window_start = (now - Duration::days(index + 1)).to_rfc3339();
            let window_end = (now - Duration::days(index)).to_rfc3339();
            sqlx::query(
                r#"
                INSERT INTO briefs (
                  id, user_id, date, window_start_utc, window_end_utc,
                  effective_time_zone, effective_local_boundary, generation_source,
                  content_markdown, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("brief-{index:03}"))
            .bind("90001")
            .bind(format!("2026-03-{day:02}", day = 1 + (index % 28)))
            .bind(window_start.as_str())
            .bind(window_end.as_str())
            .bind("Asia/Shanghai")
            .bind("08:00")
            .bind("content_refresh_failed")
            .bind("failed fallback")
            .bind(created_at.as_str())
            .bind(updated_at.as_str())
            .execute(&pool)
            .await
            .expect("seed failed brief");
        }

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date, window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary, generation_source,
              content_markdown, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-not-failed")
        .bind("90001")
        .bind("2026-04-01")
        .bind("2026-04-01T00:00:00Z")
        .bind("2026-04-02T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("history_recompute")
        .bind("ready")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed non failed brief");

        let rows = load_recent_failed_brief_retry_candidates(state.as_ref())
            .await
            .expect("load failed brief candidates");

        assert_eq!(rows.len(), 100);
        assert_eq!(rows[0].id, "brief-000");
        assert_eq!(rows[99].id, "brief-099");
    }

    #[tokio::test]
    async fn recent_failed_translation_retry_candidates_are_retryable_newest_first_and_limited() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_002, "translation-retry-user").await;
        let now = Utc::now();

        for index in 0..105 {
            let updated_at = (now - Duration::seconds(index)).to_rfc3339();
            let created_at = (now - Duration::seconds(index + 1)).to_rfc3339();
            let result_status = if index % 2 == 0 { "error" } else { "missing" };
            sqlx::query(
                r#"
                INSERT INTO translation_work_items (
                  id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
                  protocol_version, model_profile, source_hash, source_blocks_json,
                  target_slots_json, token_estimate, deadline_at, status, result_status,
                  error_text, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("work-{index:03}"))
            .bind(format!("dedupe-{index:03}"))
            .bind("90002")
            .bind("release_smart")
            .bind("default")
            .bind(format!("release-{index:03}"))
            .bind("zh-CN")
            .bind("v1")
            .bind("default")
            .bind(format!("hash-{index:03}"))
            .bind("[]")
            .bind("[]")
            .bind(128_i64)
            .bind((now + Duration::hours(1)).to_rfc3339())
            .bind("failed")
            .bind(result_status)
            .bind(if result_status == "error" {
                Some("timed out")
            } else {
                None
            })
            .bind(created_at.as_str())
            .bind(updated_at.as_str())
            .execute(&pool)
            .await
            .expect("seed failed translation work item");
        }

        for index in 0..105 {
            let updated_at = (now + Duration::seconds(index + 1)).to_rfc3339();
            let created_at = (now + Duration::seconds(index)).to_rfc3339();
            sqlx::query(
                r#"
                INSERT INTO translation_work_items (
                  id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
                  protocol_version, model_profile, source_hash, source_blocks_json,
                  target_slots_json, token_estimate, deadline_at, status, result_status,
                  error_text, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("work-nonretryable-{index:03}"))
            .bind(format!("dedupe-nonretryable-{index:03}"))
            .bind("90002")
            .bind("release_smart")
            .bind("default")
            .bind(format!("release-nonretryable-{index:03}"))
            .bind("zh-CN")
            .bind("v1")
            .bind("default")
            .bind(format!("hash-nonretryable-{index:03}"))
            .bind("[]")
            .bind("[]")
            .bind(128_i64)
            .bind((now + Duration::hours(1)).to_rfc3339())
            .bind("failed")
            .bind("missing")
            .bind(crate::translation_error::SMART_NO_VALUABLE_VERSION_INFO)
            .bind(created_at.as_str())
            .bind(updated_at.as_str())
            .execute(&pool)
            .await
            .expect("seed nonretryable translation work item");
        }

        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-disabled")
        .bind("dedupe-disabled")
        .bind("90002")
        .bind("release_smart")
        .bind("default")
        .bind("release-disabled")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("hash-disabled")
        .bind("[]")
        .bind("[]")
        .bind(128_i64)
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind("completed")
        .bind("disabled")
        .bind(Option::<&str>::None)
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed disabled translation work item");

        let rows =
            load_recent_failed_translation_retry_candidates(state.as_ref(), &["release_smart"])
                .await
                .expect("load failed translation candidates");

        assert_eq!(rows.len(), 100);
        assert_eq!(rows[0].id, "work-000");
        assert_eq!(rows[99].id, "work-099");
        assert!(retry_candidate_is_retryable(&rows[0]));
        assert!(retry_candidate_is_retryable(&rows[99]));
    }

    #[tokio::test]
    async fn recent_failure_retry_candidates_exclude_paused_users() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_010, "paused-retry-user").await;
        let now = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date, window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary, generation_source,
              content_markdown, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-paused-retry")
        .bind("90010")
        .bind("2026-03-07")
        .bind("2026-03-06T16:00:00Z")
        .bind("2026-03-07T16:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("content_refresh_failed")
        .bind("failed fallback")
        .bind(now.as_str())
        .bind(now.as_str())
        .execute(&pool)
        .await
        .expect("seed failed brief");
        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-paused-retry")
        .bind("dedupe-paused-retry")
        .bind("90010")
        .bind("release_smart")
        .bind("default")
        .bind("release-paused")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("hash-paused")
        .bind("[]")
        .bind("[]")
        .bind(128_i64)
        .bind(now.as_str())
        .bind("failed")
        .bind("error")
        .bind("timed out")
        .bind(now.as_str())
        .bind(now.as_str())
        .execute(&pool)
        .await
        .expect("seed failed translation work item");
        sqlx::query("UPDATE users SET paused_at = ? WHERE id = ?")
            .bind(now.as_str())
            .bind("90010")
            .execute(&pool)
            .await
            .expect("pause retry user");

        assert!(
            load_recent_failed_brief_retry_candidates(state.as_ref())
                .await
                .expect("load brief retry candidates")
                .is_empty()
        );
        assert!(
            load_recent_failed_translation_retry_candidates(state.as_ref(), &["release_smart"],)
                .await
                .expect("load translation retry candidates")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn recent_failed_translation_retry_candidates_include_upstream_403() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_006, "translation-retry-403-user").await;
        let now = Utc::now();

        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-upstream-403")
        .bind("dedupe-upstream-403")
        .bind("90006")
        .bind("release_smart")
        .bind("feed_card")
        .bind("release-upstream-403")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("hash-upstream-403")
        .bind("[]")
        .bind("[]")
        .bind(128_i64)
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind("failed")
        .bind("error")
        .bind("AI returned 403 Forbidden: Chat upstream returned 403")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed upstream 403 retry candidate");

        let rows =
            load_recent_failed_translation_retry_candidates(state.as_ref(), &["release_smart"])
                .await
                .expect("load failed translation candidates");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "work-upstream-403");
        assert!(retry_candidate_is_retryable(&rows[0]));
    }

    #[tokio::test]
    async fn recent_failed_translation_retry_candidates_exclude_notification_upstream_403() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_007, "translation-retry-notification-403-user").await;
        let now = Utc::now();
        let error_text = "AI returned 403 Forbidden: Chat upstream returned 403";

        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-notification-upstream-403")
        .bind("dedupe-notification-upstream-403")
        .bind("90007")
        .bind("notification")
        .bind("feed_card")
        .bind("notification-upstream-403")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("hash-notification-upstream-403")
        .bind("[]")
        .bind("[]")
        .bind(128_i64)
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind("failed")
        .bind("error")
        .bind(error_text)
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed notification upstream 403 retry candidate");

        let rows = load_recent_failed_translation_retry_candidates(
            state.as_ref(),
            &["release_summary", "release_detail", "notification"],
        )
        .await
        .expect("load failed translation candidates");

        assert!(rows.is_empty());

        let row = RetryTranslationCandidateRow {
            id: "work-notification-upstream-403".to_owned(),
            scope_user_id: "90007".to_owned(),
            kind: "notification".to_owned(),
            variant: "feed_card".to_owned(),
            entity_id: "notification-upstream-403".to_owned(),
            target_lang: "zh-CN".to_owned(),
            source_hash: "hash-notification-upstream-403".to_owned(),
            source_blocks_json: "[]".to_owned(),
            target_slots_json: "[]".to_owned(),
            result_status: Some("error".to_owned()),
            error_text: Some(error_text.to_owned()),
        };
        assert!(!retry_candidate_is_retryable(&row));
    }

    #[tokio::test]
    async fn recent_failures_retry_loop_stops_when_cancel_requested() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_003, "retry-cancel-user").await;
        seed_task(
            &pool,
            "task-retry-canceled",
            TASK_RETRY_RECENT_FAILURES,
            STATUS_RUNNING,
            1,
        )
        .await;
        sqlx::query("UPDATE job_tasks SET cancel_requested = 1 WHERE id = ?")
            .bind("task-retry-canceled")
            .execute(&pool)
            .await
            .expect("request cancellation");

        let now = Utc::now();
        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-cancel")
        .bind("dedupe-cancel")
        .bind("90003")
        .bind("release_smart")
        .bind("default")
        .bind("release-cancel")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("hash-cancel")
        .bind("[]")
        .bind("[]")
        .bind(128_i64)
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind("failed")
        .bind("error")
        .bind("timed out")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed canceled retry candidate");

        let summary = super::retry_recent_failed_translation_kind(
            state.as_ref(),
            "task-retry-canceled",
            "polish",
            &["release_smart"],
        )
        .await
        .expect("retry loop handles cancellation");

        assert!(summary.canceled);
        assert_eq!(summary.processed, 0);
        let status: String =
            sqlx::query_scalar("SELECT status FROM translation_work_items WHERE id = ?")
                .bind("work-cancel")
                .fetch_one(&pool)
                .await
                .expect("load work status");
        assert_eq!(status, "failed");
    }

    #[tokio::test]
    async fn recent_failures_retry_skips_stale_translation_source_hash() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 90_004, "retry-stale-user").await;
        seed_task(
            &pool,
            "task-retry-stale",
            TASK_RETRY_RECENT_FAILURES,
            STATUS_RUNNING,
            2,
        )
        .await;

        let now = Utc::now();
        sqlx::query(
            r#"
            INSERT INTO starred_repos (
              id, user_id, repo_id, full_name, owner_login, name,
              description, html_url, stargazed_at, is_private, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("star-retry-stale")
        .bind("90004")
        .bind(42_i64)
        .bind("octo/retry-stale")
        .bind("octo")
        .bind("retry-stale")
        .bind("stale retry test")
        .bind("https://github.com/octo/retry-stale")
        .bind(now.to_rfc3339())
        .bind(0_i64)
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed visible repo");
        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-release-retry-stale")
        .bind(42_i64)
        .bind(900_040_i64)
        .bind("node-retry-stale")
        .bind("v2.0.0")
        .bind("Fresh release title")
        .bind("Fresh release body")
        .bind("https://github.com/octo/retry-stale/releases/tag/v2.0.0")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(0_i64)
        .bind(0_i64)
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed current release");

        sqlx::query(
            r#"
            INSERT INTO translation_work_items (
              id, dedupe_key, scope_user_id, kind, variant, entity_id, target_lang,
              protocol_version, model_profile, source_hash, source_blocks_json,
              target_slots_json, token_estimate, deadline_at, status, result_status,
              error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("work-stale")
        .bind("dedupe-stale")
        .bind("90004")
        .bind("release_smart")
        .bind("feed_card")
        .bind("900040")
        .bind("zh-CN")
        .bind("v1")
        .bind("default")
        .bind("stale-source-hash")
        .bind(
            r#"[{"slot":"title","text":"Old release title"},{"slot":"body_markdown","text":"Old body"}]"#,
        )
        .bind(r#"["title_zh","body_md"]"#)
        .bind(128_i64)
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind("failed")
        .bind("error")
        .bind("timed out")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed stale retry candidate");

        let summary = super::retry_recent_failed_translation_kind(
            state.as_ref(),
            "task-retry-stale",
            "polish",
            &["release_smart"],
        )
        .await
        .expect("retry loop handles stale source");

        assert_eq!(summary.processed, 0);
        assert_eq!(summary.skipped, 1);
        let status: String =
            sqlx::query_scalar("SELECT status FROM translation_work_items WHERE id = ?")
                .bind("work-stale")
                .fetch_one(&pool)
                .await
                .expect("load work status");
        assert_eq!(status, "failed");
    }

    #[tokio::test]
    async fn enqueue_brief_history_recompute_preserves_legacy_snapshot_seed() {
        let pool = setup_pool().await;
        let mut state = setup_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("unique app state")
            .config
            .ai = Some(AiConfig {
            base_url: Url::parse("https://example.invalid/").expect("ai base url"),
            model: "test-model".to_owned(),
            api_key: "test-key".to_owned(),
        });
        let now = "2026-03-07T00:00:00Z";

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_utc_time, daily_brief_time_zone,
              created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("user-legacy-seed")
        .bind(1001_i64)
        .bind("legacy-seed")
        .bind("13:00")
        .bind("America/New_York")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy user");

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-legacy-seed")
        .bind("user-legacy-seed")
        .bind("2026-03-07")
        .bind("2026-03-06T13:00:00Z")
        .bind("2026-03-07T13:00:00Z")
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind("legacy")
        .bind("legacy body")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy brief");

        let task_id = enqueue_brief_history_recompute_if_needed(state.as_ref())
            .await
            .expect("enqueue history recompute")
            .expect("task id");

        assert!(!task_id.is_empty());

        let normalized =
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>, Option<String>)>(
                r#"
                SELECT window_start_utc, window_end_utc, effective_time_zone, effective_local_boundary
                FROM briefs
                WHERE id = ?
                "#,
            )
            .bind("brief-legacy-seed")
            .fetch_one(&pool)
            .await
            .expect("load legacy brief");

        assert_eq!(normalized.0.as_deref(), Some("2026-03-06T13:00:00Z"));
        assert_eq!(normalized.1.as_deref(), Some("2026-03-07T13:00:00Z"));
        assert_eq!(normalized.2, None);
        assert_eq!(normalized.3, None);
    }

    #[tokio::test]
    async fn release_reading_backfill_resumes_a_paused_run_with_the_same_window() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'paused', 1, 0, 0, 0, 0, ?, ?)
            "#,
        )
        .bind("backfill-paused")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed paused release reading backfill");

        let task_id = enqueue_release_reading_backfill_if_needed(state.as_ref())
            .await
            .expect("resume paused backfill")
            .expect("backfill task id");
        let (status, window_start, window_end): (String, String, String) = sqlx::query_as(
            "SELECT status, window_start_utc, window_end_utc FROM release_reading_backfill_runs WHERE id = ?",
        )
        .bind("backfill-paused")
        .fetch_one(&pool)
        .await
        .expect("load resumed backfill");

        assert_eq!(status, "queued");
        assert_eq!(window_start, "2026-09-27T00:00:00Z");
        assert_eq!(window_end, "2026-10-27T00:00:00Z");
        let task_payload: String =
            sqlx::query_scalar("SELECT payload_json FROM job_tasks WHERE id = ? AND task_type = ?")
                .bind(task_id)
                .bind(TASK_RELEASE_READING_BACKFILL)
                .fetch_one(&pool)
                .await
                .expect("load resumed backfill task payload");
        let payload: Value = serde_json::from_str(&task_payload).expect("parse backfill payload");
        assert_eq!(payload["run_id"], "backfill-paused");
        assert_eq!(payload["window_start_utc"], "2026-09-27T00:00:00Z");
        assert_eq!(payload["window_end_utc"], "2026-10-27T00:00:00Z");
    }

    #[tokio::test]
    async fn release_reading_backfill_retries_failed_items_without_moving_window() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        for release_id in [7101_i64, 7102, 7103] {
            sqlx::query(
                r#"
                INSERT INTO repo_releases (
                  id, repo_id, release_id, node_id, tag_name, name, body, html_url,
                  published_at, created_at, is_prerelease, is_draft, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("backfill-retry-{release_id}"))
            .bind(710_i64)
            .bind(release_id)
            .bind(format!("node-{release_id}"))
            .bind(format!("v{release_id}"))
            .bind(format!("Release {release_id}"))
            .bind("release body")
            .bind(format!(
                "https://github.com/octo/backfill/releases/tag/v{release_id}"
            ))
            .bind("2026-10-01T00:00:00Z")
            .bind("2026-10-01T00:00:00Z")
            .bind(0_i64)
            .bind(0_i64)
            .bind("2026-10-01T00:00:00Z")
            .execute(&pool)
            .await
            .expect("seed retry release");
        }
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped, error_text, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'failed', 3, 1, 1, 0, 1, ?, ?, ?)
            "#,
        )
        .bind("backfill-failed")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("upstream timeout")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed failed backfill");
        for (release_id, status, error_text) in [
            (7101_i64, "succeeded", None),
            (7102_i64, "failed", Some("timeout")),
            (7103_i64, "skipped", Some("account_disabled")),
        ] {
            sqlx::query(
                r#"
                INSERT INTO release_reading_backfill_items (
                  run_id, release_id, authorized_user_id, published_at, status, error_text, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind("backfill-failed")
            .bind(release_id)
            .bind(Option::<String>::None)
            .bind("2026-10-01T00:00:00Z")
            .bind(status)
            .bind(error_text)
            .bind("2026-10-27T00:00:00Z")
            .execute(&pool)
            .await
            .expect("seed failed backfill item");
        }

        let task_id = enqueue_release_reading_backfill_if_needed(state.as_ref())
            .await
            .expect("retry failed backfill")
            .expect("backfill retry task id");
        let (status, window_start, window_end, failed, waiting):
            (String, String, String, i64, i64) = sqlx::query_as(
                "SELECT status, window_start_utc, window_end_utc, failed, waiting FROM release_reading_backfill_runs WHERE id = ?",
            )
            .bind("backfill-failed")
            .fetch_one(&pool)
            .await
            .expect("load retried backfill");
        assert_eq!(status, "queued");
        assert_eq!(window_start, "2026-09-27T00:00:00Z");
        assert_eq!(window_end, "2026-10-27T00:00:00Z");
        assert_eq!(failed, 0);
        assert_eq!(waiting, 0);
        let item_statuses: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT release_id, status, error_text FROM release_reading_backfill_items WHERE run_id = ? ORDER BY release_id",
        )
        .bind("backfill-failed")
        .fetch_all(&pool)
        .await
        .expect("load retried backfill items");
        assert_eq!(item_statuses[0].1, "succeeded");
        assert_eq!(item_statuses[1].1, "pending");
        assert_eq!(item_statuses[1].2, None);
        assert_eq!(item_statuses[2].1, "skipped");
        let payload: Value = serde_json::from_str(
            &sqlx::query_scalar::<_, String>(
                "SELECT payload_json FROM job_tasks WHERE id = ? AND task_type = ?",
            )
            .bind(task_id)
            .bind(TASK_RELEASE_READING_BACKFILL)
            .fetch_one(&pool)
            .await
            .expect("load retry task payload"),
        )
        .expect("parse retry task payload");
        assert_eq!(payload["run_id"], "backfill-failed");
        assert_eq!(payload["window_start_utc"], "2026-09-27T00:00:00Z");
        assert_eq!(payload["window_end_utc"], "2026-10-27T00:00:00Z");
    }

    #[tokio::test]
    async fn release_reading_backfill_requeues_an_expired_running_run() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              lease_owner, lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'running', 1, 0, 0, 0, 0, ?, ?, ?, ?)
            "#,
        )
        .bind("backfill-expired")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("old-worker")
        .bind("2026-10-27T00:01:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed expired release reading backfill");

        let task_id = enqueue_release_reading_backfill_if_needed(state.as_ref())
            .await
            .expect("recover expired backfill")
            .expect("backfill task id");
        let (status, lease_owner, lease_expires_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, lease_owner, lease_expires_at FROM release_reading_backfill_runs WHERE id = ?",
            )
            .bind("backfill-expired")
            .fetch_one(&pool)
            .await
            .expect("load recovered backfill");

        assert_eq!(status, "queued");
        assert_eq!(lease_owner, None);
        assert_eq!(lease_expires_at, None);
        let queued_run: String = sqlx::query_scalar(
            "SELECT json_extract(payload_json, '$.run_id') FROM job_tasks WHERE id = ?",
        )
        .bind(task_id)
        .fetch_one(&pool)
        .await
        .expect("load recovered backfill task");
        assert_eq!(queued_run, "backfill-expired");
    }

    #[tokio::test]
    async fn release_reading_backfill_backpressure_clears_its_lease() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              lease_owner, lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'running', 1, 0, 0, 0, 0, ?, ?, ?, ?)
            "#,
        )
        .bind("backfill-pressure")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(state.runtime_owner_id.as_str())
        .bind("2099-10-27T00:01:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed backpressure release reading backfill");

        reset_release_reading_backfill_run_after_backpressure(
            state.as_ref(),
            &serde_json::json!({"run_id": "backfill-pressure"}),
        )
        .await
        .expect("requeue backpressure run");

        let (status, lease_owner, lease_expires_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, lease_owner, lease_expires_at FROM release_reading_backfill_runs WHERE id = ?",
            )
            .bind("backfill-pressure")
            .fetch_one(&pool)
            .await
            .expect("load backpressure recovery");
        assert_eq!(status, "queued");
        assert_eq!(lease_owner, None);
        assert_eq!(lease_expires_at, None);
    }

    #[tokio::test]
    async fn release_reading_backfill_deleted_targets_add_to_existing_failures() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              lease_owner, lease_task_id, lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'running', 4, 1, 1, 1, 0, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("backfill-deleted-targets")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(state.runtime_owner_id.as_str())
        .bind("task-deleted-targets")
        .bind("2099-10-27T00:01:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed deleted target backfill");

        finish_release_reading_backfill(
            state.as_ref(),
            "task-deleted-targets",
            "backfill-deleted-targets",
            "failed",
            Some("target_release_deleted"),
        )
        .await
        .expect("finish deleted target backfill");

        let (status, failed, waiting): (String, i64, i64) = sqlx::query_as(
            "SELECT status, failed, waiting FROM release_reading_backfill_runs WHERE id = ?",
        )
        .bind("backfill-deleted-targets")
        .fetch_one(&pool)
        .await
        .expect("load deleted target backfill");
        assert_eq!(status, "failed");
        assert_eq!(failed, 2);
        assert_eq!(waiting, 0);
    }

    #[tokio::test]
    async fn cancel_queued_release_reading_backfill_pauses_its_run() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-10-27T00:00:00Z";
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'queued', 1, 0, 0, 0, 0, ?, ?)
            "#,
        )
        .bind("backfill-cancel-queued")
        .bind(now)
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed queued backfill run");
        sqlx::query(
            r#"
            INSERT INTO job_tasks (
              id, task_type, status, source, payload_json, created_at, updated_at
            ) VALUES (?, ?, 'queued', 'admin', ?, ?, ?)
            "#,
        )
        .bind("task-cancel-queued-backfill")
        .bind(TASK_RELEASE_READING_BACKFILL)
        .bind(json!({"run_id": "backfill-cancel-queued"}).to_string())
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed queued backfill task");

        assert_eq!(
            cancel_task(state.as_ref(), "task-cancel-queued-backfill")
                .await
                .expect("cancel queued backfill"),
            STATUS_CANCELED
        );
        let (task_status, run_status, error_text): (String, String, Option<String>) =
            sqlx::query_as(
                r#"
                SELECT t.status, r.status, r.error_text
                FROM job_tasks t
                JOIN release_reading_backfill_runs r
                  ON json_extract(t.payload_json, '$.run_id') = r.id
                WHERE t.id = ?
                "#,
            )
            .bind("task-cancel-queued-backfill")
            .fetch_one(&pool)
            .await
            .expect("load canceled queued backfill");
        assert_eq!(task_status, STATUS_CANCELED);
        assert_eq!(run_status, "paused");
        assert_eq!(error_text.as_deref(), Some("cancel_requested"));
    }

    #[tokio::test]
    async fn release_reading_backfill_success_rechecks_current_work_item() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-10-27T00:00:00Z";
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              lease_owner, lease_task_id, lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'running', 1, 0, 0, 0, 0, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("backfill-stale-success")
        .bind(now)
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(state.runtime_owner_id.as_str())
        .bind("task-stale-success")
        .bind("2026-10-27T00:30:00Z")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed stale-success backfill run");
        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-release-stale-success")
        .bind(730_i64)
        .bind(7301_i64)
        .bind("node-stale-success")
        .bind("v7.3.1")
        .bind("stale-success release")
        .bind("body")
        .bind("https://github.com/octo/stale-success/releases/tag/v7.3.1")
        .bind("2026-10-01T00:00:00Z")
        .bind("2026-10-01T00:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed stale-success release");
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_items (
              run_id, release_id, authorized_user_id, published_at, status, updated_at
            ) VALUES (?, ?, ?, ?, 'pending', ?)
            "#,
        )
        .bind("backfill-stale-success")
        .bind(7301_i64)
        .bind(Option::<String>::None)
        .bind("2026-10-01T00:00:00Z")
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed stale-success backfill item");
        sqlx::query(
            r#"
            INSERT INTO content_work_items (
              id, canonical_resource_type, canonical_resource_id, pipeline,
              variant, target_lang, source_hash, protocol_version, model_profile,
              source_snapshot_json, configuration_fingerprint, status,
              created_at, updated_at
            ) VALUES (?, 'release', ?, 'polishing', ?, 'zh-CN', ?, ?, ?, '{}', ?, 'superseded', ?, ?)
            "#,
        )
        .bind("work-stale-success")
        .bind("7301")
        .bind(translations::RELEASE_READING_AUTHORIZED_VARIANT)
        .bind("stale-source")
        .bind(content_processing::GLOBAL_PROTOCOL_VERSION)
        .bind("test-model")
        .bind("test-config")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed superseded work item");
        let item = ReleaseReadingBackfillItemRow {
            run_id: "backfill-stale-success".to_owned(),
            release_id: 7301,
            authorized_user_id: None,
            published_at: "2026-10-01T00:00:00Z".to_owned(),
        };
        update_release_reading_backfill_item_checked(
            state.as_ref(),
            "task-stale-success",
            &item,
            "succeeded",
            None,
            Some("work-stale-success"),
        )
        .await
        .expect("classify stale success result");

        let (item_status, item_error, succeeded, failed): (String, Option<String>, i64, i64) =
            sqlx::query_as(
                r#"
                SELECT i.status, i.error_text, r.succeeded, r.failed
                FROM release_reading_backfill_items i
                JOIN release_reading_backfill_runs r ON r.id = i.run_id
                WHERE i.run_id = ? AND i.release_id = ?
                "#,
            )
            .bind("backfill-stale-success")
            .bind(7301_i64)
            .fetch_one(&pool)
            .await
            .expect("load stale-success backfill result");
        assert_eq!(item_status, "failed");
        assert_eq!(item_error.as_deref(), Some("stale_result"));
        assert_eq!(succeeded, 0);
        assert_eq!(failed, 1);
    }

    #[tokio::test]
    async fn release_reading_backfill_follow_up_requeues_a_queued_run() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-10-27T00:00:00Z";
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'queued', 1, 0, 0, 0, 0, ?, ?)
            "#,
        )
        .bind("backfill-follow-up")
        .bind(now)
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("seed queued follow-up run");

        enqueue_release_reading_backfill_follow_up_if_queued(
            state.as_ref(),
            &json!({
                "run_id": "backfill-follow-up",
                "window_start_utc": "2026-09-27T00:00:00Z",
                "window_end_utc": "2026-10-27T00:00:00Z",
                "batch_size": RELEASE_READING_BACKFILL_BATCH_SIZE,
            }),
        )
        .await
        .expect("enqueue follow-up task");

        let (task_type, task_status, task_run_id): (String, String, String) = sqlx::query_as(
            r#"
            SELECT task_type, status, json_extract(payload_json, '$.run_id')
            FROM job_tasks
            WHERE task_type = ?
            ORDER BY created_at DESC, id DESC
            LIMIT 1
            "#,
        )
        .bind(TASK_RELEASE_READING_BACKFILL)
        .fetch_one(&pool)
        .await
        .expect("load follow-up task");
        assert_eq!(task_type, TASK_RELEASE_READING_BACKFILL);
        assert_eq!(task_status, STATUS_QUEUED);
        assert_eq!(task_run_id, "backfill-follow-up");
    }

    #[tokio::test]
    async fn release_reading_backfill_resume_reconciles_deleted_waiting_targets() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'waiting', 2, 1, 0, 1, 0, ?, ?)
            "#,
        )
        .bind("backfill-deleted-waiting")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed deleted waiting backfill");
        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-release-surviving")
        .bind(721_i64)
        .bind(7211_i64)
        .bind("node-surviving")
        .bind("v7.2.11")
        .bind("surviving target")
        .bind("body")
        .bind("https://github.com/octo/surviving/releases/tag/v7.2.11")
        .bind("2026-10-01T00:00:00Z")
        .bind("2026-10-01T00:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind("2026-10-01T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed surviving release");
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_items (
              run_id, release_id, authorized_user_id, published_at, status, updated_at
            ) VALUES (?, ?, ?, ?, 'succeeded', ?)
            "#,
        )
        .bind("backfill-deleted-waiting")
        .bind(7211_i64)
        .bind(Option::<String>::None)
        .bind("2026-10-01T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed surviving backfill item");

        let task_id = enqueue_release_reading_backfill_if_needed(state.as_ref())
            .await
            .expect("resume deleted waiting backfill")
            .expect("resumed backfill task id");
        let waiting: i64 =
            sqlx::query_scalar("SELECT waiting FROM release_reading_backfill_runs WHERE id = ?")
                .bind("backfill-deleted-waiting")
                .fetch_one(&pool)
                .await
                .expect("load reconciled waiting counter");
        assert_eq!(waiting, 0);

        sqlx::query(
            "UPDATE release_reading_backfill_runs SET status = 'running', lease_owner = ?, lease_task_id = ?, lease_expires_at = ? WHERE id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .bind(&task_id)
        .bind("2099-10-27T00:01:00Z")
        .bind("backfill-deleted-waiting")
        .execute(&pool)
        .await
        .expect("claim resumed deleted waiting backfill");
        finish_release_reading_backfill(
            state.as_ref(),
            &task_id,
            "backfill-deleted-waiting",
            "failed",
            Some("target_release_deleted"),
        )
        .await
        .expect("finish deleted waiting backfill");

        let (status, failed, waiting): (String, i64, i64) = sqlx::query_as(
            "SELECT status, failed, waiting FROM release_reading_backfill_runs WHERE id = ?",
        )
        .bind("backfill-deleted-waiting")
        .fetch_one(&pool)
        .await
        .expect("load deleted waiting backfill result");
        assert_eq!(status, "failed");
        assert_eq!(failed, 1);
        assert_eq!(waiting, 0);
    }

    #[tokio::test]
    async fn release_reading_backfill_missing_target_keeps_owned_lease_until_finish() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_runs (
              id, started_at, window_start_utc, window_end_utc, status,
              total, succeeded, failed, waiting, skipped,
              lease_owner, lease_task_id, lease_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, 'running', 1, 0, 0, 0, 0, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("backfill-missing-target")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-09-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind(state.runtime_owner_id.as_str())
        .bind("task-missing-target")
        .bind("2099-10-27T00:01:00Z")
        .bind("2026-10-27T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed missing-target backfill");
        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-release-missing-target")
        .bind(720_i64)
        .bind(7201_i64)
        .bind("node-missing-target")
        .bind("v7.2.1")
        .bind("missing target")
        .bind("body")
        .bind("https://github.com/octo/missing-target/releases/tag/v7.2.1")
        .bind("2026-10-01T00:00:00Z")
        .bind("2026-10-01T00:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind("2026-10-01T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed missing-target release");
        sqlx::query(
            r#"
            INSERT INTO release_reading_backfill_items (
              run_id, release_id, authorized_user_id, published_at, status, updated_at
            ) VALUES (?, ?, ?, ?, 'pending', ?)
            "#,
        )
        .bind("backfill-missing-target")
        .bind(7201_i64)
        .bind(Option::<String>::None)
        .bind("2026-10-01T00:00:00Z")
        .bind("2026-10-27T00:00:00Z")
        .execute(&pool)
        .await
        .expect("seed missing-target item");
        sqlx::query("DELETE FROM repo_releases WHERE release_id = ?")
            .bind(7201_i64)
            .execute(&pool)
            .await
            .expect("delete release and cascade missing target item");

        let item = ReleaseReadingBackfillItemRow {
            run_id: "backfill-missing-target".to_owned(),
            release_id: 7201,
            authorized_user_id: None,
            published_at: "2026-10-01T00:00:00Z".to_owned(),
        };
        update_release_reading_backfill_item(
            state.as_ref(),
            "task-missing-target",
            &item,
            "failed",
            Some("target_release_deleted"),
        )
        .await
        .expect("missing target is accounted at terminal sweep");

        let status: String =
            sqlx::query_scalar("SELECT status FROM release_reading_backfill_runs WHERE id = ?")
                .bind("backfill-missing-target")
                .fetch_one(&pool)
                .await
                .expect("load missing-target run");
        assert_eq!(status, "running");
        finish_release_reading_backfill(
            state.as_ref(),
            "task-missing-target",
            "backfill-missing-target",
            "failed",
            Some("target_release_deleted"),
        )
        .await
        .expect("finish missing-target backfill");
        let failed: i64 =
            sqlx::query_scalar("SELECT failed FROM release_reading_backfill_runs WHERE id = ?")
                .bind("backfill-missing-target")
                .fetch_one(&pool)
                .await
                .expect("load missing-target failure count");
        assert_eq!(failed, 1);
    }

    #[tokio::test]
    async fn enqueue_brief_history_recompute_runs_even_when_ai_is_disabled() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_utc_time, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("user-legacy-no-ai")
        .bind(1002_i64)
        .bind("legacy-no-ai")
        .bind("08:00")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy user");

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-legacy-no-ai")
        .bind("user-legacy-no-ai")
        .bind("2026-03-07")
        .bind("legacy")
        .bind("legacy body")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy brief");

        let task_id = enqueue_brief_history_recompute_if_needed(state.as_ref())
            .await
            .expect("enqueue history recompute without ai");

        assert!(task_id.is_some());

        let queued = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_tasks
            WHERE task_type = ?
            "#,
        )
        .bind(TASK_BRIEF_HISTORY_RECOMPUTE)
        .fetch_one(&pool)
        .await
        .expect("count history recompute tasks");

        assert_eq!(queued, 1);
    }

    #[tokio::test]
    async fn execute_brief_history_recompute_marks_failed_rows_out_of_legacy_bootstrap() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        sqlx::query(
            r#"
            INSERT INTO users (
              id, github_user_id, login,
              daily_brief_utc_time, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("user-legacy-failed-bootstrap")
        .bind(1003_i64)
        .bind("legacy-failed-bootstrap")
        .bind("08:00")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy user");

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-legacy-failed-bootstrap")
        .bind("user-legacy-failed-bootstrap")
        .bind("2026-03-07")
        .bind("legacy")
        .bind("legacy body")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert legacy brief");

        let task_id = enqueue_brief_history_recompute_if_needed(state.as_ref())
            .await
            .expect("enqueue history recompute")
            .expect("task id");

        let err = execute_brief_history_recompute_task(state.as_ref(), &task_id)
            .await
            .expect_err("irrecoverable legacy brief should fail recompute");
        assert!(
            err.to_string()
                .contains("brief history recompute failed for all legacy briefs"),
            "{err:#}"
        );

        let generation_source = sqlx::query_scalar::<_, String>(
            r#"
            SELECT generation_source
            FROM briefs
            WHERE id = ?
            "#,
        )
        .bind("brief-legacy-failed-bootstrap")
        .fetch_one(&pool)
        .await
        .expect("load failed brief generation source");
        assert_eq!(generation_source, "history_recompute_failed");

        sqlx::query(
            r#"
            UPDATE job_tasks
            SET status = ?, finished_at = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(STATUS_FAILED)
        .bind(now)
        .bind(now)
        .bind(&task_id)
        .execute(&pool)
        .await
        .expect("mark original recompute task finished");

        let next_task_id = enqueue_brief_history_recompute_if_needed(state.as_ref())
            .await
            .expect("requeue bootstrap after failed rows are marked");

        assert!(next_task_id.is_some());
        assert_ne!(next_task_id.as_deref(), Some(task_id.as_str()));

        let queued = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_tasks
            WHERE task_type = ?
            "#,
        )
        .bind(TASK_BRIEF_HISTORY_RECOMPUTE)
        .fetch_one(&pool)
        .await
        .expect("count history recompute tasks");

        assert_eq!(queued, 2);
    }

    #[tokio::test]
    async fn enqueue_brief_refresh_content_if_needed_detects_outdated_normalized_briefs() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1004, "brief-refresh").await;
        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-candidate")
        .bind("1004")
        .bind("2026-03-07")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-07T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("scheduled")
        .bind("## 概览\n\n- 旧格式\n")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert refresh candidate");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue brief refresh")
            .expect("task id");

        assert!(!task_id.is_empty());
        let queued = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_tasks
            WHERE task_type = ?
            "#,
        )
        .bind(TASK_BRIEF_REFRESH_CONTENT)
        .fetch_one(&pool)
        .await
        .expect("count refresh tasks");
        assert_eq!(queued, 1);
    }

    #[tokio::test]
    async fn enqueue_brief_refresh_content_if_needed_skips_unrefreshable_time_zones() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1014, "brief-refresh-unsupported-tz").await;
        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-unsupported-tz")
        .bind("1014")
        .bind("2026-03-07")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-07T00:00:00Z")
        .bind("Mars/Olympus")
        .bind("08:00")
        .bind("scheduled")
        .bind("## 概览\n\n- 旧格式\n")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert unsupported time zone candidate");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue brief refresh");

        assert!(task_id.is_none());
        let queued = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_tasks
            WHERE task_type = ?
            "#,
        )
        .bind(TASK_BRIEF_REFRESH_CONTENT)
        .fetch_one(&pool)
        .await
        .expect("count refresh tasks");
        assert_eq!(queued, 0);
    }

    #[tokio::test]
    async fn enqueue_brief_refresh_content_if_needed_detects_v2_structure_drift() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1016, "brief-refresh-structure-drift").await;
        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-structure-drift")
        .bind("1016")
        .bind("2026-03-07")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-07T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("scheduled")
        .bind(
            "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=501) · 2026-03-06T12:00:00Z · [GitHub Release](https://github.com/acme/rocket/releases/tag/v1.0.0)  \n  fix: release lines should stay nested  \n  paragraph drift\n\n## 获星与关注\n\n### 获星\n\n- 本时间窗口内没有新的获星动态。\n\n### 关注\n\n- 本时间窗口内没有新的关注动态。\n",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert structure drift brief");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue brief refresh")
            .expect("task id");

        assert!(!task_id.is_empty());
        let queued = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM job_tasks
            WHERE task_type = ?
            "#,
        )
        .bind(TASK_BRIEF_REFRESH_CONTENT)
        .fetch_one(&pool)
        .await
        .expect("count refresh tasks");
        assert_eq!(queued, 1);
    }

    #[tokio::test]
    async fn execute_brief_refresh_content_task_updates_existing_snapshot_in_place() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1005, "brief-refresh-run").await;
        sqlx::query(
            r#"
            UPDATE users
            SET daily_brief_utc_time = ?, daily_brief_local_time = ?, daily_brief_time_zone = ?
            WHERE id = ?
            "#,
        )
        .bind("00:00")
        .bind("08:00")
        .bind("Asia/Shanghai")
        .bind("1005")
        .execute(&pool)
        .await
        .expect("update brief refresh user prefs");

        sqlx::query(
            r#"
            INSERT INTO starred_repos (
              id, user_id, repo_id, full_name, owner_login, name,
              description, html_url, stargazed_at, is_private, updated_at,
              owner_avatar_url, open_graph_image_url, uses_custom_open_graph_image
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)
            "#,
        )
        .bind("star-refresh-run")
        .bind("1005")
        .bind(1_i64)
        .bind("acme/rocket")
        .bind("acme")
        .bind("rocket")
        .bind(Option::<String>::None)
        .bind("https://github.com/acme/rocket")
        .bind(now)
        .bind(now)
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind(0_i64)
        .execute(&pool)
        .await
        .expect("insert starred repo");

        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-refresh-run")
        .bind(1_i64)
        .bind(501_i64)
        .bind("node-refresh-run")
        .bind("v1.0.0")
        .bind("v1.0.0")
        .bind("fix: tighten release brief formatting")
        .bind("https://github.com/acme/rocket/releases/tag/v1.0.0")
        .bind("2026-03-06T12:00:00Z")
        .bind("2026-03-06T12:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert repo release");

        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-refresh-stale")
        .bind(1_i64)
        .bind(999_i64)
        .bind("node-refresh-stale")
        .bind("v0.9.0")
        .bind("v0.9.0")
        .bind("old release")
        .bind("https://github.com/acme/rocket/releases/tag/v0.9.0")
        .bind("2026-03-05T12:00:00Z")
        .bind("2026-03-05T12:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert stale repo release");

        sqlx::query(
            r#"
            INSERT INTO social_activity_events (
              id, user_id, kind, repo_id, repo_full_name, actor_github_user_id,
              actor_login, actor_avatar_url, actor_html_url, occurred_at, detected_at, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("social-refresh-run")
        .bind("1005")
        .bind("follower_received")
        .bind(Option::<i64>::None)
        .bind(Option::<String>::None)
        .bind(7001_i64)
        .bind("alice")
        .bind(Option::<String>::None)
        .bind("https://github.com/alice")
        .bind("2026-03-06T18:00:00Z")
        .bind("2026-03-06T18:00:00Z")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert social event");

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-existing")
        .bind("1005")
        .bind("2026-03-07")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-07T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("scheduled")
        .bind("```markdown\n## 概览\n\n- 旧日报\n```")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert existing brief");

        sqlx::query(
            r#"
            INSERT INTO brief_release_memberships (
              brief_id, release_id, release_ts_utc, ordinal, created_at
            )
            VALUES (?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-existing")
        .bind(999_i64)
        .bind("2026-03-06T08:00:00Z")
        .bind(0_i64)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert stale membership");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue refresh")
            .expect("task id");

        let result = execute_brief_refresh_content_task(state.as_ref(), &task_id)
            .await
            .expect("execute refresh task");
        assert_eq!(result["succeeded"].as_u64(), Some(1));
        assert_eq!(result["failed"].as_u64(), Some(0));

        let row = sqlx::query_as::<_, (String, String, String)>(
            r#"
            SELECT id, generation_source, content_markdown
            FROM briefs
            WHERE id = ?
            "#,
        )
        .bind("brief-refresh-existing")
        .fetch_one(&pool)
        .await
        .expect("load refreshed brief");
        assert_eq!(row.0, "brief-refresh-existing");
        assert_eq!(row.1, "content_refresh");
        assert!(row.2.contains("## 项目更新"));
        assert!(row.2.contains("## 获星与关注"));
        assert!(row.2.contains("### 关注"));
        assert!(
            row.2
                .contains("### 获星\n\n- 本时间窗口内没有新的获星动态。")
        );
        assert!(!row.2.contains("## 概览"));
        assert!(!row.2.trim_start().starts_with("```"));
        assert!(
            row.2
                .contains("[v1.0.0](/acme/rocket/releases/tag/v1.0.0?from=briefs)")
        );
        assert!(!row.2.contains("release=999"));
        assert!(row.2.contains("[@alice](https://github.com/alice)"));

        let memberships = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT release_id
            FROM brief_release_memberships
            WHERE brief_id = ?
            ORDER BY ordinal ASC
            "#,
        )
        .bind("brief-refresh-existing")
        .fetch_all(&pool)
        .await
        .expect("load refreshed memberships");
        assert_eq!(memberships, vec![501]);
    }

    #[tokio::test]
    async fn execute_brief_refresh_content_task_rewrites_v2_structure_drift_in_place() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1017, "brief-refresh-v2-drift").await;
        sqlx::query(
            r#"
            UPDATE users
            SET daily_brief_utc_time = ?, daily_brief_local_time = ?, daily_brief_time_zone = ?
            WHERE id = ?
            "#,
        )
        .bind("00:00")
        .bind("08:00")
        .bind("Asia/Shanghai")
        .bind("1017")
        .execute(&pool)
        .await
        .expect("update brief refresh user prefs");

        sqlx::query(
            r#"
            INSERT INTO starred_repos (
              id, user_id, repo_id, full_name, owner_login, name,
              description, html_url, stargazed_at, is_private, updated_at,
              owner_avatar_url, open_graph_image_url, uses_custom_open_graph_image
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)
            "#,
        )
        .bind("star-refresh-v2-drift")
        .bind("1017")
        .bind(1_i64)
        .bind("acme/rocket")
        .bind("acme")
        .bind("rocket")
        .bind(Option::<String>::None)
        .bind("https://github.com/acme/rocket")
        .bind(now)
        .bind(now)
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind(0_i64)
        .execute(&pool)
        .await
        .expect("insert starred repo");

        sqlx::query(
            r#"
            INSERT INTO repo_releases (
              id, repo_id, release_id, node_id, tag_name, name, body, html_url,
              published_at, created_at, is_prerelease, is_draft, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("repo-refresh-v2-drift")
        .bind(1_i64)
        .bind(601_i64)
        .bind("node-refresh-v2-drift")
        .bind("v1.1.0")
        .bind("v1.1.0")
        .bind("fix: keep nested bullets stable")
        .bind("https://github.com/acme/rocket/releases/tag/v1.1.0")
        .bind("2026-03-06T12:00:00Z")
        .bind("2026-03-06T12:00:00Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert repo release");

        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-v2-drift")
        .bind("1017")
        .bind("2026-03-07")
        .bind("2026-03-06T00:00:00Z")
        .bind("2026-03-07T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("scheduled")
        .bind("## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.1.0](/?tab=briefs&release=601) · 2026-03-06T12:00:00Z · [GitHub Release](https://github.com/acme/rocket/releases/tag/v1.1.0)  \n  fix: keep nested bullets stable  \n  paragraph drift\n\n## 获星与关注\n\n### 获星\n\n- 本时间窗口内没有新的获星动态。\n\n### 关注\n\n- 本时间窗口内没有新的关注动态。\n")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert v2 drift brief");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue refresh")
            .expect("task id");

        let result = execute_brief_refresh_content_task(state.as_ref(), &task_id)
            .await
            .expect("execute refresh task");
        assert_eq!(result["succeeded"].as_u64(), Some(1));
        assert_eq!(result["failed"].as_u64(), Some(0));

        let row = sqlx::query_as::<_, (String, String, String)>(
            r#"
            SELECT id, generation_source, content_markdown
            FROM briefs
            WHERE id = ?
            "#,
        )
        .bind("brief-refresh-v2-drift")
        .fetch_one(&pool)
        .await
        .expect("load refreshed brief");
        assert_eq!(row.0, "brief-refresh-v2-drift");
        assert_eq!(row.1, "content_refresh");
        assert!(!row.2.contains("暂未生成变更摘要"));
        assert!(!row.2.contains("  - fix: keep nested bullets stable"));
        assert!(!row.2.contains("stable  \n"));
        assert!(
            row.2
                .contains("[v1.1.0](/acme/rocket/releases/tag/v1.1.0?from=briefs)")
        );
        assert!(
            row.2
                .contains("## 获星与关注\n\n- 本时间窗口内没有新的获星或关注动态。")
        );
    }

    #[tokio::test]
    async fn execute_brief_refresh_content_task_keeps_failed_candidates_retryable() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = "2026-03-07T00:00:00Z";

        seed_user(&pool, 1015, "brief-refresh-failed").await;
        sqlx::query(
            r#"
            INSERT INTO briefs (
              id, user_id, date,
              window_start_utc, window_end_utc,
              effective_time_zone, effective_local_boundary,
              generation_source, content_markdown, created_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind("brief-refresh-invalid-window")
        .bind("1015")
        .bind("2026-03-07")
        .bind("not-a-rfc3339")
        .bind("2026-03-07T00:00:00Z")
        .bind("Asia/Shanghai")
        .bind("08:00")
        .bind("scheduled")
        .bind("## 概览\n\n- 旧格式\n")
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert invalid refresh candidate");

        let task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("enqueue refresh")
            .expect("task id");

        let err = execute_brief_refresh_content_task(state.as_ref(), &task_id)
            .await
            .expect_err("refresh should fail for invalid stored window");
        assert!(
            err.to_string()
                .contains("brief content refresh failed for all candidate briefs")
        );

        let generation_source = sqlx::query_scalar::<_, String>(
            r#"
            SELECT generation_source
            FROM briefs
            WHERE id = ?
            "#,
        )
        .bind("brief-refresh-invalid-window")
        .fetch_one(&pool)
        .await
        .expect("load failed refresh marker");
        assert_eq!(generation_source, "content_refresh_failed");

        let retry_task_id = enqueue_brief_refresh_content_if_needed(state.as_ref())
            .await
            .expect("re-enqueue refresh")
            .expect("retry task id");
        assert!(!retry_task_id.is_empty());
    }

    #[tokio::test]
    async fn account_pause_maintenance_recovers_missed_run_and_is_idempotent() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 901, "inactive-account").await;
        seed_user(&pool, 902, "recent-account").await;
        seed_user(&pool, 903, "disabled-account").await;

        sqlx::query("UPDATE users SET last_active_at = ?, is_disabled = ? WHERE id = ?")
            .bind("2026-02-01T00:00:00Z")
            .bind(0_i64)
            .bind("901")
            .execute(&pool)
            .await
            .expect("mark inactive account");
        sqlx::query("UPDATE users SET last_active_at = ?, is_disabled = ? WHERE id = ?")
            .bind("2026-03-06T23:00:00Z")
            .bind(0_i64)
            .bind("902")
            .execute(&pool)
            .await
            .expect("mark recent account");
        sqlx::query("UPDATE users SET last_active_at = ?, is_disabled = ? WHERE id = ?")
            .bind("2026-01-01T00:00:00Z")
            .bind(1_i64)
            .bind("903")
            .execute(&pool)
            .await
            .expect("mark disabled account");

        // 10:00 Asia/Shanghai: the 03:15 local run was missed and must recover.
        let now = Utc
            .with_ymd_and_hms(2026, 3, 7, 2, 0, 0)
            .single()
            .expect("valid datetime");
        assert_eq!(
            run_account_pause_maintenance_if_due(state.as_ref(), now)
                .await
                .expect("run account pause maintenance"),
            Some(1)
        );
        assert_eq!(
            run_account_pause_maintenance_if_due(state.as_ref(), now)
                .await
                .expect("repeat account pause maintenance"),
            None
        );

        let rows = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT id, paused_at FROM users WHERE id IN ('901', '902', '903') ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .expect("load pause state");
        assert!(rows[0].1.is_some());
        assert_eq!(rows[1].1, None);
        assert_eq!(rows[2].1, None);
    }

    #[tokio::test]
    async fn release_evidence_is_idempotent_and_keeps_public_and_authorized_scopes_separate() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        seed_user(&pool, 1, "alice").await;
        let public_request = ReleaseEvidenceRequest {
            release_id: 10,
            repo_id: 20,
            repo_full_name: "acme/octo-rill".to_owned(),
            base_tag: "v1.0.0".to_owned(),
            head_tag: "v1.1.0".to_owned(),
            audience_user_id: None,
            source_revision: "release-10-revision".to_owned(),
        };
        let first = super::ensure_release_evidence(state.as_ref(), public_request.clone())
            .await
            .expect("queue public release evidence");
        let second = super::ensure_release_evidence(state.as_ref(), public_request)
            .await
            .expect("reuse public release evidence");
        assert_eq!(first.reference.snapshot_id, second.reference.snapshot_id);
        assert_eq!(first.reference.task_id, second.reference.task_id);
        assert_eq!(first.reference.status, STATUS_QUEUED);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND status IN ('queued', 'running')",
            )
            .bind(TASK_RELEASE_EVIDENCE)
            .fetch_one(&pool)
            .await
            .expect("count public evidence tasks"),
            1
        );
        assert!(
            super::load_release_evidence_snapshot(
                state.as_ref(),
                first.reference.snapshot_id.as_str(),
                None,
            )
            .await
            .expect("load public evidence")
            .is_some()
        );
        assert!(
            super::load_release_evidence_snapshot(
                state.as_ref(),
                first.reference.snapshot_id.as_str(),
                Some("1"),
            )
            .await
            .expect("probe public evidence from authorized scope")
            .is_none()
        );

        let private = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                audience_user_id: Some("1".to_owned()),
                ..ReleaseEvidenceRequest {
                    release_id: 10,
                    repo_id: 20,
                    repo_full_name: "acme/octo-rill".to_owned(),
                    base_tag: "v1.0.0".to_owned(),
                    head_tag: "v1.1.0".to_owned(),
                    audience_user_id: None,
                    source_revision: "release-10-revision".to_owned(),
                }
            },
        )
        .await
        .expect("queue authorized release evidence");
        assert_ne!(first.reference.snapshot_id, private.reference.snapshot_id);
        assert!(
            super::load_release_evidence_snapshot(
                state.as_ref(),
                private.reference.snapshot_id.as_str(),
                Some("1"),
            )
            .await
            .expect("load authorized evidence")
            .is_some()
        );
        assert!(
            super::load_release_evidence_snapshot(
                state.as_ref(),
                private.reference.snapshot_id.as_str(),
                Some("2"),
            )
            .await
            .expect("probe authorized evidence from another user")
            .is_none()
        );
    }

    #[tokio::test]
    async fn release_evidence_source_revision_is_part_of_snapshot_identity() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let first = ReleaseEvidenceRequest {
            release_id: 10,
            repo_id: 20,
            repo_full_name: "acme/octo-rill".to_owned(),
            base_tag: "v1.0.0".to_owned(),
            head_tag: "v1.1.0".to_owned(),
            audience_user_id: None,
            source_revision: "revision-a".to_owned(),
        };
        let second = ReleaseEvidenceRequest {
            source_revision: "revision-b".to_owned(),
            ..first.clone()
        };

        let first_snapshot = super::ensure_release_evidence(state.as_ref(), first)
            .await
            .expect("queue first revision evidence");
        let second_snapshot = super::ensure_release_evidence(state.as_ref(), second)
            .await
            .expect("queue second revision evidence");

        assert_ne!(
            first_snapshot.reference.snapshot_id,
            second_snapshot.reference.snapshot_id
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM release_evidence_snapshots WHERE release_id = 10",
            )
            .fetch_one(&pool)
            .await
            .expect("count revision-specific snapshots"),
            2
        );
    }

    #[tokio::test]
    async fn release_evidence_index_isolated_by_source_revision() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let first = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                release_id: 11,
                repo_id: 21,
                repo_full_name: "acme/evidence".to_owned(),
                base_tag: "v1.0.0".to_owned(),
                head_tag: "v1.1.0".to_owned(),
                audience_user_id: None,
                source_revision: "revision-a".to_owned(),
            },
        )
        .await
        .expect("queue first indexed evidence");
        let second = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                release_id: 11,
                repo_id: 21,
                repo_full_name: "acme/evidence".to_owned(),
                base_tag: "v1.0.0".to_owned(),
                head_tag: "v1.1.0".to_owned(),
                audience_user_id: None,
                source_revision: "revision-b".to_owned(),
            },
        )
        .await
        .expect("queue second indexed evidence");
        let expiry = (Utc::now() + Duration::minutes(5)).to_rfc3339();
        for (snapshot_id, task_id) in [
            (
                first.reference.snapshot_id.as_str(),
                first
                    .reference
                    .task_id
                    .as_deref()
                    .expect("first evidence task"),
            ),
            (
                second.reference.snapshot_id.as_str(),
                second
                    .reference
                    .task_id
                    .as_deref()
                    .expect("second evidence task"),
            ),
        ] {
            sqlx::query(
                "UPDATE release_evidence_snapshots SET status = 'running', task_id = ?, lease_owner = ?, lease_expires_at = ? WHERE id = ?",
            )
            .bind(task_id)
            .bind(state.runtime_owner_id.as_str())
            .bind(&expiry)
            .bind(snapshot_id)
            .execute(&pool)
            .await
            .expect("seed running indexed evidence");
        }

        for (snapshot_id, task_id, marker) in [
            (
                first.reference.snapshot_id.as_str(),
                first
                    .reference
                    .task_id
                    .as_deref()
                    .expect("first evidence task"),
                "first",
            ),
            (
                second.reference.snapshot_id.as_str(),
                second
                    .reference
                    .task_id
                    .as_deref()
                    .expect("second evidence task"),
                "second",
            ),
        ] {
            super::persist_release_evidence_collection(
                state.as_ref(),
                task_id,
                snapshot_id,
                ReleaseEvidenceCollection {
                    snapshot: json!({"source_revision": marker}),
                    resources: vec![ReleaseEvidenceResource {
                        kind: "blob",
                        key: "README.md".to_owned(),
                        side: "head",
                        payload: json!({"marker": marker}),
                    }],
                    content_hash: format!("hash-{marker}"),
                },
            )
            .await
            .expect("publish revision-scoped evidence");
        }

        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT resource_key, payload_json FROM release_evidence_index WHERE repo_id = 21 ORDER BY resource_key",
        )
        .fetch_all(&pool)
        .await
        .expect("load revision-scoped evidence resources");
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].0, rows[1].0);
        assert!(rows.iter().any(|row| row.1.contains("first")));
        assert!(rows.iter().any(|row| row.1.contains("second")));
    }

    #[tokio::test]
    async fn recover_release_evidence_requeues_retryable_failures_once() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let now = Utc::now();
        let request = ReleaseEvidenceRequest {
            release_id: 30,
            repo_id: 40,
            repo_full_name: "acme/recovery".to_owned(),
            base_tag: "v1.0.0".to_owned(),
            head_tag: "v1.1.0".to_owned(),
            audience_user_id: None,
            source_revision: "recovery-revision".to_owned(),
        };
        sqlx::query(
            r#"
            INSERT INTO release_evidence_snapshots (
              id, request_key, release_id, repo_id, repo_full_name, audience,
              audience_user_id, source_revision, base_tag, head_tag, status,
              attempt_count, next_retry_at, retry_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, 'public', NULL, ?, ?, ?, 'failed', ?, ?, ?, ?, ?)
            "#,
        )
        .bind("recovery-snapshot")
        .bind(request.request_key())
        .bind(request.release_id)
        .bind(request.repo_id)
        .bind(&request.repo_full_name)
        .bind(&request.source_revision)
        .bind(&request.base_tag)
        .bind(&request.head_tag)
        .bind(1_i64)
        .bind((now - Duration::seconds(1)).to_rfc3339())
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed retryable failed evidence");

        recover_release_evidence_snapshots(state.as_ref())
            .await
            .expect("recover retryable evidence");
        recover_release_evidence_snapshots(state.as_ref())
            .await
            .expect("repeat evidence recovery");

        let (status, task_id, next_retry_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, task_id, next_retry_at FROM release_evidence_snapshots WHERE id = 'recovery-snapshot'",
            )
            .fetch_one(&pool)
            .await
            .expect("load recovered evidence");
        assert_eq!(status, STATUS_QUEUED);
        assert!(task_id.is_some());
        assert_eq!(next_retry_at, None);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM job_tasks WHERE task_type = ? AND status IN ('queued', 'running')",
            )
            .bind(TASK_RELEASE_EVIDENCE)
            .fetch_one(&pool)
            .await
            .expect("count recovered evidence tasks"),
            1
        );

        let exhausted = ReleaseEvidenceRequest {
            release_id: 31,
            ..request.clone()
        };
        sqlx::query(
            r#"
            INSERT INTO release_evidence_snapshots (
              id, request_key, release_id, repo_id, repo_full_name, audience,
              audience_user_id, source_revision, base_tag, head_tag, status,
              attempt_count, next_retry_at, retry_expires_at, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, 'public', NULL, ?, ?, ?, 'failed', ?, ?, ?, ?, ?)
            "#,
        )
        .bind("exhausted-snapshot")
        .bind(exhausted.request_key())
        .bind(exhausted.release_id)
        .bind(exhausted.repo_id)
        .bind(&exhausted.repo_full_name)
        .bind(&exhausted.source_revision)
        .bind(&exhausted.base_tag)
        .bind(&exhausted.head_tag)
        .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
        .bind((now - Duration::seconds(1)).to_rfc3339())
        .bind((now + Duration::hours(1)).to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed exhausted evidence");
        recover_release_evidence_snapshots(state.as_ref())
            .await
            .expect("recover exhausted evidence");
        let exhausted_status: String = sqlx::query_scalar(
            "SELECT status FROM release_evidence_snapshots WHERE id = 'exhausted-snapshot'",
        )
        .fetch_one(&pool)
        .await
        .expect("load exhausted evidence");
        assert_eq!(exhausted_status, STATUS_FAILED);

        sqlx::query(
            r#"
            INSERT INTO release_evidence_snapshots (
              id, request_key, release_id, repo_id, repo_full_name, audience,
              audience_user_id, source_revision, base_tag, head_tag, status,
              attempt_count, task_id, lease_owner, lease_expires_at, created_at, updated_at
            ) VALUES ('expired-running-snapshot', ?, ?, ?, ?, 'public', NULL, ?, ?, ?, 'running', ?, 'expired-task', 'old-owner', ?, ?, ?)
            "#,
        )
        .bind("expired-running-request")
        .bind(request.release_id)
        .bind(request.repo_id)
        .bind(&request.repo_full_name)
        .bind(&request.source_revision)
        .bind(&request.base_tag)
        .bind(&request.head_tag)
        .bind(RELEASE_EVIDENCE_MAX_ATTEMPTS)
        .bind((now - Duration::minutes(1)).to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed exhausted running evidence");
        sqlx::query(
            r#"
            INSERT INTO content_work_items (
              id, canonical_resource_type, canonical_resource_id, pipeline,
              variant, target_lang, source_hash, protocol_version, model_profile,
              source_snapshot_json, configuration_fingerprint, status,
              evidence_snapshot_id, evidence_status, created_at, updated_at
            ) VALUES (
              'expired-running-work', 'release', '30', 'polishing',
              'public', 'zh-CN', 'recovery-source', ?, 'test-model',
              '{}', 'test-config', 'queued', 'expired-running-snapshot', 'pending', ?, ?
            )
            "#,
        )
        .bind(content_processing::GLOBAL_PROTOCOL_VERSION)
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed pending evidence work item");
        recover_release_evidence_snapshots(state.as_ref())
            .await
            .expect("recover exhausted running evidence");
        let exhausted_running: (String, Option<String>) = sqlx::query_as(
            "SELECT status, last_error_code FROM release_evidence_snapshots WHERE id = 'expired-running-snapshot'",
        )
        .fetch_one(&pool)
        .await
        .expect("load exhausted running evidence");
        assert_eq!(exhausted_running.0, STATUS_FAILED);
        assert_eq!(
            exhausted_running.1.as_deref(),
            Some("release_evidence_attempt_limit")
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT evidence_status FROM content_work_items WHERE id = 'expired-running-work'",
            )
            .fetch_one(&pool)
            .await
            .expect("load terminal evidence work status"),
            "failed"
        );

        sqlx::query(
            r#"
            INSERT INTO release_evidence_snapshots (
              id, request_key, release_id, repo_id, repo_full_name, audience,
              audience_user_id, source_revision, base_tag, head_tag, status,
              attempt_count, retry_expires_at, task_id, lease_owner, lease_expires_at, created_at, updated_at
            ) VALUES ('expired-window-running-snapshot', ?, ?, ?, ?, 'public', NULL, ?, ?, ?, 'running', 1, ?, 'expired-window-task', 'old-owner', ?, ?, ?)
            "#,
        )
        .bind("expired-window-running-request")
        .bind(request.release_id)
        .bind(request.repo_id)
        .bind(&request.repo_full_name)
        .bind(&request.source_revision)
        .bind(&request.base_tag)
        .bind(&request.head_tag)
        .bind((now - Duration::minutes(1)).to_rfc3339())
        .bind((now - Duration::minutes(1)).to_rfc3339())
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("seed expired-window running evidence");
        recover_release_evidence_snapshots(state.as_ref())
            .await
            .expect("recover expired-window running evidence");
        let expired_window_code: Option<String> = sqlx::query_scalar(
            "SELECT last_error_code FROM release_evidence_snapshots WHERE id = 'expired-window-running-snapshot'",
        )
        .fetch_one(&pool)
        .await
        .expect("load expired-window error");
        assert_eq!(
            expired_window_code.as_deref(),
            Some("release_evidence_retry_window_expired")
        );
    }

    #[tokio::test]
    async fn release_evidence_lease_heartbeat_and_publish_fence_reject_stale_owner() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let request = ReleaseEvidenceRequest {
            release_id: 50,
            repo_id: 60,
            repo_full_name: "acme/lease".to_owned(),
            base_tag: "v1.0.0".to_owned(),
            head_tag: "v1.1.0".to_owned(),
            audience_user_id: None,
            source_revision: "lease-revision".to_owned(),
        };
        let queued = super::ensure_release_evidence(state.as_ref(), request)
            .await
            .expect("queue lease evidence");
        let old_expiry = (Utc::now() + Duration::seconds(30)).to_rfc3339();
        sqlx::query(
            "UPDATE release_evidence_snapshots SET status = 'running', task_id = ?, lease_owner = ?, lease_expires_at = ? WHERE id = ?",
        )
        .bind("lease-task")
        .bind(state.runtime_owner_id.as_str())
        .bind(&old_expiry)
        .bind(&queued.reference.snapshot_id)
        .execute(&pool)
        .await
        .expect("seed running lease");

        assert!(
            renew_release_evidence_lease(
                state.as_ref(),
                "lease-task",
                queued.reference.snapshot_id.as_str()
            )
            .await
            .expect("renew evidence lease")
        );
        let renewed_expiry: String = sqlx::query_scalar(
            "SELECT lease_expires_at FROM release_evidence_snapshots WHERE id = ?",
        )
        .bind(&queued.reference.snapshot_id)
        .fetch_one(&pool)
        .await
        .expect("load renewed lease");
        assert!(renewed_expiry > old_expiry);

        sqlx::query(
            "UPDATE release_evidence_snapshots SET lease_owner = 'other-runtime-owner' WHERE id = ?",
        )
        .bind(&queued.reference.snapshot_id)
        .execute(&pool)
        .await
        .expect("replace evidence lease owner");
        let publish_error = super::persist_release_evidence_collection(
            state.as_ref(),
            "lease-task",
            queued.reference.snapshot_id.as_str(),
            super::ReleaseEvidenceCollection {
                snapshot: json!({}),
                resources: Vec::new(),
                content_hash: "stale-worker".to_owned(),
            },
        )
        .await
        .expect_err("stale worker must not publish evidence");
        assert!(publish_error.to_string().contains("lease was lost"));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM release_evidence_index WHERE repo_id = 60",
            )
            .fetch_one(&pool)
            .await
            .expect("count stale evidence resources"),
            0
        );
        assert!(
            !renew_release_evidence_lease(
                state.as_ref(),
                "lease-task",
                queued.reference.snapshot_id.as_str()
            )
            .await
            .expect("check lost evidence lease")
        );

        sqlx::query(
            "UPDATE release_evidence_snapshots SET lease_owner = ?, lease_expires_at = ? WHERE id = ?",
        )
        .bind(state.runtime_owner_id.as_str())
        .bind((Utc::now() - Duration::seconds(1)).to_rfc3339())
        .bind(&queued.reference.snapshot_id)
        .execute(&pool)
        .await
        .expect("expire current evidence lease");
        let expired_error = super::persist_release_evidence_collection(
            state.as_ref(),
            "lease-task",
            queued.reference.snapshot_id.as_str(),
            super::ReleaseEvidenceCollection {
                snapshot: json!({}),
                resources: Vec::new(),
                content_hash: "expired-worker".to_owned(),
            },
        )
        .await
        .expect_err("expired worker must not publish evidence");
        assert!(expired_error.to_string().contains("lease was lost"));
    }

    #[tokio::test]
    async fn release_evidence_claim_does_not_cross_claim_same_runtime_owner() {
        let pool = setup_pool().await;
        let state = setup_state(pool.clone());
        let queued = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                release_id: 51,
                repo_id: 61,
                repo_full_name: "acme/claim-ownership".to_owned(),
                base_tag: "v1.0.0".to_owned(),
                head_tag: "v1.1.0".to_owned(),
                audience_user_id: None,
                source_revision: "claim-ownership-revision".to_owned(),
            },
        )
        .await
        .expect("queue claim ownership evidence");
        let snapshot_id = queued.reference.snapshot_id.as_str();

        super::claim_release_evidence_snapshot(state.as_ref(), "first-task", snapshot_id)
            .await
            .expect("first worker claims evidence snapshot");
        let second_claim =
            super::claim_release_evidence_snapshot(state.as_ref(), "second-task", snapshot_id)
                .await
                .expect_err("second worker must not replace an unexpired lease");
        assert!(
            second_claim
                .to_string()
                .contains("already owned or not ready to retry")
        );

        let (status, task_id, lease_owner): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, task_id, lease_owner FROM release_evidence_snapshots WHERE id = ?",
            )
            .bind(snapshot_id)
            .fetch_one(&pool)
            .await
            .expect("load claim ownership evidence");
        assert_eq!(status, STATUS_RUNNING);
        assert_eq!(task_id.as_deref(), Some("first-task"));
        assert_eq!(
            lease_owner.as_deref(),
            Some(state.runtime_owner_id.as_str())
        );
    }

    #[test]
    fn release_evidence_rate_limited_forbidden_is_retryable() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-ratelimit-remaining",
            reqwest::header::HeaderValue::from_static("0"),
        );
        let failure = super::release_evidence_http_failure(
            reqwest::StatusCode::FORBIDDEN,
            &headers,
            "API rate limit exceeded",
            "public",
        );
        assert_eq!(failure.code, "github_unavailable");
        assert!(failure.retryable);
    }

    #[tokio::test]
    async fn authorized_release_evidence_shares_request_budget_across_connections() {
        let pool = setup_pool().await;
        let mut state = setup_state(pool.clone());
        seed_user(&pool, 701, "evidence-budget").await;
        for (index, token) in [(1_i64, "first-token"), (2_i64, "second-token")] {
            let encrypted = state
                .encryption_key
                .encrypt_str(token)
                .expect("encrypt evidence budget token");
            sqlx::query(
                r#"
                INSERT INTO github_connections (
                  id, user_id, github_user_id, login, access_token_ciphertext,
                  access_token_nonce, scopes, linked_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(format!("evidence-budget-connection-{index}"))
            .bind("701")
            .bind(40_701_i64 + index)
            .bind(format!("evidence-budget-{index}"))
            .bind(encrypted.ciphertext)
            .bind(encrypted.nonce)
            .bind("repo")
            .bind(format!("2026-03-07T00:0{index}:00Z"))
            .bind(format!("2026-03-07T00:0{index}:00Z"))
            .execute(&pool)
            .await
            .expect("seed evidence budget connection");
        }

        let request_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let request_count_for_server = std::sync::Arc::clone(&request_count);
        let app = Router::new().fallback(any(move |_request: Request<Body>| {
            let request_count = std::sync::Arc::clone(&request_count_for_server);
            async move {
                request_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"message": "bad credentials"})),
                )
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind evidence budget GitHub mock");
        let address = listener
            .local_addr()
            .expect("read evidence budget mock address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve evidence budget GitHub mock");
        });
        Arc::get_mut(&mut state)
            .expect("own evidence budget state")
            .github_rest_api_base =
            Url::parse(&format!("http://{address}/")).expect("parse evidence budget mock URL");

        let request = ReleaseEvidenceRequest {
            release_id: 701,
            repo_id: 702,
            repo_full_name: "acme/evidence-budget".to_owned(),
            base_tag: "v1.0.0".to_owned(),
            head_tag: "v1.1.0".to_owned(),
            audience_user_id: Some("701".to_owned()),
            source_revision: "evidence-budget-revision".to_owned(),
        };
        let mut budget = crate::github::CompareBudget::new(std::time::Duration::from_secs(1), 1);
        let failure =
            super::collect_release_evidence_with_budget(state.as_ref(), &request, &mut budget)
                .await
                .expect_err("second authorized connection must not reset the budget");
        assert_eq!(failure.code, "github_unavailable");
        assert_eq!(budget.attempts(), 1);
        assert_eq!(
            request_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the shared budget must stop before the second connection makes a request"
        );
    }

    #[tokio::test]
    async fn release_evidence_rejects_non_ahead_compare_status() {
        let pool = setup_pool().await;
        let mut state = setup_state(pool.clone());
        let app = Router::new().fallback(any(|_request: Request<Body>| async move {
            (
                StatusCode::OK,
                Json(json!({
                    "status": "identical",
                    "ahead_by": 0,
                    "behind_by": 0,
                    "total_commits": 0,
                    "base_commit": {"sha": "base"},
                    "merge_base_commit": {"sha": "merge"},
                    "head_commit": {"sha": "head"},
                    "commits": [],
                    "files": []
                })),
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind non-ahead GitHub mock");
        let address = listener.local_addr().expect("read non-ahead mock address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve non-ahead GitHub mock");
        });
        Arc::get_mut(&mut state)
            .expect("own non-ahead evidence state")
            .github_rest_api_base =
            Url::parse(&format!("http://{address}/")).expect("parse non-ahead mock URL");

        let queued = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                release_id: 12,
                repo_id: 22,
                repo_full_name: "acme/non-ahead".to_owned(),
                base_tag: "v1.0.0".to_owned(),
                head_tag: "v1.0.1".to_owned(),
                audience_user_id: None,
                source_revision: "non-ahead-revision".to_owned(),
            },
        )
        .await
        .expect("queue non-ahead evidence");
        let task_id = queued.reference.task_id.clone().expect("non-ahead task id");
        let payload =
            sqlx::query_scalar::<_, String>("SELECT payload_json FROM job_tasks WHERE id = ?")
                .bind(&task_id)
                .fetch_one(&pool)
                .await
                .expect("load non-ahead task payload")
                .parse::<Value>()
                .expect("parse non-ahead task payload");

        let execution_error =
            super::execute_release_evidence_task(state.as_ref(), &task_id, &payload)
                .await
                .expect_err("non-ahead evidence must not become ready");
        // The terminal snapshot state is written through the SQLite write
        // coordinator, so wait for it to settle instead of trusting a single
        // read on a saturated runner.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (status, error_code): (String, Option<String>) = loop {
            let observed: (String, Option<String>) = sqlx::query_as(
                "SELECT status, last_error_code FROM release_evidence_snapshots WHERE id = ?",
            )
            .bind(&queued.reference.snapshot_id)
            .fetch_one(&pool)
            .await
            .expect("load non-ahead evidence status");
            if observed.0 != STATUS_RUNNING || std::time::Instant::now() >= deadline {
                break observed;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert_eq!(
            status, STATUS_FAILED,
            "snapshot stayed {status} after the bounded wait; last_error_code={error_code:?}; task error: {execution_error:#}"
        );
        assert_eq!(error_code.as_deref(), Some("github_evidence_insufficient"));
    }

    #[tokio::test]
    async fn release_evidence_worker_collects_bounded_snapshot_from_deterministic_github_mock() {
        let pool = setup_pool().await;
        let mut state = setup_state(pool.clone());
        let app = Router::new().fallback(any(|request: Request<Body>| async move {
            let path = request.uri().path();
            let payload = if path.contains("/compare/v1.0.0...v1.1.0") {
                json!({
                    "status": "ahead",
                    "ahead_by": 1,
                    "behind_by": 0,
                    "total_commits": 1,
                    "base_commit": {"sha": "base"},
                    "merge_base_commit": {"sha": "merge"},
                    "head_commit": {"sha": "head"},
                    "commits": [{"sha": "commit-1", "commit": {"message": "Improve reading"}}],
                    "files": [{"filename": "src/lib.rs", "status": "modified", "additions": 1, "deletions": 1, "changes": 2, "patch": "@@"}]
                })
            } else if path.contains("/commits/v1.1.0") {
                json!({"sha": "head", "commit": {"message": "Improve reading"}})
            } else if path.contains("/git/trees/base") {
                json!({"tree": [{"path": "src/lib.rs", "type": "blob", "sha": "base-blob", "mode": "100644"}], "truncated": false})
            } else if path.contains("/git/trees/head") {
                json!({"tree": [{"path": "src/lib.rs", "type": "blob", "sha": "head-blob", "mode": "100644"}], "truncated": false})
            } else if path.contains("/git/blobs/base-blob") {
                json!({"encoding": "base64", "content": base64::engine::general_purpose::STANDARD.encode("old title\n")})
            } else if path.contains("/git/blobs/head-blob") {
                json!({"encoding": "base64", "content": base64::engine::general_purpose::STANDARD.encode("new title\n")})
            } else {
                return (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})));
            };
            (StatusCode::OK, Json(payload))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind deterministic GitHub mock");
        let address = listener.local_addr().expect("read GitHub mock address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve deterministic GitHub mock");
        });
        Arc::get_mut(&mut state)
            .expect("own test state")
            .github_rest_api_base =
            Url::parse(&format!("http://{address}/")).expect("parse GitHub mock URL");

        let queued = super::ensure_release_evidence(
            state.as_ref(),
            ReleaseEvidenceRequest {
                release_id: 11,
                repo_id: 21,
                repo_full_name: "acme/octo-rill".to_owned(),
                base_tag: "v1.0.0".to_owned(),
                head_tag: "v1.1.0".to_owned(),
                audience_user_id: None,
                source_revision: "revision-11".to_owned(),
            },
        )
        .await
        .expect("queue mocked evidence");
        let task_id = queued.reference.task_id.clone().expect("evidence task id");
        let result = super::execute_release_evidence_task(
            state.as_ref(),
            task_id.as_str(),
            &sqlx::query_scalar::<_, String>("SELECT payload_json FROM job_tasks WHERE id = ?")
                .bind(&task_id)
                .fetch_one(&pool)
                .await
                .expect("load evidence task payload")
                .parse::<Value>()
                .expect("parse evidence task payload"),
        )
        .await
        .expect("collect mocked evidence");
        assert_eq!(result["status"], json!("ready"));
        let snapshot = super::load_release_evidence_snapshot(
            state.as_ref(),
            queued.reference.snapshot_id.as_str(),
            None,
        )
        .await
        .expect("load collected evidence")
        .expect("collected evidence snapshot");
        assert_eq!(snapshot.reference.status, "ready");
        assert_eq!(
            snapshot.snapshot.as_ref().expect("snapshot payload")["coverage_complete"],
            json!(true)
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM release_evidence_index WHERE repo_id = 21 AND audience = 'public'",
            )
            .fetch_one(&pool)
            .await
            .expect("count collected evidence resources"),
            7
        );
    }
}
