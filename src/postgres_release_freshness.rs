//! Dashboard adaptive Release freshness for the PostgreSQL runtime.
//!
//! `POST /api/sync/all?return_mode=task_id` marks its `sync.access_refresh`
//! task with `dashboard_adaptive_release_freshness`. At the start of that
//! task's Release phase this module freezes the evaluation instant, the
//! effective repository count, the Release queue pressure, the worker
//! concurrency, the active Dashboard tasks and the persisted policy profile,
//! then decides per repository whether to fetch, reuse a fresh ledger fact or
//! reuse a running single-repository refresh.
//!
//! Every decision is clamped to a 1–30 minute window and written to
//! `public.repo_release_watchers`, where the admin freshness audit endpoint
//! reads it. The window matrix is fixed:
//!
//! - portfolio size grows the window (`latest < balanced < capacity`);
//! - a repository shared by more users shrinks it;
//! - queue and active-task pressure only widen it.
//!
//! Nothing here calls GitHub, and the account-level sync's ledger writes stay
//! in [`crate::postgres_repo_sync_ledger`]: reusing a fresh cache or a running
//! refresh writes no ledger fact.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};

/// Shape version of the task-level and per-repository assessment payloads.
pub(crate) const POLICY_VERSION: i64 = 1;
pub(crate) const MIN_WINDOW_MINUTES: i64 = 1;
pub(crate) const MAX_WINDOW_MINUTES: i64 = 30;

/// Frozen Release queue pressure at the moment the policy was evaluated.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Pressure {
    pub(crate) queued_work_items: usize,
    pub(crate) running_work_items: usize,
    pub(crate) repo_release_worker_concurrency: usize,
    pub(crate) queue_ratio: f64,
    pub(crate) active_dashboard_tasks: usize,
    pub(crate) queue_pressure_level: String,
    pub(crate) active_task_pressure_level: String,
    pub(crate) pressure_level: String,
}

/// Task-level audit summary stored in `result_json.release_freshness_assessment`
/// and in the `release_freshness_assessed` progress event.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Assessment {
    pub(crate) policy_version: i64,
    pub(crate) profile: String,
    pub(crate) evaluated_at: String,
    pub(crate) effective_repo_count: usize,
    pub(crate) pressure: Pressure,
    pub(crate) min_window_minutes: i64,
    pub(crate) max_window_minutes: i64,
    pub(crate) fetched_count: usize,
    pub(crate) reused_fresh_count: usize,
    pub(crate) reused_running_count: usize,
    pub(crate) queued_count: usize,
    pub(crate) decision_counts: BTreeMap<String, usize>,
}

/// Per-repository audit record stored in `repo_release_watchers`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RepoAssessment {
    pub(crate) policy_version: i64,
    pub(crate) profile: String,
    pub(crate) evaluated_at: String,
    pub(crate) repo_id: i64,
    pub(crate) repo_full_name: String,
    pub(crate) effective_repo_count: usize,
    pub(crate) watcher_user_count: i64,
    /// The repository is absent from the REQ-RRG-001 pool, so the sharing
    /// matrix used the one-user fallback.
    pub(crate) watcher_count_missing: bool,
    pub(crate) portfolio_adjustment: i64,
    pub(crate) sharing_adjustment: i64,
    pub(crate) pressure_adjustment: i64,
    pub(crate) freshness_window_minutes: i64,
    pub(crate) last_success_at: Option<String>,
    pub(crate) decision: String,
    pub(crate) reason_codes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PressureLevel {
    Light,
    Moderate,
    High,
    Saturated,
}

impl PressureLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Moderate => "moderate",
            Self::High => "high",
            Self::Saturated => "saturated",
        }
    }

    fn rank(self) -> usize {
        match self {
            Self::Light => 0,
            Self::Moderate => 1,
            Self::High => 2,
            Self::Saturated => 3,
        }
    }
}

/// The frozen policy. It is mutable only so the caller can accumulate decision
/// counts while assessing repositories one by one.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    profile: String,
    evaluated_at: String,
    effective_repo_count: usize,
    pressure_adjustment: i64,
    assessment: Assessment,
}

