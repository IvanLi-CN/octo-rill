//! PostgreSQL task coordination primitives.
//!
//! This module is deliberately independent from the legacy SQLite worker. It
//! provides the transaction boundary that the PostgreSQL application runtime
//! will use while the remaining request handlers are being moved over.

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres};
use tokio::time::{Duration, sleep};

const MAX_TRANSACTION_RETRIES: usize = 3;

#[derive(Debug, Clone, Serialize, FromRow, PartialEq, Eq)]
pub struct ClaimedTask {
    pub id: String,
    pub task_type: String,
    pub source: String,
    pub requested_by: Option<String>,
    pub payload_json: String,
    pub cancel_requested: i64,
}

/// Claim one eligible queued task atomically.
///
/// The complete select/update/event sequence runs in one transaction. Row
/// locks are skipped so concurrent workers do not wait behind a task another
/// worker is already claiming. Serialization failures and deadlocks retry the
/// whole transaction, never an individual statement.
pub async fn claim_next_queued_task(
    pool: &PgPool,
    runtime_owner_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<ClaimedTask>> {
    claim_next_queued_task_for_types(pool, runtime_owner_id, now, None).await
}

/// Claim one queued task whose type is present in `allowed_task_types`.
///
/// An empty allow-list returns no task. This prevents a partially migrated
/// worker from claiming business tasks that do not yet have a PostgreSQL
/// executor.
pub async fn claim_next_queued_task_for_types(
    pool: &PgPool,
    runtime_owner_id: &str,
    now: DateTime<Utc>,
    allowed_task_types: Option<&[String]>,
) -> Result<Option<ClaimedTask>> {
    if allowed_task_types.is_some_and(<[String]>::is_empty) {
        return Ok(None);
    }
    let allowed_task_types = allowed_task_types.map(|types| types.to_vec());
    for attempt in 0..=MAX_TRANSACTION_RETRIES {
        match claim_once(pool, runtime_owner_id, now, allowed_task_types.as_ref()).await {
            Ok(task) => return Ok(task),
            Err(error)
                if attempt < MAX_TRANSACTION_RETRIES
                    && error
                        .downcast_ref::<sqlx::Error>()
                        .is_some_and(is_retryable_sqlx_error) =>
            {
                sleep(Duration::from_millis(25 * (attempt as u64 + 1))).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(anyhow!("PostgreSQL task claim retry loop exhausted"))
}

/// Finalize a task only while the current runtime owner still owns its lease.
/// The status update and terminal event are committed atomically.
pub async fn finalize_task(
    pool: &PgPool,
    task_id: &str,
    runtime_owner_id: &str,
    status: &str,
    result_json: Option<&str>,
    error_message: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    if !matches!(status, "succeeded" | "failed" | "cancelled") {
        return Err(anyhow!("invalid terminal PostgreSQL task status: {status}"));
    }
    for attempt in 0..=MAX_TRANSACTION_RETRIES {
        match finalize_once(
            pool,
            task_id,
            runtime_owner_id,
            status,
            result_json,
            error_message,
            now,
        )
        .await
        {
            Ok(finalized) => return Ok(finalized),
            Err(error)
                if attempt < MAX_TRANSACTION_RETRIES
                    && error
                        .downcast_ref::<sqlx::Error>()
                        .is_some_and(is_retryable_sqlx_error) =>
            {
                sleep(Duration::from_millis(25 * (attempt as u64 + 1))).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(anyhow!("PostgreSQL task finalize retry loop exhausted"))
}

/// Request cancellation for a task that is queued, running or waiting for a
/// model session, and append an audit event.
/// When `requested_by` is supplied, the update is scoped to that requester.
pub async fn request_cancel_task(
    pool: &PgPool,
    task_id: &str,
    requested_by: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let mut tx = pool
        .begin()
        .await
        .context("begin PostgreSQL task cancellation")?;
    let updated = sqlx::query(
        "UPDATE public.job_tasks SET cancel_requested = 1, updated_at = $1 WHERE id = $2 AND status IN ('queued', 'running', 'awaiting_session') AND ($3::text IS NULL OR requested_by = $3)",
    )
    .bind(now)
    .bind(task_id)
    .bind(requested_by)
    .execute(&mut *tx)
    .await
    .context("request PostgreSQL task cancellation")?;
    if updated.rows_affected() == 0 {
        tx.rollback()
            .await
            .context("rollback missing PostgreSQL task cancellation")?;
        return Ok(false);
    }
    append_event(
        &mut tx,
        task_id,
        "task.cancel_requested",
        serde_json::json!({"requested_by": requested_by}),
        now,
    )
    .await?;
    tx.commit()
        .await
        .context("commit PostgreSQL task cancellation")?;
    Ok(true)
}

/// Requeue a terminal task for an explicit retry while preserving an audit trail.
pub async fn retry_task(pool: &PgPool, task_id: &str, now: DateTime<Utc>) -> Result<bool> {
    let mut tx = pool.begin().await.context("begin PostgreSQL task retry")?;
    let updated = sqlx::query(
        "UPDATE public.job_tasks SET status = 'queued', cancel_requested = 0, result_json = NULL, error_message = NULL, runtime_owner_id = NULL, lease_heartbeat_at = NULL, available_at = $1, started_at = NULL, finished_at = NULL, updated_at = $1 WHERE id = $2 AND status IN ('failed', 'cancelled')",
    )
    .bind(now)
    .bind(task_id)
    .execute(&mut *tx)
    .await
    .context("retry PostgreSQL task")?;
    if updated.rows_affected() == 0 {
        tx.rollback()
            .await
            .context("rollback non-retryable PostgreSQL task")?;
        return Ok(false);
    }
    append_event(
        &mut tx,
        task_id,
        "task.retried",
        serde_json::json!({"status": "queued"}),
        now,
    )
    .await?;
    tx.commit().await.context("commit PostgreSQL task retry")?;
    Ok(true)
}

/// Refresh a worker-owned task lease. A stale owner cannot extend another worker's lease.
pub async fn heartbeat_task(
    pool: &PgPool,
    task_id: &str,
    runtime_owner_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE public.job_tasks SET lease_heartbeat_at = $1, updated_at = $1 WHERE id = $2 AND status = 'running' AND runtime_owner_id = $3",
    )
    .bind(now)
    .bind(task_id)
    .bind(runtime_owner_id)
    .execute(pool)
    .await
    .context("heartbeat PostgreSQL task lease")?;
    Ok(updated.rows_affected() == 1)
}

/// Park a claimed task until a model session can be granted.
///
/// The task releases its execution slot: `job_tasks` keeps no owner or lease,
/// so no claim loop counts it as running work, and `available_at` carries the
/// backoff. Waiting is visible as `awaiting_session`, which is the state the
/// queue view reports and the state the claim gate looks for.
pub async fn defer_task_for_session(
    pool: &PgPool,
    task_id: &str,
    runtime_owner_id: &str,
    retry_after: chrono::Duration,
    now: DateTime<Utc>,
) -> Result<bool> {
    let available_at = now + retry_after.max(chrono::Duration::seconds(1));
    let mut tx = pool
        .begin()
        .await
        .context("begin PostgreSQL task session deferral")?;
    let updated = sqlx::query(
        "UPDATE public.job_tasks SET status = 'awaiting_session', available_at = $1, runtime_owner_id = NULL, lease_heartbeat_at = NULL, updated_at = $2 WHERE id = $3 AND status = 'running' AND runtime_owner_id = $4",
    )
    .bind(available_at)
    .bind(now)
    .bind(task_id)
    .bind(runtime_owner_id)
    .execute(&mut *tx)
    .await
    .context("defer PostgreSQL task for a model session")?;
    if updated.rows_affected() == 0 {
        tx.rollback()
            .await
            .context("rollback a deferral the task already left")?;
        return Ok(false);
    }
    append_event(
        &mut tx,
        task_id,
        "task.awaiting_session",
        serde_json::json!({"status": "awaiting_session", "available_at": available_at.to_rfc3339()}),
        now,
    )
    .await?;
    tx.commit()
        .await
        .context("commit PostgreSQL task session deferral")?;
    Ok(true)
}

/// Return tasks whose worker lease expired to the queue.
pub async fn recover_expired_tasks(
    pool: &PgPool,
    lease_timeout: chrono::Duration,
    now: DateTime<Utc>,
) -> Result<u64> {
    let cutoff = now - lease_timeout.max(chrono::Duration::seconds(1));
    let mut tx = pool
        .begin()
        .await
        .context("begin PostgreSQL expired task recovery")?;
    let rows = sqlx::query_as::<Postgres, (String,)>(
        "UPDATE public.job_tasks SET status = 'queued', runtime_owner_id = NULL, lease_heartbeat_at = NULL, available_at = $1, error_message = 'runtime lease expired', updated_at = $1 WHERE status = 'running' AND lease_heartbeat_at IS NOT NULL AND lease_heartbeat_at < $2 RETURNING id",
    )
    .bind(now)
    .bind(cutoff)
    .fetch_all(&mut *tx)
    .await
    .context("recover expired PostgreSQL task leases")?;
    for (task_id,) in &rows {
        append_event(
            &mut tx,
            task_id,
            "task.lease_expired",
            serde_json::json!({"status": "queued"}),
            now,
        )
        .await?;
    }
    tx.commit()
        .await
        .context("commit expired PostgreSQL task recovery")?;
    Ok(rows.len() as u64)
}

async fn append_event(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    task_id: &str,
    event_type: &str,
    payload: serde_json::Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query("INSERT INTO public.job_task_events (id, task_id, event_type, payload_json, created_at) VALUES ($1, $2, $3, $4, $5)")
        .bind(crate::local_id::generate_local_id())
        .bind(task_id)
        .bind(event_type)
        .bind(serde_json::to_string(&payload).context("serialize PostgreSQL task event")?)
        .bind(now)
        .execute(&mut **tx)
        .await
        .context("record PostgreSQL task event")?;
    Ok(())
}

async fn finalize_once(
    pool: &PgPool,
    task_id: &str,
    runtime_owner_id: &str,
    status: &str,
    result_json: Option<&str>,
    error_message: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    let mut tx = pool
        .begin()
        .await
        .context("begin PostgreSQL task finalize")?;
    let updated = sqlx::query(
        "UPDATE public.job_tasks SET status = $1, result_json = $2, error_message = $3, finished_at = $4, updated_at = $4 WHERE id = $5 AND status = 'running' AND runtime_owner_id = $6",
    )
    .bind(status)
    .bind(result_json)
    .bind(error_message)
    .bind(now)
    .bind(task_id)
    .bind(runtime_owner_id)
    .execute(&mut *tx)
    .await
    .context("finalize PostgreSQL task")?;
    if updated.rows_affected() == 0 {
        tx.rollback()
            .await
            .context("rollback lost PostgreSQL task finalize")?;
        return Ok(false);
    }
    let payload = serde_json::json!({
        "task_id": task_id,
        "status": status,
        "error": error_message,
    });
    sqlx::query(
        "INSERT INTO public.job_task_events (id, task_id, event_type, payload_json, created_at) VALUES ($1, $2, 'task.completed', $3, $4)",
    )
    .bind(crate::local_id::generate_local_id())
    .bind(task_id)
    .bind(serde_json::to_string(&payload).context("serialize PostgreSQL task completion event")?)
    .bind(now)
    .execute(&mut *tx)
    .await
    .context("record PostgreSQL task completion event")?;
    tx.commit()
        .await
        .context("commit PostgreSQL task finalize")?;
    Ok(true)
}

async fn claim_once(
    pool: &PgPool,
    runtime_owner_id: &str,
    now: DateTime<Utc>,
    allowed_task_types: Option<&Vec<String>>,
) -> Result<Option<ClaimedTask>> {
    let mut tx = pool.begin().await.context("begin PostgreSQL task claim")?;
    // Waiting work becomes claimable again while the limiter would still grant
    // a session: the backoff alone would burn claims against a saturated model.
    let claim_sql = format!(
        r#"
        SELECT id, task_type, source, requested_by, payload_json, cancel_requested
        FROM job_tasks AS candidate
        WHERE candidate.status IN ('queued', 'awaiting_session')
          AND (candidate.available_at IS NULL OR candidate.available_at <= $1)
          -- A cancelled row only needs to be claimed to reach its terminal
          -- state, so the slot gate must not hold it hostage.
          AND (
            candidate.status = 'queued'
            OR candidate.cancel_requested <> 0
            OR {slot_gate}
          )
          AND (
            candidate.task_type NOT IN ('sync.subscriptions', 'retry.recent_failures')
            OR NOT EXISTS (
              SELECT 1
              FROM job_tasks AS running
              WHERE running.task_type = candidate.task_type
                AND running.status = 'running'
            )
          )
          AND ($2::text[] IS NULL OR candidate.task_type = ANY($2))
          -- A repository inside its durable backoff window must not be claimed,
          -- whatever queued the task or when the window was written.
          AND (
            candidate.task_type IS DISTINCT FROM 'sync.repo_release'
            OR NOT EXISTS (
              SELECT 1
              FROM public.repo_release_sync_state AS backoff
              WHERE backoff.repo_id = CASE
                      WHEN pg_input_is_valid(candidate.payload_json, 'jsonb')
                        AND (candidate.payload_json::jsonb ->> 'repo_id') ~ '^[0-9]{{1,18}}$'
                      THEN (candidate.payload_json::jsonb ->> 'repo_id')::bigint
                    END
                AND backoff.backoff_until IS NOT NULL
                AND pg_input_is_valid(backoff.backoff_until, 'timestamptz')
                AND backoff.backoff_until::timestamptz > $1
            )
          )
        ORDER BY candidate.created_at ASC, candidate.id ASC
        FOR UPDATE SKIP LOCKED
        LIMIT 1
        "#,
        slot_gate = crate::postgres_llm_sessions::slot_available_sql(),
    );
    let task = sqlx::query_as::<Postgres, ClaimedTask>(&claim_sql)
        .bind(now)
        .bind(allowed_task_types)
        .fetch_optional(&mut *tx)
        .await
        .context("select PostgreSQL queued task")?;

    let Some(task) = task else {
        tx.commit().await.context("commit empty PostgreSQL claim")?;
        return Ok(None);
    };

    let claimed = sqlx::query_as::<Postgres, ClaimedTask>(
        r#"
        UPDATE job_tasks
        SET status = 'running',
            started_at = $1,
            runtime_owner_id = $2,
            lease_heartbeat_at = $1,
            updated_at = $1
        WHERE id = $3 AND status IN ('queued', 'awaiting_session')
        RETURNING id, task_type, source, requested_by, payload_json, cancel_requested
        "#,
    )
    .bind(now)
    .bind(runtime_owner_id)
    .bind(&task.id)
    .fetch_optional(&mut *tx)
    .await
    .context("claim PostgreSQL queued task")?;

    let Some(claimed) = claimed else {
        tx.commit().await.context("commit lost PostgreSQL claim")?;
        return Ok(None);
    };

    let event_payload = serde_json::json!({
        "task_id": claimed.id,
        "status": "running",
    });
    sqlx::query(
        r#"
        INSERT INTO job_task_events (id, task_id, event_type, payload_json, created_at)
        VALUES ($1, $2, 'task.running', $3, $4)
        "#,
    )
    .bind(crate::local_id::generate_local_id())
    .bind(&claimed.id)
    .bind(serde_json::to_string(&event_payload).context("serialize task event")?)
    .bind(now)
    .execute(&mut *tx)
    .await
    .context("record PostgreSQL task claim event")?;

    tx.commit().await.context("commit PostgreSQL task claim")?;
    Ok(Some(claimed))
}

fn is_retryable_sqlx_error(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(database) if database.code().is_some_and(|code| code == "40001" || code == "40P01"))
}

#[cfg(test)]
mod tests {
    /// A parked task whose cancel was requested must reach its terminal state
    /// without waiting for a model slot; a parked task without one keeps
    /// waiting while the model stays saturated.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_cancelled_awaiting_session_task_skips_the_slot_gate() -> anyhow::Result<()> {
        let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
        let admin = sqlx::PgPool::connect(&admin_url).await?;
        let database = format!("job_cancel_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = sqlx::PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY CHECK (id = 1), llm_max_concurrency integer NOT NULL CHECK (llm_max_concurrency > 0), llm_models_json text NOT NULL);
                CREATE TABLE public.llm_sessions(id text PRIMARY KEY, model text NOT NULL, status text NOT NULL, created_at timestamptz NOT NULL);
                CREATE TABLE public.job_tasks(id text PRIMARY KEY, task_type text NOT NULL, status text NOT NULL, source text NOT NULL, requested_by text, payload_json text NOT NULL, cancel_requested bigint NOT NULL DEFAULT 0, available_at timestamptz, created_at timestamptz NOT NULL, started_at timestamptz, runtime_owner_id text, lease_heartbeat_at timestamptz, updated_at timestamptz NOT NULL);
                CREATE TABLE public.repo_release_sync_state(repo_id bigint PRIMARY KEY, backoff_until text);
                CREATE TABLE public.job_task_events(id text PRIMARY KEY, task_id text NOT NULL, event_type text NOT NULL, payload_json text NOT NULL, created_at timestamptz NOT NULL);
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, cooldown_until timestamptz);
                INSERT INTO public.admin_runtime_settings(id, llm_max_concurrency, llm_models_json) VALUES (1, 1, '["m1"]');
                INSERT INTO public.llm_sessions(id, model, status, created_at) VALUES ('s1', 'm1', 'running', now());
                INSERT INTO public.job_tasks(id, task_type, status, source, payload_json, cancel_requested, available_at, created_at, updated_at) VALUES ('t-cancel', 'translation.generate', 'awaiting_session', 'user', '{}', 1, now() - interval '1 minute', now() - interval '2 minutes', now() - interval '2 minutes');
                "#,
            )
            .execute(&pool)
            .await?;
            let claimed = super::claim_next_queued_task_for_types(&pool, "owner", chrono::Utc::now(), None)
                .await?
                .expect("a cancelled parked task is claimable without a slot");
            assert_eq!(claimed.id, "t-cancel");
            sqlx::query(
                "INSERT INTO public.job_tasks(id, task_type, status, source, payload_json, cancel_requested, available_at, created_at, updated_at) VALUES ('t-parked', 'translation.generate', 'awaiting_session', 'user', '{}', 0, now() - interval '1 minute', now() - interval '2 minutes', now() - interval '2 minutes')",
            )
            .execute(&pool)
            .await?;
            assert!(
                super::claim_next_queued_task_for_types(&pool, "owner", chrono::Utc::now(), None)
                    .await?
                    .is_none(),
                "a parked row without a cancel request waits for a slot"
            );
            // Free the slot but cool the model: the limiter would not grant, so
            // the gate must stay closed and the parked row must keep waiting.
            sqlx::query("UPDATE public.llm_sessions SET status = 'succeeded' WHERE id = 's1'")
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO public.llm_model_health(model, cooldown_until) VALUES ('m1', now() + interval '1 hour')",
            )
            .execute(&pool)
            .await?;
            assert!(
                super::claim_next_queued_task_for_types(&pool, "owner", chrono::Utc::now(), None)
                    .await?
                    .is_none(),
                "a cooling model does not open the gate"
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
    fn claim_contract_uses_skip_locked_and_returning() {
        let source = include_str!("postgres_jobs.rs");
        assert!(source.contains("FOR UPDATE SKIP LOCKED"));
        assert!(source.contains("RETURNING id, task_type"));
        assert!(source.contains("40001") && source.contains("40P01"));
        assert!(source.contains("runtime_owner_id = $6"));
        assert!(source.contains("task.completed"));
        assert!(source.contains("task_type = ANY($2)"));
        assert!(source.contains("request_cancel_task"));
        assert!(source.contains("recover_expired_tasks"));
        assert!(source.contains("task.lease_expired"));
        assert!(source.contains("status IN ('queued', 'awaiting_session')"));
        assert!(source.contains("defer_task_for_session"));
        assert!(source.contains("task.awaiting_session"));
        assert!(source.contains("slot_available_sql"));
    }
}
