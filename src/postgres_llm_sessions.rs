//! PostgreSQL model sessions.
//!
//! A session is one continuous model interaction: it is opened when a slot is
//! granted, it fixes the model for every call made inside it, and it closes when
//! the attempt finishes. The count of `running` rows per model is the only
//! concurrency source of truth, so the limit stays the same no matter how many
//! runtime instances are up.
//!
//! Sessions are never waiting: work that cannot get a slot stays on its own row
//! (`job_tasks` or `content_work_items`) in `awaiting_session` until both its
//! backoff has elapsed and a slot is free again.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::local_id;

/// A session left `running` for longer than this is treated as abandoned by
/// [`recover_stale`]. The bound sits far above the longest single model call so
/// a slow attempt is never mistaken for a leaked slot.
pub(crate) const SESSION_STALE_AFTER_SECONDS: i64 = 1800;

/// How long work waits before it may ask for a slot again. The backoff keeps a
/// saturated model from being polled by every waiting row on every tick; the
/// claim gate still requires a free slot on top of it.
pub(crate) const SESSION_WAIT_BACKOFF_SECONDS: i64 = 30;

/// A granted session. The model is fixed for the whole interaction.
#[derive(Debug, Clone)]
pub(crate) struct SessionGrant {
    pub id: String,
    pub model: String,
}

/// Who a session belongs to. Both owners are optional: the runtime attributes a
/// session to the task row it came from and to the content work item it is
/// polishing, and a caller with neither still gets a countable session.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SessionOwner<'a> {
    pub task_id: Option<&'a str>,
    pub work_item_id: Option<&'a str>,
    pub attempt_no: Option<i64>,
}

impl<'a> SessionOwner<'a> {
    /// A session opened for one attempt of a content work item.
    pub(crate) fn work_item(work_item_id: &'a str, attempt_no: i64) -> Self {
        Self {
            task_id: None,
            work_item_id: Some(work_item_id),
            attempt_no: Some(attempt_no),
        }
    }

    /// A session opened by the task that dispatched the work item. The attempt
    /// number is not known when it is granted, so it stays unset.
    pub(crate) fn task(task_id: &'a str, work_item_id: &'a str) -> Self {
        Self {
            task_id: Some(task_id),
            work_item_id: Some(work_item_id),
            attempt_no: None,
        }
    }
}

/// The claim gate's "some model still has a free slot" predicate.
///
/// Both claim queries splice this fragment in for their `awaiting_session`
/// branch, so the two tracks cannot drift apart: waiting work is only picked up
/// again while the limiter would actually grant a session.
pub(crate) fn slot_available_sql() -> &'static str {
    SLOT_AVAILABLE_SQL
}

// Every configured model is evaluated, and a model with no running session
// counts zero: grouping only running rows would report "no free slot" on an
// idle system and strand every parked row. An empty configured list falls back
// to the env model, which SQL cannot count here, so the gate stays open and
// `acquire` decides.
const SLOT_AVAILABLE_SQL: &str = r#"(EXISTS (
                SELECT 1
                FROM public.admin_runtime_settings AS settings
                CROSS JOIN LATERAL jsonb_array_elements_text(
                  CASE
                    WHEN pg_input_is_valid(settings.llm_models_json, 'jsonb')
                    THEN settings.llm_models_json::jsonb
                    ELSE '[]'::jsonb
                  END
                ) AS configured(model)
                WHERE settings.id = 1
                  -- A cooling model is not a candidate: the limiter drops it
                  -- before granting, so its headroom must not open the gate.
                  AND NOT EXISTS (
                    SELECT 1
                    FROM public.llm_model_health AS health
                    WHERE lower(health.model) = lower(configured.model)
                      AND health.cooldown_until IS NOT NULL
                      AND health.cooldown_until > now()
                  )
                  AND (
                    SELECT COUNT(*)
                    FROM public.llm_sessions AS live
                    WHERE live.status = 'running' AND live.model = configured.model
                  ) < settings.llm_max_concurrency
              )
              OR EXISTS (
                SELECT 1
                FROM public.admin_runtime_settings AS settings
                WHERE settings.id = 1
                  AND jsonb_array_length(
                    CASE
                      WHEN pg_input_is_valid(settings.llm_models_json, 'jsonb')
                      THEN settings.llm_models_json::jsonb
                      ELSE '[]'::jsonb
                    END
                  ) = 0
              ))"#;