impl Policy {
    fn portfolio_adjustment(&self) -> i64 {
        let values = match self.profile.as_str() {
            "latest" => [0, 1, 3, 6],
            "capacity" => [2, 5, 10, 16],
            _ => [0, 2, 5, 9],
        };
        match self.effective_repo_count {
            0..=25 => values[0],
            26..=100 => values[1],
            101..=300 => values[2],
            _ => values[3],
        }
    }

    fn sharing_adjustment(watcher_user_count: i64) -> i64 {
        match watcher_user_count {
            i64::MIN..=1 => 0,
            2..=4 => -1,
            5..=19 => -3,
            _ => -5,
        }
    }

    /// Assess one repository against the frozen policy.
    ///
    /// `watcher_user_count` is `None` when the repository is absent from the
    /// REQ-RRG-001 pool: the sharing matrix then assumes one user and records
    /// `watcher_count_missing`. A repository that already has an in-flight
    /// single-repository refresh is reused; an attempt that ended in failure is
    /// retried before the fresh-cache rule is considered.
    pub(crate) fn assess_repo(
        &self,
        repo_id: i64,
        repo_full_name: &str,
        watcher_user_count: Option<i64>,
        last_success_at: Option<&str>,
        last_error_text: Option<&str>,
        running: bool,
    ) -> RepoAssessment {
        let watcher_count_missing = watcher_user_count.is_none();
        let watcher_user_count = watcher_user_count.unwrap_or(1).max(0);
        let portfolio_adjustment = self.portfolio_adjustment();
        let sharing_adjustment = Self::sharing_adjustment(watcher_user_count);
        let freshness_window_minutes = (MIN_WINDOW_MINUTES
            + portfolio_adjustment
            + sharing_adjustment
            + self.pressure_adjustment)
            .clamp(MIN_WINDOW_MINUTES, MAX_WINDOW_MINUTES);
        let freshness_cutoff = DateTime::parse_from_rfc3339(&self.evaluated_at)
            .ok()
            .map(|value| value.with_timezone(&Utc) - Duration::minutes(freshness_window_minutes));
        let fresh = last_success_at
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .zip(freshness_cutoff)
            .is_some_and(|(last, cutoff)| last.with_timezone(&Utc) >= cutoff);
        let (decision, reason_codes) = if running {
            ("reused_running", vec!["existing_work_item".to_owned()])
        } else if last_error_text.is_some() {
            ("fetch", vec!["failed_attempt".to_owned()])
        } else if fresh {
            ("reused_fresh", vec!["within_window".to_owned()])
        } else if last_success_at.is_some() {
            ("fetch", vec!["outside_window".to_owned()])
        } else {
            ("fetch", vec!["no_prior_success".to_owned()])
        };
        let mut reason_codes = reason_codes;
        if watcher_count_missing {
            reason_codes.push("watcher_count_missing".to_owned());
        }
        RepoAssessment {
            policy_version: POLICY_VERSION,
            profile: self.profile.clone(),
            evaluated_at: self.evaluated_at.clone(),
            repo_id,
            repo_full_name: repo_full_name.to_owned(),
            effective_repo_count: self.effective_repo_count,
            watcher_user_count,
            watcher_count_missing,
            portfolio_adjustment,
            sharing_adjustment,
            pressure_adjustment: self.pressure_adjustment,
            freshness_window_minutes,
            last_success_at: last_success_at.map(str::to_owned),
            decision: decision.to_owned(),
            reason_codes,
        }
    }

    /// Accumulate one decision into the task-level summary.
    pub(crate) fn record_decision(&mut self, assessment: &RepoAssessment) {
        let decision = assessment.decision.as_str();
        *self
            .assessment
            .decision_counts
            .entry(decision.to_owned())
            .or_default() += 1;
        match decision {
            "fetch" => {
                self.assessment.fetched_count += 1;
                self.assessment.queued_count += 1;
            }
            "reused_fresh" => self.assessment.reused_fresh_count += 1,
            "reused_running" => self.assessment.reused_running_count += 1,
            _ => {}
        }
        let window = assessment.freshness_window_minutes;
        let decided = self.assessment.decision_counts.values().sum::<usize>();
        if decided <= 1 {
            self.assessment.min_window_minutes = window;
            self.assessment.max_window_minutes = window;
        } else {
            self.assessment.min_window_minutes = self.assessment.min_window_minutes.min(window);
            self.assessment.max_window_minutes = self.assessment.max_window_minutes.max(window);
        }
    }

