use anyhow::{Context, Result, bail};
use sqlx::{PgPool, migrate::Migrator};

/// PostgreSQL keeps an independent SQLx migration history. The SQLite
/// `_sqlx_migrations` table is deliberately never read or reused here.
static MIGRATOR: Migrator = sqlx::migrate!("./migrations_pg/");

pub async fn run(pool: &PgPool) -> Result<()> {
    // Baseline 0001 created the history table in `octo_rill` by setting
    // `search_path` at the top of its own script. Later sessions run with the
    // server default (`"$user", public`), where that table is invisible: SQLx
    // would conclude no migration was ever applied and replay the baseline,
    // colliding on the primary key. Name the legacy schema first so an existing
    // history is found and reused; migration 23 then moves it to `public`.
    let mut tx = crate::postgres_write::begin(pool)
        .await
        .context("begin PostgreSQL migrations")?;
    // `SET LOCAL` inside the transaction keeps the choice on the same
    // connection the migrator will use.
    sqlx::query(
        "DO $$ BEGIN
           IF to_regclass('public._sqlx_migrations') IS NULL
              AND to_regclass('octo_rill._sqlx_migrations') IS NOT NULL THEN
             EXECUTE 'SET LOCAL search_path TO octo_rill, public';
           ELSE
             EXECUTE 'SET LOCAL search_path TO public';
           END IF;
         END $$",
    )
    .execute(&mut *tx)
    .await
    .context("point the migration session at the runtime history")?;
    guard_translation_retirement_data(&mut tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('octo-rill:runtime-baseline', 0))")
        .execute(&mut *tx)
        .await
        .context("lock PostgreSQL migration history")?;
    MIGRATOR
        .run(&mut *tx)
        .await
        .context("failed to apply PostgreSQL migrations")?;
    tx.commit().await.context("commit PostgreSQL migrations")?;
    Ok(())
}

/// Refuse the destructive translation retirement migration until an operator
/// has completed the one-off export, access-log check, and owner authorization.
/// A genuinely empty database proceeds; imported databases without SQLx
/// history still fail closed when public translation rows exist.
async fn guard_translation_retirement_data(tx: &mut sqlx::PgConnection) -> Result<()> {
    let history_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await
            .context("check PostgreSQL migration history for the retirement gate")?;
    let applied = if history_exists {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 26 AND success)",
        )
        .fetch_one(&mut *tx)
        .await
        .context("check whether translation retirement already ran")?
    } else {
        false
    };
    if applied {
        return Ok(());
    }
    let authorized = std::env::var("OCTORILL_RETIRE_TRANSLATION_DATA")
        .map(|value| matches!(value.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    if authorized {
        return Ok(());
    }
    let mut rows = 0_i64;
    for (table, predicate) in [
        ("content_work_items", "pipeline = 'translation'"),
        ("content_work_identities", "pipeline = 'translation'"),
        ("content_work_identity_members", "pipeline = 'translation'"),
        ("content_legacy_observations", "pipeline = 'translation'"),
        ("content_result_projections", "pipeline = 'translation'"),
        (
            "translation_work_items",
            "kind IN ('release_summary','release_detail','announcement_summary','announcement_detail','notification')",
        ),
        (
            "translation_requests",
            "kind IN ('release_summary','release_detail','announcement_summary','announcement_detail','notification')",
        ),
        (
            "translation_batch_items",
            "kind IN ('release_summary','release_detail','announcement_summary','announcement_detail','notification')",
        ),
        (
            "ai_translations",
            "entity_type IN ('release','release_summary','release_detail','announcement','announcement_summary','announcement_detail','notification')",
        ),
        (
            "llm_calls",
            "source LIKE 'content_processing.global.translation.%'",
        ),
        ("search_documents", "translated_text IS NOT NULL"),
        ("search_document_user_lanes", "translated_text IS NOT NULL"),
    ] {
        let qualified = format!("public.{table}");
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&qualified)
            .fetch_one(&mut *tx)
            .await
            .with_context(|| format!("check retirement table {qualified}"))?;
        if exists {
            rows += sqlx::query_scalar::<_, i64>(&format!(
                "SELECT COUNT(*) FROM public.{table} WHERE {predicate}"
            ))
            .fetch_one(&mut *tx)
            .await
            .with_context(|| format!("count retirement rows in {qualified}"))?;
        }
    }
    if rows == 0 {
        return Ok(());
    }
    bail!(
        "translation retirement migration 0026 is pending and {rows} translation rows still exist; complete the access-log check and one-off export, obtain owner authorization, then set OCTORILL_RETIRE_TRANSLATION_DATA=1 and restart"
    )
}