/// Parallel sessions allowed per model.
///
/// The value is the administrator's existing `llm_max_concurrency` knob applied
/// to each model on its own; a missing settings row falls back to one session,
/// which is the value the legacy runtime defaulted to.
pub(crate) async fn concurrency_limit(pool: &PgPool) -> Result<i64> {
    let limit = sqlx::query_scalar::<_, i64>(
        "SELECT llm_max_concurrency::bigint FROM public.admin_runtime_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .context("read the model concurrency limit")?;
    Ok(limit.unwrap_or(1).max(1))
}

/// Grant a session on the first candidate model that still has a free slot.
///
/// Candidates keep the administrator's order, so a session only falls through to
/// a later model when every earlier one is saturated. Counting and inserting
/// share one transaction and take the model's advisory lock, so two instances
/// cannot both take the last slot.
pub(crate) async fn acquire(
    pool: &PgPool,
    candidates: &[String],
    owner: SessionOwner<'_>,
    now: DateTime<Utc>,
) -> Result<Option<SessionGrant>> {
    let limit = concurrency_limit(pool).await?;
    for model in candidates {
        let mut tx = pool.begin().await.context("begin session grant")?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(model)
            .execute(&mut *tx)
            .await
            .context("lock the model slot counter")?;
        let running = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*)::bigint FROM public.llm_sessions WHERE model = $1 AND status = 'running'",
        )
        .bind(model)
        .fetch_one(&mut *tx)
        .await
        .context("count running sessions")?;
        if running >= limit {
            tx.rollback()
                .await
                .context("rollback the saturated model slot check")?;
            continue;
        }
        let id = local_id::generate_local_id();
        sqlx::query(
            "INSERT INTO public.llm_sessions (id, model, status, task_id, work_item_id, attempt_no, created_at, started_at, updated_at) VALUES ($1, $2, 'running', $3, $4, $5, $6, $6, $6)",
        )
        .bind(&id)
        .bind(model)
        .bind(owner.task_id)
        .bind(owner.work_item_id)
        .bind(owner.attempt_no)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("insert session")?;
        tx.commit().await.context("commit session grant")?;
        return Ok(Some(SessionGrant {
            id,
            model: model.clone(),
        }));
    }
    Ok(None)
}

/// Close a session. Only a `running` session is closed, so an owner that
/// finishes twice (a retry loop that already released the slot) cannot rewrite
/// the terminal state of the first finish.
pub(crate) async fn finish(
    pool: &PgPool,
    session_id: &str,
    status: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "UPDATE public.llm_sessions SET status = $1, finished_at = $2, updated_at = $2 WHERE id = $3 AND status = 'running'",
    )
    .bind(status)
    .bind(now)
    .bind(session_id)
    .execute(pool)
    .await
    .context("close session")?;
    Ok(())
}

/// Running sessions per model, for the scheduler status surface.
pub(crate) async fn running_counts(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT model, COUNT(*)::bigint FROM public.llm_sessions WHERE status = 'running' GROUP BY model",
    )
    .fetch_all(pool)
    .await
}

/// Work waiting for a session slot across both tracks.
pub(crate) async fn awaiting_total(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "SELECT (SELECT COUNT(*) FROM public.job_tasks WHERE status = 'awaiting_session') + (SELECT COUNT(*) FROM public.content_work_items WHERE status = 'awaiting_session')",
    )
    .fetch_one(pool)
    .await
}