    pub(crate) fn snapshot(&self) -> Assessment {
        self.assessment.clone()
    }
}

fn pressure_level_from_queue(queue_ratio: f64) -> PressureLevel {
    if queue_ratio < 1.0 {
        PressureLevel::Light
    } else if queue_ratio < 2.0 {
        PressureLevel::Moderate
    } else if queue_ratio < 4.0 {
        PressureLevel::High
    } else {
        PressureLevel::Saturated
    }
}

fn pressure_level_from_active_tasks(active_tasks: usize) -> PressureLevel {
    match active_tasks {
        0..=1 => PressureLevel::Light,
        2..=3 => PressureLevel::Moderate,
        4..=7 => PressureLevel::High,
        _ => PressureLevel::Saturated,
    }
}

fn pressure_adjustment(profile: &str, level: PressureLevel) -> i64 {
    let values = match profile {
        "latest" => [0, 2, 5, 9],
        "capacity" => [0, 6, 12, 20],
        _ => [0, 3, 7, 12],
    };
    values[level.rank()]
}

/// Build a policy for a fixed instant and pressure level. `freeze` is the
/// production entry point; this keeps the matrix unit-testable without a
/// database.
pub(crate) fn policy_at(
    profile: &str,
    evaluated_at: &str,
    effective_repo_count: usize,
    pressure: Pressure,
) -> Policy {
    let profile =
        crate::admin_runtime::normalize_dashboard_release_freshness_profile(profile).to_owned();
    let level = match pressure.pressure_level.as_str() {
        "saturated" => PressureLevel::Saturated,
        "high" => PressureLevel::High,
        "moderate" => PressureLevel::Moderate,
        _ => PressureLevel::Light,
    };
    let pressure_adjustment = pressure_adjustment(profile.as_str(), level);
    let mut decision_counts = BTreeMap::new();
    decision_counts.insert("fetch".to_owned(), 0);
    decision_counts.insert("reused_fresh".to_owned(), 0);
    decision_counts.insert("reused_running".to_owned(), 0);
    Policy {
        profile: profile.clone(),
        evaluated_at: evaluated_at.to_owned(),
        effective_repo_count,
        pressure_adjustment,
        assessment: Assessment {
            policy_version: POLICY_VERSION,
            profile,
            evaluated_at: evaluated_at.to_owned(),
            effective_repo_count,
            pressure,
            min_window_minutes: MIN_WINDOW_MINUTES,
            max_window_minutes: MIN_WINDOW_MINUTES,
            fetched_count: 0,
            reused_fresh_count: 0,
            reused_running_count: 0,
            queued_count: 0,
            decision_counts,
        },
    }
}

/// Load the persisted Dashboard policy profile, defaulting to `balanced` when
/// the settings row is missing or unreadable.
pub(crate) async fn load_profile(pool: &PgPool) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT dashboard_release_freshness_profile FROM public.admin_runtime_settings LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|profile| {
        crate::admin_runtime::normalize_dashboard_release_freshness_profile(profile.as_str())
            .to_owned()
    })
    .unwrap_or_else(|| crate::admin_runtime::DEFAULT_DASHBOARD_RELEASE_FRESHNESS_PROFILE.to_owned())
}

/// Freeze the evaluation instant, queue pressure, concurrency, active
/// Dashboard task count and profile for one Release phase.
pub(crate) async fn freeze(
    pool: &PgPool,
    profile: &str,
    effective_repo_count: usize,
) -> Result<Policy> {
    let queued_work_items = count_work_items(pool, "queued").await?;
    let running_work_items = count_work_items(pool, "running").await?;
    let repo_release_worker_concurrency =
        crate::postgres_tasks::load_repo_release_concurrency(pool).await;
    let queue_ratio = (queued_work_items + running_work_items) as f64
        / repo_release_worker_concurrency.max(1) as f64;
    let active_dashboard_tasks = load_active_dashboard_task_count(pool).await?;
    let queue_pressure_level = pressure_level_from_queue(queue_ratio);
    let active_task_pressure_level = pressure_level_from_active_tasks(active_dashboard_tasks);
    let pressure_level = queue_pressure_level.max(active_task_pressure_level);
    let evaluated_at = Utc::now().to_rfc3339();
    let pressure = Pressure {
        queued_work_items,
        running_work_items,
        repo_release_worker_concurrency,
        queue_ratio,
        active_dashboard_tasks,
        queue_pressure_level: queue_pressure_level.as_str().to_owned(),
        active_task_pressure_level: active_task_pressure_level.as_str().to_owned(),
        pressure_level: pressure_level.as_str().to_owned(),
    };
    Ok(policy_at(
        profile,
        evaluated_at.as_str(),
        effective_repo_count,
        pressure,
    ))
}