#[cfg(test)]
mod tests {
    use super::MIGRATOR;

    type OptionalUtc = Option<chrono::DateTime<chrono::Utc>>;
    type TimestampTriple = (OptionalUtc, OptionalUtc, OptionalUtc);
    type TimestampRow = (
        OptionalUtc,
        OptionalUtc,
        OptionalUtc,
        chrono::DateTime<chrono::Utc>,
    );

    #[test]
    fn postgres_migrator_has_an_independent_baseline() {
        assert_eq!(MIGRATOR.iter().count(), 35);
        assert_eq!(MIGRATOR.iter().next().expect("baseline").version, 1);
        let content_claim = MIGRATOR
            .iter()
            .find(|migration| migration.version == 32)
            .expect("content work claim migration");
        assert!(content_claim.sql.contains("idx_content_work_items_claim"));
        assert!(
            content_claim
                .sql
                .contains("idx_content_work_items_blocked_updated")
        );
        assert!(
            content_claim
                .sql
                .contains("idx_content_attempt_provider_admissions_work_attempt")
        );
        let release_sort = MIGRATOR
            .iter()
            .find(|migration| migration.version == 33)
            .expect("repo release sort migration");
        assert!(release_sort.sql.contains("idx_repo_releases_repo_sort_ts"));
        assert!(
            release_sort
                .sql
                .contains("COALESCE(published_at, created_at, updated_at)")
        );
        let queue_samples = MIGRATOR
            .iter()
            .find(|migration| migration.version == 34)
            .expect("queue depth samples migration");
        assert!(queue_samples.sql.contains("queue_depth_samples"));
        assert!(
            queue_samples
                .sql
                .contains("PRIMARY KEY (bucket_start, consumer_group)")
        );
        let connection_auth = MIGRATOR
            .iter()
            .find(|migration| migration.version == 35)
            .expect("github connection auth state migration");
        assert!(
            connection_auth
                .sql
                .contains("ADD COLUMN IF NOT EXISTS auth_invalid_at text")
        );
        assert!(
            connection_auth
                .sql
                .contains("ADD COLUMN IF NOT EXISTS auth_error text")
        );
        let admin_sort = MIGRATOR
            .iter()
            .find(|migration| migration.version == 31)
            .expect("llm_calls admin sort migration");
        assert!(admin_sort.sql.contains("idx_llm_calls_pg_admin_sort"));
        assert!(admin_sort.sql.contains("idx_llm_calls_pg_created_at_id"));
        let sessions = MIGRATOR
            .iter()
            .find(|migration| migration.version == 30)
            .expect("llm session migration");
        assert!(sessions.sql.contains("public.llm_sessions"));
        assert!(sessions.sql.contains("session_id"));
        assert!(sessions.sql.contains("'awaiting_session'"));
        assert!(sessions.sql.contains("content_work_items_status_check"));
        assert!(sessions.sql.contains("pg_get_constraintdef"));
        assert!(sessions.sql.contains("DROP CONSTRAINT %I"));
        assert!(
            sessions
                .sql
                .contains("VALIDATE CONSTRAINT content_work_items_status_check")
        );
        assert!(
            sessions
                .sql
                .contains("idx_llm_sessions_pg_running_created_at")
        );
        let content = MIGRATOR
            .iter()
            .find(|migration| migration.version == 6)
            .expect("content processing migration");
        assert!(content.sql.contains("content_work_items"));
        assert!(content.sql.contains("timestamptz"));
        assert!(content.sql.contains("content_result_projections"));
        let translation = MIGRATOR
            .iter()
            .find(|migration| migration.version == 7)
            .expect("translation migration");
        assert!(translation.sql.contains("translation_work_items"));
        assert!(translation.sql.contains("translation_batches"));
        let audit = MIGRATOR
            .iter()
            .find(|migration| migration.version == 8)
            .expect("translation audit migration");
        assert!(audit.sql.contains("translation_attempt_events"));
        assert!(audit.sql.contains("llm_recovery_flags"));
        let audit_ids = MIGRATOR
            .iter()
            .find(|migration| migration.version == 19)
            .expect("translation audit id compatibility migration");
        assert!(audit_ids.sql.contains("translation_attempt_events"));
        assert!(audit_ids.sql.contains("translation_attempt_llm_calls"));
        let attempt_unique = MIGRATOR
            .iter()
            .find(|migration| migration.version == 20)
            .expect("translation attempt unique migration");
        assert!(attempt_unique.sql.contains("translation_attempt_events"));
        assert!(
            attempt_unique
                .sql
                .contains("work_item_id, attempt_no, event_type")
        );
        assert!(
            attempt_unique
                .sql
                .contains("CREATE UNIQUE INDEX IF NOT EXISTS")
        );
        assert!(
            attempt_unique
                .sql
                .contains("translation_attempt_events_work_item_id_attempt_no_event_ty_key")
        );
        assert!(
            attempt_unique
                .sql
                .contains("DELETE FROM public.translation_attempt_events")
        );
        let health_timestamps = MIGRATOR
            .iter()
            .find(|migration| migration.version == 21)
            .expect("llm model health timestamp migration");
        assert!(health_timestamps.sql.contains("llm_model_health"));
        assert!(
            health_timestamps
                .sql
                .contains("ALTER TABLE public.llm_model_health")
        );
        assert!(health_timestamps.sql.contains("FOREACH target_column"));
        assert!(
            health_timestamps
                .sql
                .contains("ALTER COLUMN %I TYPE timestamptz")
        );
        assert!(health_timestamps.sql.contains("RAISE EXCEPTION"));
        let content_evidence = MIGRATOR
            .iter()
            .find(|migration| migration.version == 22)
            .expect("content evidence column migration");
        assert!(content_evidence.sql.contains("evidence_status"));
        assert!(
            content_evidence
                .sql
                .contains("ADD COLUMN IF NOT EXISTS evidence_status text")
        );
        assert!(content_evidence.sql.contains("SET DEFAULT 'not_required'"));
        assert!(content_evidence.sql.contains("SET NOT NULL"));
        let polish_cursor = MIGRATOR
            .iter()
            .find(|migration| migration.version == 24)
            .expect("polish backfill cursor migration");
        assert!(polish_cursor.sql.contains("polish_backfill_cursor"));
        assert!(
            polish_cursor
                .sql
                .contains("CREATE TABLE IF NOT EXISTS public.polish_backfill_cursor")
        );
        assert!(polish_cursor.sql.contains("last_release_id"));
        assert!(polish_cursor.sql.contains("last_run_at"));
        assert!(polish_cursor.sql.contains("ON CONFLICT (id) DO NOTHING"));
        let governance_retirement = MIGRATOR
            .iter()
            .find(|migration| migration.version == 25)
            .expect("repo refresh governance retirement migration");
        assert!(
            governance_retirement
                .sql
                .contains("DROP TABLE IF EXISTS public.repo_refresh_governance_snapshots")
        );
        assert!(
            governance_retirement
                .sql
                .contains("repo_refresh_system_budget_per_window")
        );
        for table in [
            "repo_refresh_governance_snapshots",
            "repo_refresh_governance_cycles",
            "repo_refresh_governance_cycle_members",
            "repo_refresh_governance_retention_state",
        ] {
            assert!(
                governance_retirement
                    .sql
                    .contains(&format!("DROP TABLE IF EXISTS public.{table}")),
                "missing drop for {table}"
            );
        }
        assert!(
            governance_retirement
                .sql
                .contains("ALTER TABLE public.admin_runtime_settings")
        );
        assert!(
            governance_retirement
                .sql
                .contains("DROP COLUMN IF EXISTS repo_refresh_system_budget_per_window")
        );
        let translation_retirement = MIGRATOR
            .iter()
            .find(|migration| migration.version == 26)
            .expect("translation retirement migration");
        for delete in [
            "DELETE FROM public.content_work_items",
            "DELETE FROM public.content_batches",
            "DELETE FROM public.content_result_projections",
            "DELETE FROM public.translation_work_items",
            "DELETE FROM public.translation_requests",
            "DELETE FROM public.translation_attempt_events",
            "DELETE FROM public.translation_attempt_llm_calls",
            "DELETE FROM public.translation_batches",
            "DELETE FROM public.ai_translations",
            "DELETE FROM public.llm_calls",
        ] {
            assert!(
                translation_retirement.sql.contains(delete),
                "missing {delete}"
            );
        }
        assert!(
            translation_retirement
                .sql
                .contains("WHERE pipeline = 'translation'")
        );
        assert!(!translation_retirement.sql.contains("'release_smart'"));
        assert!(
            translation_retirement
                .sql
                .contains("UPDATE public.search_documents")
        );
        assert!(
            translation_retirement
                .sql
                .contains("SET translated_text = NULL")
        );
        assert!(
            translation_retirement
                .sql
                .contains("ALTER TABLE public.search_documents DROP COLUMN search_vector")
        );
        assert!(
            translation_retirement.sql.contains(
                "ALTER TABLE public.search_document_user_lanes DROP COLUMN search_vector"
            )
        );
        assert!(
            translation_retirement
                .sql
                .contains("public.octo_rill_simple")
        );
        assert!(translation_retirement.sql.contains("attgenerated <> ''"));
        assert!(
            translation_retirement
                .sql
                .contains("CREATE INDEX IF NOT EXISTS idx_search_documents_pg_vector")
        );
        assert!(!translation_retirement.sql.contains("DROP TABLE"));
        let schema_convergence = MIGRATOR
            .iter()
            .find(|migration| migration.version == 23)
            .expect("public schema convergence migration");
        assert!(
            schema_convergence
                .sql
                .contains("octo_rill._sqlx_migrations")
        );
        assert!(schema_convergence.sql.contains("SET SCHEMA public"));
        assert!(schema_convergence.sql.contains("octo_rill.tower_sessions"));
        assert!(schema_convergence.sql.contains("public.octo_rill_simple"));
        assert!(
            schema_convergence
                .sql
                .contains("DROP SCHEMA IF EXISTS octo_rill")
        );
        assert!(
            content_evidence
                .sql
                .contains("WHERE evidence_status IS NULL")
        );
        assert!(audit_ids.sql.contains("ALTER COLUMN id TYPE text"));
        let brief = MIGRATOR
            .iter()
            .find(|migration| migration.version == 9)
            .expect("brief migration");
        assert!(brief.sql.contains("briefs"));
        let application = MIGRATOR
            .iter()
            .find(|migration| migration.version == 15)
            .expect("application schema migration");
        assert!(application.sql.contains("public.repo_releases"));
        assert!(application.sql.contains("public.user_repo_associations"));
        assert!(
            application
                .sql
                .contains("CREATE OR REPLACE VIEW public.user_release_visible_repos")
        );
        assert!(!application.sql.contains("OWNER TO"));
        let baseline = MIGRATOR.iter().next().expect("runtime baseline");
        for table in [
            "public.users",
            "public.github_connections",
            "public.linuxdo_connections",
            "public.user_passkeys",
            "public.user_api_keys",
        ] {
            assert!(baseline.sql.contains(table), "baseline missing {table}");
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn translation_audit_id_migration_normalizes_imported_bigint_ids() -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("migration_ids_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE translation_attempt_events(id bigint PRIMARY KEY,work_item_id text NOT NULL);
                CREATE TABLE translation_attempt_llm_calls(id bigint PRIMARY KEY,work_item_id text NOT NULL);
                INSERT INTO translation_attempt_events(id,work_item_id) VALUES(1,'work-a');
                INSERT INTO translation_attempt_llm_calls(id,work_item_id) VALUES(1,'work-a');
                "#,
            )
            .execute(&pool)
            .await?;
            sqlx::raw_sql(include_str!(
                "../migrations_pg/0019_translation_audit_id_compatibility.sql"
            ))
            .execute(&pool)
            .await?;
            for table in ["translation_attempt_events", "translation_attempt_llm_calls"] {
                let data_type: String = sqlx::query_scalar(
                    "SELECT data_type FROM information_schema.columns WHERE table_schema='public' AND table_name=$1 AND column_name='id'",
                )
                .bind(table)
                .fetch_one(&pool)
                .await?;
                assert_eq!(data_type, "text", "{table}.id must be text");
            }
            let event_id: String = sqlx::query_scalar(
                "SELECT id FROM translation_attempt_events WHERE work_item_id='work-a'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(event_id, "1");
            let call_id: String = sqlx::query_scalar(
                "SELECT id FROM translation_attempt_llm_calls WHERE work_item_id='work-a'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(call_id, "1");
            sqlx::query(
                "INSERT INTO translation_attempt_events(id,work_item_id) VALUES($1,'work-b')",
            )
            .bind(crate::local_id::generate_local_id())
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO translation_attempt_llm_calls(id,work_item_id) VALUES($1,'work-b')",
            )
            .bind(crate::local_id::generate_local_id())
            .execute(&pool)
            .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(&admin)
            .await?;
        admin.close().await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn llm_model_health_timestamp_migration_normalizes_imported_text_columns()
    -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("migration_health_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at text, cooldown_until text, last_failure_class text, last_failure_at text, created_at text NOT NULL, updated_at text NOT NULL);
                INSERT INTO public.llm_model_health(model, relevant_failure_count, window_started_at, cooldown_until, last_failure_class, last_failure_at, created_at, updated_at) VALUES ('m', 2, '2026-11-21T08:36:41.688Z', '2026-11-21T08:46:41.688Z', 'rate_limited', '2026-11-21T08:36:41.688Z', '2026-11-20T00:00:00Z', '2026-11-21T08:36:41.688Z');
                INSERT INTO public.llm_model_health(model, relevant_failure_count, window_started_at, cooldown_until, last_failure_class, last_failure_at, created_at, updated_at) VALUES ('m-empty', 0, '', '', NULL, '', '2026-11-20T00:00:00Z', '2026-11-20T00:00:00Z');
                "#,
            )
            .execute(&pool)
            .await?;
            let migration = include_str!("../migrations_pg/0021_llm_model_health_timestamps.sql");
            sqlx::raw_sql(migration).execute(&pool).await?;
            for column in [
                "window_started_at",
                "cooldown_until",
                "last_failure_at",
                "created_at",
                "updated_at",
            ] {
                let data_type: String = sqlx::query_scalar(
                    "SELECT data_type FROM information_schema.columns WHERE table_schema='public' AND table_name='llm_model_health' AND column_name=$1",
                )
                .bind(column)
                .fetch_one(&pool)
                .await?;
                assert_eq!(data_type, "timestamp with time zone", "{column}");
            }
            let (window, cooldown, last_failure, created): TimestampRow = sqlx::query_as(
                "SELECT window_started_at, cooldown_until, last_failure_at, created_at FROM public.llm_model_health WHERE model = 'm'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                window,
                Some("2026-11-21T08:36:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                cooldown,
                Some("2026-11-21T08:46:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                last_failure,
                Some("2026-11-21T08:36:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                created,
                "2026-11-20T00:00:00Z".parse::<chrono::DateTime<chrono::Utc>>()?
            );
            let empty: TimestampTriple = sqlx::query_as(
                "SELECT window_started_at, cooldown_until, last_failure_at FROM public.llm_model_health WHERE model = 'm-empty'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(empty, (None, None, None));
            sqlx::raw_sql(migration).execute(&pool).await?;
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_model_health")
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 2);
            sqlx::query("DROP TABLE public.llm_model_health")
                .execute(&pool)
                .await?;
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at text, cooldown_until timestamptz, last_failure_class text, last_failure_at text, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
                INSERT INTO public.llm_model_health(model, relevant_failure_count, window_started_at, cooldown_until, last_failure_class, last_failure_at, created_at, updated_at) VALUES ('mixed', 2, '2026-11-21T08:36:41.688Z', '2026-11-21T08:46:41.688Z', 'rate_limited', '2026-11-21T08:36:41.688Z', '2026-11-20T00:00:00Z', '2026-11-21T08:36:41.688Z');
                "#,
            )
            .execute(&pool)
            .await?;
            sqlx::raw_sql(migration).execute(&pool).await?;
            for column in [
                "window_started_at",
                "cooldown_until",
                "last_failure_at",
                "created_at",
                "updated_at",
            ] {
                let data_type: String = sqlx::query_scalar(
                    "SELECT data_type FROM information_schema.columns WHERE table_schema='public' AND table_name='llm_model_health' AND column_name=$1",
                )
                .bind(column)
                .fetch_one(&pool)
                .await?;
                assert_eq!(data_type, "timestamp with time zone", "{column}");
            }
            let (window, cooldown, last_failure, created): TimestampRow = sqlx::query_as(
                "SELECT window_started_at, cooldown_until, last_failure_at, created_at FROM public.llm_model_health WHERE model = 'mixed'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                window,
                Some("2026-11-21T08:36:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                cooldown,
                Some("2026-11-21T08:46:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                last_failure,
                Some("2026-11-21T08:36:41.688Z".parse::<chrono::DateTime<chrono::Utc>>()?)
            );
            assert_eq!(
                created,
                "2026-11-20T00:00:00Z".parse::<chrono::DateTime<chrono::Utc>>()?
            );
            sqlx::query("DROP TABLE public.llm_model_health")
                .execute(&pool)
                .await?;
            sqlx::raw_sql(migration).execute(&pool).await?;
            let absent: bool = sqlx::query_scalar(
                "SELECT to_regclass('public.llm_model_health') IS NULL",
            )
            .fetch_one(&pool)
            .await?;
            assert!(absent);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(&admin)
            .await?;
        admin.close().await;
        result
    }

    /// The constraint and the runtime vocabulary must never drift: a value the
    /// engine writes but the CHECK rejects makes every snapshot write fail, and
    /// a value the CHECK allows but no constant names is an orphan nobody can
    /// find. Adding a source is therefore one edit in `briefs.rs` plus this
    /// migration that widens the CHECK, so the comparison reads the newest
    /// definition rather than one migration's frozen text.
    #[test]
    fn brief_generation_source_migration_matches_the_runtime_vocabulary() {
        let migration = MIGRATOR
            .iter()
            .filter(|migration| {
                migration
                    .sql
                    .contains("ADD CONSTRAINT briefs_generation_source_check CHECK")
            })
            .next_back()
            .expect("brief generation source migration");
        for source in crate::briefs::generation_source::KNOWN {
            assert!(
                migration.sql.contains(&format!("'{source}'")),
                "migration 28 is missing the runtime generation source {source}"
            );
        }
        // The comparison has to hold in both directions: a value the CHECK
        // allows but no constant names is an orphan nobody can find.
        let check = migration
            .sql
            .split_once("generation_source IN (")
            .and_then(|(_, rest)| rest.split_once(')'))
            .expect("generation_source CHECK")
            .0;
        let allowed = check
            .split(',')
            .map(|value| value.trim().trim_matches('\''))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(
            allowed,
            crate::briefs::generation_source::KNOWN.to_vec(),
            "the CHECK and the runtime vocabulary must list the same values"
        );
        assert!(migration.sql.contains("NOT VALID"));
        assert!(
            migration
                .sql
                .contains("DROP INDEX IF EXISTS public.idx_briefs_user_window_unique")
        );
    }

    /// The `brief_polishing` pipeline is admitted only if migration 27 widened
    /// every content check it touches, and widened them without validating the
    /// rows already stored.
    #[test]
    fn brief_polish_pipeline_migration_widens_the_content_checks() {
        let migration = MIGRATOR
            .iter()
            .find(|migration| migration.version == 27)
            .expect("brief polish pipeline migration");
        for constraint in [
            "content_work_items_pipeline_check",
            "content_work_items_canonical_resource_type_check",
            "content_result_projections_pipeline_check",
            "content_result_projections_canonical_resource_type_check",
            "content_work_identities_pipeline_check",
            "content_work_identities_canonical_resource_type_check",
            "content_legacy_observations_pipeline_check",
        ] {
            assert!(
                migration
                    .sql
                    .contains(&format!("ADD CONSTRAINT {constraint}")),
                "migration 27 does not widen {constraint}"
            );
        }
        assert!(migration.sql.contains("'brief_polishing'"));
        assert!(migration.sql.contains("'brief'"));
        assert!(migration.sql.contains("NOT VALID"));
    }

    /// The refresh cursor is created forward-only with a seeded row, so applying
    /// it to a database that already has it changes nothing.
    #[test]
    fn brief_refresh_cursor_migration_is_forward_only() {
        let migration = MIGRATOR
            .iter()
            .find(|migration| migration.version == 29)
            .expect("brief refresh cursor migration");
        assert!(
            migration
                .sql
                .contains("CREATE TABLE IF NOT EXISTS public.brief_refresh_cursor")
        );
        assert!(migration.sql.contains("ON CONFLICT (id) DO NOTHING"));
        assert!(migration.sql.contains("last_created_at text"));
    }
}