/// Release slots whose owner disappeared before it could close its session.
///
/// Without this a killed process would hold its model's slot forever, because
/// nothing else ever rewrites a `running` row.
pub(crate) async fn recover_stale(pool: &PgPool, now: DateTime<Utc>) -> Result<u64> {
    let cutoff = now - chrono::Duration::seconds(SESSION_STALE_AFTER_SECONDS);
    let recovered = sqlx::query(
        "UPDATE public.llm_sessions SET status = 'failed', finished_at = $1, updated_at = $1 WHERE status = 'running' AND created_at < $2",
    )
    .bind(now)
    .bind(cutoff)
    .execute(pool)
    .await
    .context("release abandoned sessions")?;
    Ok(recovered.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use chrono::Timelike;

    /// The claim gate and the grant must agree on what "a free slot" means; the
    /// fragment is the only place that decides it.
    #[test]
    fn slot_gate_reads_the_configured_limit() {
        let fragment = slot_available_sql();
        assert!(fragment.contains("public.llm_sessions"));
        assert!(fragment.contains("live.status = 'running'"));
        assert!(fragment.contains("llm_max_concurrency"));
        assert!(fragment.contains("public.admin_runtime_settings"));
    }

    #[test]
    fn session_owners_attribute_both_tracks() {
        let work_item = SessionOwner::work_item("work-1", 3);
        assert_eq!(work_item.work_item_id, Some("work-1"));
        assert_eq!(work_item.attempt_no, Some(3));
        assert_eq!(work_item.task_id, None);
        let from_task = SessionOwner::task("task-1", "work-1");
        assert_eq!(from_task.task_id, Some("task-1"));
        assert_eq!(from_task.work_item_id, Some("work-1"));
        assert_eq!(from_task.attempt_no, None);
    }

    type SessionOwnerRow = (Option<String>, Option<String>, Option<i64>);
    type SessionStateRow = (
        String,
        Option<chrono::DateTime<chrono::Utc>>,
        chrono::DateTime<chrono::Utc>,
    );

    /// Whole-second clock so every timestamp survives the round trip through
    /// `timestamptz`.
    fn whole_second_now() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
            .with_nanosecond(0)
            .expect("zero is an in-range subsecond")
    }

    /// An isolated cluster database carrying only what the session module reads:
    /// the settings row that holds the limit, the session table itself, and the
    /// two owner tables `awaiting_total` counts.
    struct SessionTestDb {
        admin: sqlx::PgPool,
        pool: sqlx::PgPool,
        database: String,
        url: url::Url,
    }

    impl SessionTestDb {
        async fn create(prefix: &str, llm_max_concurrency: i64) -> anyhow::Result<Self> {
            let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
            let admin = sqlx::PgPool::connect(&admin_url).await?;
            let database = format!("{prefix}_{}", crate::local_id::generate_local_id());
            sqlx::query(&format!("CREATE DATABASE {database}"))
                .execute(&admin)
                .await?;
            let mut url = url::Url::parse(&admin_url)?;
            url.set_path(&database);
            let pool = sqlx::PgPool::connect(url.as_str()).await?;
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY CHECK (id = 1), llm_max_concurrency integer NOT NULL CHECK (llm_max_concurrency > 0));
                CREATE TABLE public.llm_sessions(id text PRIMARY KEY, model text NOT NULL, status text NOT NULL CHECK (status IN ('running','succeeded','failed','cancelled')), task_id text, work_item_id text, attempt_no bigint, created_at timestamptz NOT NULL, started_at timestamptz, finished_at timestamptz, updated_at timestamptz NOT NULL);
                CREATE TABLE public.job_tasks(id text PRIMARY KEY, status text NOT NULL);
                CREATE TABLE public.content_work_items(id text PRIMARY KEY, status text NOT NULL);
                "#,
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.admin_runtime_settings(id, llm_max_concurrency) VALUES (1, $1)",
            )
            .bind(llm_max_concurrency)
            .execute(&pool)
            .await?;
            Ok(Self {
                admin,
                pool,
                database,
                url,
            })
        }

        /// A brand-new connection for state the pooled connections must not
        /// have cached. `SELECT ... FROM public.llm_model_health` is prepared
        /// per connection, and PostgreSQL refuses to reuse a plan whose result
        /// type changed, so a test that flips a column type has to read the
        /// restored table through a connection that never saw the old type.
        async fn fresh_pool(&self) -> anyhow::Result<sqlx::PgPool> {
            Ok(sqlx::PgPool::connect(self.url.as_str()).await?)
        }

        async fn cleanup(self) -> anyhow::Result<()> {
            self.pool.close().await;
            sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.database))
                .execute(&self.admin)
                .await?;
            self.admin.close().await;
            Ok(())
        }
    }

    async fn session_state(pool: &sqlx::PgPool, id: &str) -> anyhow::Result<SessionStateRow> {
        Ok(sqlx::query_as(
            "SELECT status, finished_at, updated_at FROM public.llm_sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await?)
    }

    /// A grant past `llm_max_concurrency` is refused for that model only, a
    /// released slot becomes grantable again, and a second finish cannot rewrite
    /// the terminal state of the first.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_session_grants_honour_the_per_model_limit_and_release() -> anyhow::Result<()>
    {
        let db = SessionTestDb::create("llm_sessions_limit", 2).await?;
        let result = async {
            let now = whole_second_now();
            let m1 = ["m1".to_owned()];
            let first = acquire(&db.pool, &m1, SessionOwner::default(), now)
                .await?
                .expect("the first grant on an idle model takes a slot");
            assert_eq!(first.model, "m1");
            assert!(
                acquire(&db.pool, &m1, SessionOwner::default(), now)
                    .await?
                    .is_some(),
                "the model still has its second slot"
            );
            assert!(
                acquire(&db.pool, &m1, SessionOwner::default(), now)
                    .await?
                    .is_none(),
                "a third grant must not open a session past llm_max_concurrency"
            );

            // Counting is per model, so saturating m1 leaves m2 alone.
            let m2 = ["m2".to_owned()];
            let on_m2 = acquire(&db.pool, &m2, SessionOwner::default(), now)
                .await?
                .expect("m2 has its own slots while m1 is saturated");
            assert_eq!(on_m2.model, "m2");

            // A multi-model route falls through to the first candidate with a slot.
            let route = ["m1".to_owned(), "m2".to_owned()];
            let fallback = acquire(&db.pool, &route, SessionOwner::default(), now)
                .await?
                .expect("the fallthrough model still has a slot");
            assert_eq!(
                fallback.model, "m2",
                "a saturated first candidate must not be granted"
            );

            finish(&db.pool, &first.id, "succeeded", now).await?;
            let reopened = acquire(&db.pool, &m1, SessionOwner::default(), now)
                .await?
                .expect("a finished session frees its slot immediately");
            assert_eq!(reopened.model, "m1");

            let after_finish = session_state(&db.pool, &first.id).await?;
            assert_eq!(after_finish.0, "succeeded");
            assert!(
                after_finish.1.is_some(),
                "closing a session must stamp finished_at"
            );
            finish(
                &db.pool,
                &first.id,
                "failed",
                now + chrono::Duration::seconds(5),
            )
            .await?;
            assert_eq!(
                session_state(&db.pool, &first.id).await?,
                after_finish,
                "finishing an already closed session must not rewrite its terminal state"
            );

            let running: Vec<(String, i64)> = sqlx::query_as(
                "SELECT model, COUNT(*)::bigint FROM public.llm_sessions WHERE status = 'running' GROUP BY model ORDER BY model",
            )
            .fetch_all(&db.pool)
            .await?;
            assert_eq!(
                running,
                vec![("m1".to_owned(), 2), ("m2".to_owned(), 2)],
                "two models keep two independent slots each"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        db.cleanup().await?;
        result
    }

    /// A granted row carries the caller's owner identity, and `awaiting_total`
    /// sums the `awaiting_session` rows of both tracks.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_session_grants_record_their_owner_and_count_waiting_work()
    -> anyhow::Result<()> {
        let db = SessionTestDb::create("llm_sessions_owner", 4).await?;
        let result = async {
            let now = whole_second_now();
            let model = ["m1".to_owned()];
            let from_work_item =
                acquire(&db.pool, &model, SessionOwner::work_item("work-9", 3), now)
                    .await?
                    .expect("an idle model grants the first slot");
            let from_task = acquire(
                &db.pool,
                &model,
                SessionOwner::task("task-7", "work-9"),
                now,
            )
            .await?
            .expect("the model still has a slot for a second owner");

            let work_item_row: SessionOwnerRow = sqlx::query_as(
                "SELECT task_id, work_item_id, attempt_no FROM public.llm_sessions WHERE id = $1",
            )
            .bind(&from_work_item.id)
            .fetch_one(&db.pool)
            .await?;
            assert_eq!(work_item_row, (None, Some("work-9".to_owned()), Some(3)));
            let task_row: SessionOwnerRow = sqlx::query_as(
                "SELECT task_id, work_item_id, attempt_no FROM public.llm_sessions WHERE id = $1",
            )
            .bind(&from_task.id)
            .fetch_one(&db.pool)
            .await?;
            assert_eq!(
                task_row,
                (Some("task-7".to_owned()), Some("work-9".to_owned()), None)
            );

            sqlx::query(
                "INSERT INTO public.job_tasks(id, status) VALUES ('task-1', 'awaiting_session'), ('task-2', 'awaiting_session'), ('task-3', 'running')",
            )
            .execute(&db.pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_work_items(id, status) VALUES ('work-1', 'awaiting_session'), ('work-2', 'awaiting_session'), ('work-3', 'awaiting_session'), ('work-4', 'succeeded')",
            )
            .execute(&db.pool)
            .await?;
            assert_eq!(
                awaiting_total(&db.pool).await?,
                5,
                "both tracks contribute their awaiting_session rows"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        db.cleanup().await?;
        result
    }

    /// Only a session past the stale bound is closed, and closing it gives its
    /// model's slot back while the live sessions keep holding theirs.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_recover_stale_releases_only_abandoned_sessions() -> anyhow::Result<()> {
        let db = SessionTestDb::create("llm_sessions_stale", 1).await?;
        let result = async {
            let now = whole_second_now();
            let abandoned_at = now - chrono::Duration::seconds(SESSION_STALE_AFTER_SECONDS + 60);
            let boundary_at = now - chrono::Duration::seconds(SESSION_STALE_AFTER_SECONDS);
            sqlx::query(
                "INSERT INTO public.llm_sessions(id, model, status, created_at, started_at, updated_at) VALUES ('abandoned', 'm1', 'running', $1, $1, $1), ('fresh', 'm2', 'running', $2, $2, $2), ('boundary', 'm3', 'running', $3, $3, $3)",
            )
            .bind(abandoned_at)
            .bind(now)
            .bind(boundary_at)
            .execute(&db.pool)
            .await?;

            assert_eq!(
                recover_stale(&db.pool, now).await?,
                1,
                "only the session past the stale bound is released"
            );

            let abandoned = session_state(&db.pool, "abandoned").await?;
            assert_eq!(abandoned.0, "failed");
            assert_eq!(
                abandoned.1,
                Some(now),
                "the sweep stamps the time it released the slot"
            );
            let fresh = session_state(&db.pool, "fresh").await?;
            assert_eq!(fresh.0, "running");
            assert_eq!(fresh.1, None);
            assert_eq!(
                session_state(&db.pool, "boundary").await?.0,
                "running",
                "a session created exactly at the stale bound is not released"
            );

            assert!(
                acquire(&db.pool, &["m1".to_owned()], SessionOwner::default(), now)
                    .await?
                    .is_some(),
                "a released model is grantable again"
            );
            assert!(
                acquire(&db.pool, &["m2".to_owned()], SessionOwner::default(), now)
                    .await?
                    .is_none(),
                "a live session keeps m2 saturated"
            );
            assert!(
                acquire(&db.pool, &["m3".to_owned()], SessionOwner::default(), now)
                    .await?
                    .is_none(),
                "the session at the stale bound still holds m3's slot"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        db.cleanup().await?;
        result
    }

    /// A race between instances cannot hand out more sessions than the limit,
    /// because counting and inserting share the model's advisory lock.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_concurrent_session_grants_never_exceed_the_model_limit() -> anyhow::Result<()>
    {
        let limit: i64 = 3;
        let db = SessionTestDb::create("llm_sessions_race", limit).await?;
        let result = async {
            let now = whole_second_now();
            let mut contenders = tokio::task::JoinSet::new();
            for _ in 0..12 {
                let pool = db.pool.clone();
                contenders.spawn(async move {
                    acquire(&pool, &["m1".to_owned()], SessionOwner::default(), now).await
                });
            }
            let mut granted: i64 = 0;
            while let Some(joined) = contenders.join_next().await {
                if joined??.is_some() {
                    granted += 1;
                }
            }
            assert_eq!(
                granted, limit,
                "twelve racing grants hand out exactly the model's slots"
            );
            let running: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)::bigint FROM public.llm_sessions WHERE model = 'm1' AND status = 'running'",
            )
            .fetch_one(&db.pool)
            .await?;
            assert_eq!(
                running, limit,
                "concurrent grants must not exceed llm_max_concurrency"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        db.cleanup().await?;
        result
    }

    /// The health gate fails closed at model selection: when
    /// `public.llm_model_health` cannot be read, the candidates are an error
    /// instead of an empty list, so no session is granted — and no provider
    /// request issued — from a health state the runtime could not read.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_unreadable_model_health_fails_closed() -> anyhow::Result<()> {
        use crate::postgres_translate::session_candidates_from;

        let db = SessionTestDb::create("llm_sessions_health", 2).await?;
        let result = async {
            let now = whole_second_now();
            let models = ["m1".to_owned(), "m2".to_owned()];
            let transient = crate::llm_contract::LlmFailureClass::Transient.safe_message();
            model_health_table(&db.pool, true).await?;
            assert_eq!(
                session_candidates_from(&db.pool, &models, now)
                    .await
                    .map_err(|error| anyhow!("readable health must resolve candidates: {error}"))?,
                models.to_vec(),
                "an empty health table leaves the administrator's route intact"
            );

            // A cooled-down model leaves the route without failing the read.
            sqlx::query(
                "INSERT INTO public.llm_model_health(model, cooldown_until) VALUES ('m1', $1)",
            )
            .bind(now + chrono::Duration::seconds(60))
            .execute(&db.pool)
            .await?;
            assert_eq!(
                session_candidates_from(&db.pool, &models, now)
                    .await
                    .map_err(|error| anyhow!("a cooled model must not fail the read: {error}"))?,
                vec!["m2".to_owned()],
                "a model the health gate holds back must not be a candidate"
            );

            // Unreadable case one: the table is gone entirely.
            sqlx::query("DROP TABLE public.llm_model_health")
                .execute(&db.pool)
                .await?;
            let missing = session_candidates_from(&db.pool, &models, now)
                .await
                .expect_err("a missing health table must not degrade to an empty candidate list");
            assert_eq!(
                missing.to_string(),
                transient,
                "an unreadable health state must surface as the transient class the retry path understands"
            );

            // Unreadable case two: the table exists but a column cannot be
            // decoded. The row matters, because only rows are decoded: an empty
            // table would still read as healthy.
            model_health_table(&db.pool, false).await?;
            sqlx::query(
                "INSERT INTO public.llm_model_health(model, cooldown_until) VALUES ('m1', 1)",
            )
            .execute(&db.pool)
            .await?;
            let undecodable = session_candidates_from(&db.pool, &models, now)
                .await
                .expect_err(
                    "an undecodable health column must not degrade to an empty candidate list",
                );
            assert_eq!(undecodable.to_string(), transient);

            // Put a readable table back so the database stays self-consistent.
            model_health_table(&db.pool, true).await?;
            assert_eq!(
                session_candidates_from(&db.fresh_pool().await?, &models, now)
                    .await
                    .map_err(|error| anyhow!("a restored health table must resolve again: {error}"))?,
                models.to_vec(),
                "the restored health table routes every model again"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        db.cleanup().await?;
        result
    }

    /// Recreate `public.llm_model_health` in the shape the runtime can read, or
    /// with a `cooldown_until` column it cannot decode.
    async fn model_health_table(pool: &sqlx::PgPool, readable: bool) -> anyhow::Result<()> {
        let cooldown_until = if readable { "timestamptz" } else { "integer" };
        sqlx::raw_sql(&format!(
            "DROP TABLE IF EXISTS public.llm_model_health; CREATE TABLE public.llm_model_health(model text PRIMARY KEY, cooldown_until {cooldown_until})"
        ))
        .execute(pool)
        .await?;
        Ok(())
    }
}