async fn count_work_items(pool: &PgPool, status: &str) -> Result<usize> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM public.repo_release_work_items WHERE status = $1",
    )
    .bind(status)
    .fetch_one(pool)
    .await
    .with_context(|| format!("count {status} repo release work items"))?;
    Ok(usize::try_from(count).unwrap_or_default())
}

async fn load_active_dashboard_task_count(pool: &PgPool) -> Result<usize> {
    let payloads = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM public.job_tasks \
         WHERE task_type = 'sync.access_refresh' AND status IN ('queued', 'running')",
    )
    .fetch_all(pool)
    .await
    .context("load active dashboard access refresh payloads")?;
    Ok(payloads
        .into_iter()
        .filter(|payload| {
            serde_json::from_str::<Value>(payload)
                .ok()
                .and_then(|value| value.get("dashboard_adaptive_release_freshness").cloned())
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
        })
        .count())
}

/// REQ-RRG-001 `watcher_user_count` per repository, from the shared pool.
pub(crate) async fn load_watcher_user_counts(pool: &PgPool) -> Result<HashMap<i64, i64>> {
    let pool_rows = crate::postgres_repo_governance::load_pool(pool)
        .await
        .context("load repo refresh pool for dashboard freshness")?;
    Ok(pool_rows
        .into_iter()
        .map(|repo| (repo.repo_id, repo.watcher_user_count))
        .collect())
}

/// The ledger and work-item facts one repository contributes to a decision.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepoSignals {
    pub(crate) last_success_at: Option<String>,
    pub(crate) last_error_text: Option<String>,
    pub(crate) last_release_count: i64,
    pub(crate) running: bool,
}

#[derive(Debug, FromRow)]
struct LedgerRow {
    repo_id: i64,
    last_success_at: Option<String>,
    last_error_text: Option<String>,
    last_fetched_count: Option<i64>,
}

#[derive(Debug, FromRow)]
struct WorkItemRow {
    repo_id: i64,
}

/// Load the ledger fact and in-flight state for every repository of one task.
pub(crate) async fn load_repo_signals(
    pool: &PgPool,
    repo_ids: &[i64],
) -> Result<HashMap<i64, RepoSignals>> {
    let mut signals: HashMap<i64, RepoSignals> = HashMap::with_capacity(repo_ids.len());
    for row in sqlx::query_as::<_, LedgerRow>(
        "SELECT repo_id, last_success_at, last_error_text, last_fetched_count \
         FROM public.repo_release_sync_state WHERE repo_id = ANY($1)",
    )
    .bind(repo_ids.to_vec())
    .fetch_all(pool)
    .await
    .context("load repo release sync state for dashboard freshness")?
    {
        let entry = signals.entry(row.repo_id).or_default();
        entry.last_success_at = row.last_success_at;
        entry.last_error_text = row.last_error_text;
        entry.last_release_count = row.last_fetched_count.unwrap_or_default();
    }
    for row in sqlx::query_as::<_, WorkItemRow>(
        "SELECT repo_id FROM public.repo_release_work_items \
         WHERE repo_id = ANY($1) AND status = 'running'",
    )
    .bind(repo_ids.to_vec())
    .fetch_all(pool)
    .await
    .context("load running repo release work items for dashboard freshness")?
    {
        signals.entry(row.repo_id).or_default().running = true;
    }
    Ok(signals)
}

/// One per-repository audit intent, written before the fetch phase starts.
#[derive(Debug, Clone)]
pub(crate) struct AuditIntent {
    pub(crate) assessment: RepoAssessment,
    /// `pending` for repositories this run will read, `succeeded` for the
    /// reuse decisions that need no read.
    pub(crate) status: &'static str,
    pub(crate) reused_fresh: bool,
    pub(crate) last_success_at: Option<String>,
    pub(crate) last_release_count: i64,
}

impl AuditIntent {
    pub(crate) fn from_assessment(
        assessment: RepoAssessment,
        last_success_at: Option<String>,
        last_release_count: i64,
    ) -> Self {
        let (status, reused_fresh) = match assessment.decision.as_str() {
            "reused_fresh" => ("succeeded", true),
            "reused_running" => ("succeeded", false),
            _ => ("pending", false),
        };
        Self {
            assessment,
            status,
            reused_fresh,
            last_success_at,
            last_release_count,
        }
    }
}

/// Write the audit rows for one Dashboard Release phase and return the shared
/// work item id for each repository.
///
/// `repo_release_watchers.work_item_id` is a required foreign key, so a
/// repository without a work item gains its shared slot here. The slot lands
/// terminal (`succeeded`) so it never inflates the next freeze's queue
/// pressure; the interactive lane reuses the same row when a user asks for a
/// single-repository refresh.
pub(crate) async fn declare_watchers(
    pool: &PgPool,
    task_id: &str,
    user_id: &str,
    reason: &str,
    now: &str,
    intents: &[AuditIntent],
) -> Result<HashMap<i64, String>> {
    if intents.is_empty() {
        return Ok(HashMap::new());
    }
    let repo_ids: Vec<i64> = intents
        .iter()
        .map(|intent| intent.assessment.repo_id)
        .collect();
    let mut work_items = load_work_item_ids(pool, &repo_ids).await?;
    let missing: Vec<&AuditIntent> = intents
        .iter()
        .filter(|intent| !work_items.contains_key(&intent.assessment.repo_id))
        .collect();
    if !missing.is_empty() {
        let ids: Vec<String> = missing
            .iter()
            .map(|_| crate::local_id::generate_local_id())
            .collect();
        let missing_repo_ids: Vec<i64> = missing
            .iter()
            .map(|intent| intent.assessment.repo_id)
            .collect();
        let missing_names: Vec<String> = missing
            .iter()
            .map(|intent| intent.assessment.repo_full_name.clone())
            .collect();
        let missing_success: Vec<Option<String>> = missing
            .iter()
            .map(|intent| intent.last_success_at.clone())
            .collect();
        let missing_counts: Vec<i64> = missing
            .iter()
            .map(|intent| intent.last_release_count)
            .collect();
        sqlx::query(
            r#"
            INSERT INTO public.repo_release_work_items (
              id, repo_id, repo_full_name, status, request_origin, priority,
              has_new_repo_watchers, deadline_at, last_release_count,
              last_candidate_failures, last_success_at, error_text, created_at,
              started_at, finished_at, updated_at, runtime_owner_id, lease_heartbeat_at
            )
            SELECT item.id, item.repo_id, item.repo_full_name, 'succeeded',
                   'interactive', 2, 0, $6, item.last_release_count, 0,
                   item.last_success_at, NULL, $6, NULL, NULL, $6, NULL, NULL
            FROM unnest($1::text[], $2::bigint[], $3::text[], $4::text[], $5::bigint[])
              AS item(id, repo_id, repo_full_name, last_success_at, last_release_count)
            ON CONFLICT (repo_id) DO NOTHING
            "#,
        )
        .bind(&ids)
        .bind(&missing_repo_ids)
        .bind(&missing_names)
        .bind(&missing_success)
        .bind(&missing_counts)
        .bind(now)
        .execute(pool)
        .await
        .context("create repo release work item slots for dashboard freshness")?;
        // A concurrent Release phase may have won the insert; the database
        // id is authoritative, so read the slots back instead of trusting the
        // ids this call generated.
        work_items.extend(load_work_item_ids(pool, &missing_repo_ids).await?);
    }

    let watcher_ids: Vec<String> = intents
        .iter()
        .map(|_| crate::local_id::generate_local_id())
        .collect();
    let watcher_work_items: Vec<String> = intents
        .iter()
        .map(|intent| -> Result<String> {
            work_items
                .get(&intent.assessment.repo_id)
                .cloned()
                .ok_or_else(|| {
                    anyhow!(
                        "repo release work item missing for repo {}",
                        intent.assessment.repo_id
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let watcher_status: Vec<String> = intents
        .iter()
        .map(|intent| intent.status.to_owned())
        .collect();
    let watcher_reused: Vec<i64> = intents
        .iter()
        .map(|intent| i64::from(intent.reused_fresh))
        .collect();
    let watcher_windows: Vec<i64> = intents
        .iter()
        .map(|intent| intent.assessment.freshness_window_minutes)
        .collect();
    let watcher_decisions: Vec<String> = intents
        .iter()
        .map(|intent| intent.assessment.decision.clone())
        .collect();
    let watcher_assessments: Vec<String> = intents
        .iter()
        .map(|intent| serde_json::to_string(&intent.assessment))
        .collect::<std::result::Result<_, _>>()
        .context("serialize dashboard freshness repository assessment")?;
    sqlx::query(
        r#"
        INSERT INTO public.repo_release_watchers (
          id, work_item_id, task_id, user_id, origin, priority, reason,
          is_new_repo, status, error_text, created_at, updated_at, reused_fresh,
          freshness_window_minutes, freshness_decision, freshness_assessment_json
        )
        SELECT item.id, item.work_item_id, $8, $9, 'interactive', 2, $10, 0,
               item.status, NULL, $11, $11, item.reused_fresh,
               item.window_minutes, item.decision, item.assessment
        FROM unnest(
          $1::text[], $2::text[], $3::text[], $4::bigint[], $5::bigint[],
          $6::text[], $7::text[]
        ) AS item(id, work_item_id, status, reused_fresh, window_minutes, decision, assessment)
        ON CONFLICT (task_id, work_item_id) DO UPDATE SET
          user_id = EXCLUDED.user_id,
          reason = EXCLUDED.reason,
          reused_fresh = EXCLUDED.reused_fresh,
          freshness_window_minutes = EXCLUDED.freshness_window_minutes,
          freshness_decision = EXCLUDED.freshness_decision,
          freshness_assessment_json = EXCLUDED.freshness_assessment_json,
          status = CASE
            WHEN public.repo_release_watchers.status = 'succeeded'
              THEN public.repo_release_watchers.status
            ELSE EXCLUDED.status
          END,
          error_text = EXCLUDED.error_text,
          updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(&watcher_ids)
    .bind(&watcher_work_items)
    .bind(&watcher_status)
    .bind(&watcher_reused)
    .bind(&watcher_windows)
    .bind(&watcher_decisions)
    .bind(&watcher_assessments)
    .bind(task_id)
    .bind(user_id)
    .bind(reason)
    .bind(now)
    .execute(pool)
    .await
    .context("record dashboard freshness watchers")?;
    Ok(work_items)
}

async fn load_work_item_ids(pool: &PgPool, repo_ids: &[i64]) -> Result<HashMap<i64, String>> {
    let rows = sqlx::query_as::<_, (i64, String)>(
        "SELECT repo_id, id FROM public.repo_release_work_items WHERE repo_id = ANY($1)",
    )
    .bind(repo_ids.to_vec())
    .fetch_all(pool)
    .await
    .context("load repo release work items for dashboard freshness")?;
    Ok(rows.into_iter().collect())
}

/// Move the pending watcher rows of one Release phase to their terminal state.
pub(crate) async fn finish_watchers(
    pool: &PgPool,
    task_id: &str,
    outcomes: &[(String, String, Option<String>)],
    now: &str,
) -> Result<()> {
    if outcomes.is_empty() {
        return Ok(());
    }
    let work_items: Vec<String> = outcomes.iter().map(|row| row.0.clone()).collect();
    let statuses: Vec<String> = outcomes.iter().map(|row| row.1.clone()).collect();
    let errors: Vec<Option<String>> = outcomes.iter().map(|row| row.2.clone()).collect();
    sqlx::query(
        r#"
        UPDATE public.repo_release_watchers AS watcher
        SET status = item.status,
            error_text = item.error_text,
            updated_at = $4
        FROM unnest($1::text[], $2::text[], $3::text[])
          AS item(work_item_id, status, error_text)
        WHERE watcher.task_id = $5
          AND watcher.work_item_id = item.work_item_id
          AND watcher.status = 'pending'
        "#,
    )
    .bind(&work_items)
    .bind(&statuses)
    .bind(&errors)
    .bind(now)
    .bind(task_id)
    .execute(pool)
    .await
    .context("finish dashboard freshness watchers")?;
    Ok(())
}

/// Emit the `release_freshness_assessed` progress event at freeze time.
pub(crate) async fn append_assessed_event(
    pool: &PgPool,
    task_id: &str,
    assessment: &Assessment,
    now: DateTime<Utc>,
) -> Result<()> {
    let payload = json!({
        "task_id": task_id,
        "stage": "release_freshness_assessed",
        "assessment": assessment,
    });
    sqlx::query(
        "INSERT INTO public.job_task_events (id, task_id, event_type, payload_json, created_at) \
         VALUES ($1, $2, 'task.progress', $3, $4)",
    )
    .bind(crate::local_id::generate_local_id())
    .bind(task_id)
    .bind(serde_json::to_string(&payload).context("serialize freshness assessment event")?)
    .bind(now)
    .execute(pool)
    .await
    .context("record release freshness assessed event")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressure(level: &str) -> Pressure {
        Pressure {
            queued_work_items: 0,
            running_work_items: 0,
            repo_release_worker_concurrency: 8,
            queue_ratio: 0.0,
            active_dashboard_tasks: 0,
            queue_pressure_level: level.to_owned(),
            active_task_pressure_level: level.to_owned(),
            pressure_level: level.to_owned(),
        }
    }

    fn window(profile: &str, size: usize, sharing: i64, level: &str) -> i64 {
        let policy = policy_at(profile, "2026-12-01T00:00:00+00:00", size, pressure(level));
        policy
            .assess_repo(1, "octo/rill", Some(sharing), None, None, false)
            .freshness_window_minutes
    }

    #[test]
    fn window_matrix_matches_the_fixed_profile_tiers() {
        // 1 + portfolio + sharing + pressure, clamped to 1–30.
        assert_eq!(window("balanced", 10, 1, "light"), 1);
        assert_eq!(window("balanced", 26, 1, "light"), 3);
        assert_eq!(window("balanced", 101, 1, "light"), 6);
        assert_eq!(window("balanced", 301, 1, "light"), 10);
        assert_eq!(window("latest", 301, 1, "light"), 7);
        assert_eq!(window("capacity", 301, 1, "light"), 17);
        assert_eq!(window("capacity", 1, 1, "saturated"), 23);
    }

    #[test]
    fn sharing_a_repository_with_more_users_narrows_the_window() {
        assert_eq!(window("balanced", 101, 0, "light"), 6);
        assert_eq!(window("balanced", 101, 2, "light"), 5);
        assert_eq!(window("balanced", 101, 5, "light"), 3);
        assert_eq!(window("balanced", 101, 20, "light"), 1, "clamped at 1");
        assert_eq!(window("balanced", 101, 20, "moderate"), 4);
    }

    #[test]
    fn pressure_only_widens_the_window_for_every_profile() {
        for profile in ["latest", "balanced", "capacity"] {
            for size in [0usize, 25, 26, 100, 101, 300, 301, 5000] {
                for sharing in [1_i64, 2, 5, 20] {
                    let light = window(profile, size, sharing, "light");
                    let moderate = window(profile, size, sharing, "moderate");
                    let high = window(profile, size, sharing, "high");
                    let saturated = window(profile, size, sharing, "saturated");
                    for value in [light, moderate, high, saturated] {
                        assert!(
                            (MIN_WINDOW_MINUTES..=MAX_WINDOW_MINUTES).contains(&value),
                            "{profile} {size} {sharing} produced {value}"
                        );
                    }
                    assert!(light <= moderate, "{profile} {size} {sharing}");
                    assert!(moderate <= high, "{profile} {size} {sharing}");
                    assert!(high <= saturated, "{profile} {size} {sharing}");
                }
            }
        }
    }

    #[test]
    fn queue_and_active_task_pressure_levels_use_the_documented_tiers() {
        assert_eq!(pressure_level_from_queue(0.0), PressureLevel::Light);
        assert_eq!(pressure_level_from_queue(0.99), PressureLevel::Light);
        assert_eq!(pressure_level_from_queue(1.0), PressureLevel::Moderate);
        assert_eq!(pressure_level_from_queue(2.0), PressureLevel::High);
        assert_eq!(pressure_level_from_queue(4.0), PressureLevel::Saturated);
        assert_eq!(pressure_level_from_active_tasks(1), PressureLevel::Light);
        assert_eq!(pressure_level_from_active_tasks(2), PressureLevel::Moderate);
        assert_eq!(pressure_level_from_active_tasks(4), PressureLevel::High);
        assert_eq!(
            pressure_level_from_active_tasks(8),
            PressureLevel::Saturated
        );
        assert_eq!(
            pressure_level_from_queue(0.5).max(pressure_level_from_active_tasks(5)),
            PressureLevel::High,
            "the higher of the two levels wins"
        );
    }

    #[test]
    fn decision_reuses_a_ledger_fact_inside_the_window_only() {
        // balanced / 10 repos / one user / light → a 1 minute window.
        let policy = policy_at(
            "balanced",
            "2026-12-01T12:00:00+00:00",
            10,
            pressure("light"),
        );
        let fresh = policy.assess_repo(
            1,
            "octo/rill",
            Some(1),
            Some("2026-12-01T11:59:30+00:00"),
            None,
            false,
        );
        assert_eq!(fresh.decision, "reused_fresh");
        assert_eq!(fresh.reason_codes, vec!["within_window"]);
        let edge = policy.assess_repo(
            1,
            "octo/rill",
            Some(1),
            Some("2026-12-01T11:59:00+00:00"),
            None,
            false,
        );
        assert_eq!(
            edge.decision, "reused_fresh",
            "the window edge is inclusive"
        );
        let stale = policy.assess_repo(
            1,
            "octo/rill",
            Some(1),
            Some("2026-12-01T11:58:30+00:00"),
            None,
            false,
        );
        assert_eq!(stale.decision, "fetch");
        assert_eq!(stale.reason_codes, vec!["outside_window"]);
        let running = policy.assess_repo(
            1,
            "octo/rill",
            Some(1),
            Some("2026-12-01T12:00:00+00:00"),
            None,
            true,
        );
        assert_eq!(running.decision, "reused_running");
        let failed = policy.assess_repo(
            1,
            "octo/rill",
            Some(1),
            Some("2026-12-01T11:59:30+00:00"),
            Some("transport: timeout"),
            false,
        );
        assert_eq!(failed.decision, "fetch");
        assert_eq!(failed.reason_codes, vec!["failed_attempt"]);
        let missing = policy.assess_repo(1, "octo/rill", None, None, None, false);
        assert_eq!(missing.decision, "fetch");
        assert!(missing.watcher_count_missing);
        assert_eq!(missing.watcher_user_count, 1);
        assert!(
            missing
                .reason_codes
                .contains(&"watcher_count_missing".to_owned())
        );
    }

    #[test]
    fn decision_counts_track_every_repository_once() {
        let mut policy = policy_at(
            "balanced",
            "2026-12-01T12:00:00+00:00",
            10,
            pressure("light"),
        );
        let decisions = [
            policy.assess_repo(1, "a/one", Some(1), None, None, false),
            policy.assess_repo(
                2,
                "a/two",
                Some(1),
                Some("2026-12-01T11:59:30+00:00"),
                None,
                false,
            ),
            policy.assess_repo(3, "a/three", Some(1), None, None, true),
        ];
        for assessment in &decisions {
            policy.record_decision(assessment);
        }
        let snapshot = policy.snapshot();
        assert_eq!(snapshot.fetched_count, 1);
        assert_eq!(snapshot.queued_count, 1);
        assert_eq!(snapshot.reused_fresh_count, 1);
        assert_eq!(snapshot.reused_running_count, 1);
        assert_eq!(snapshot.decision_counts.get("fetch"), Some(&1));
        assert_eq!(snapshot.min_window_minutes, 1);
        assert_eq!(snapshot.max_window_minutes, 1);
    }
}
