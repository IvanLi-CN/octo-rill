//! Repository governance read model.
//!
//! The governance page and the public metrics API both read one derived view of
//! the refresh pool: the repositories the account-level release sync actually
//! fetches, their aging from `repo_release_sync_state`, and the priority order
//! shared by the grid, the detail list and the public `freshness` array.
//!
//! Nothing here writes, calls GitHub, or touches the retired
//! `repo_refresh_governance_*` tables.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

/// Upper bound of the aging multiplier used by pressure and the public metrics.
pub(crate) const AGING_PRESSURE_CAP: f64 = 4.0;
/// Aging bucket edges in minutes.
pub(crate) const BUCKET_FRESH_MAX: i64 = 30;
pub(crate) const BUCKET_WARM_MAX: i64 = 6 * 60;
pub(crate) const BUCKET_AGING_MAX: i64 = 24 * 60;
/// Fallback target period when the settings row is missing or unreadable.
pub(crate) const DEFAULT_INTERVAL_MINUTES: i64 = 60;

/// One repository in the refresh pool, joined with its sync ledger row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct PoolRepo {
    pub(crate) repo_id: i64,
    pub(crate) repo_full_name: String,
    pub(crate) watcher_user_count: i64,
    pub(crate) watcher_repo_total_sum: i64,
    pub(crate) cached_stargazer_count: Option<i64>,
    pub(crate) priority_rank: i64,
    pub(crate) last_success_at: Option<String>,
    pub(crate) last_attempt_at: Option<String>,
    pub(crate) last_error_text: Option<String>,
}

/// A pool row with the derived aging facts the page renders.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct GovernedRepo {
    pub(crate) repo_id: i64,
    pub(crate) repo_full_name: String,
    pub(crate) watcher_user_count: i64,
    pub(crate) watcher_repo_total_sum: i64,
    pub(crate) cached_stargazer_count: Option<i64>,
    pub(crate) priority_rank: i64,
    pub(crate) age_minutes: Option<i64>,
    pub(crate) age_bucket: &'static str,
    pub(crate) last_success_at: Option<String>,
    pub(crate) last_attempt_at: Option<String>,
    pub(crate) last_attempt_status: Option<&'static str>,
    pub(crate) last_attempt_error: Option<String>,
}

/// The per-pool aggregates the overview and public metrics publish.
#[derive(Debug, Clone)]
pub(crate) struct PoolStats {
    pub(crate) repos: Vec<GovernedRepo>,
    pub(crate) interval_minutes: i64,
    pub(crate) pressure_windows: f64,
    pub(crate) coverage_ratio: f64,
}

/// Load the refresh pool with its ledger row, ordered by governance priority.
pub(crate) async fn load_pool(pool: &PgPool) -> sqlx::Result<Vec<PoolRepo>> {
    sqlx::query_as::<_, PoolRepo>(
        r#"
        WITH members AS (
          SELECT v.repo_id, v.full_name, v.user_id
          FROM public.user_release_visible_repos v
          JOIN public.users u ON u.id = v.user_id
          WHERE u.is_disabled = 0 AND u.paused_at IS NULL
        ),
        names AS (
          SELECT repo_id, MAX(full_name) AS repo_full_name FROM members GROUP BY repo_id
        ),
        watchers AS (
          SELECT repo_id, COUNT(DISTINCT user_id)::bigint AS watcher_user_count
          FROM members GROUP BY repo_id
        ),
        sources AS (
          SELECT sr.repo_id, sr.user_id FROM public.starred_repos sr
          UNION ALL
          SELECT ura.repo_id, ura.user_id
          FROM public.user_repo_associations ura
          WHERE ura.is_following <> 0 AND ura.repo_id IS NOT NULL
          UNION ALL
          SELECT ob.repo_id, ob.user_id
          FROM public.owned_repo_star_baselines ob
          JOIN public.users u ON u.id = ob.user_id
          WHERE u.include_own_releases <> 0
        ),
        pair_sources AS (
          SELECT m.repo_id, m.user_id, COUNT(*)::bigint AS source_count
          FROM members m
          JOIN sources s ON s.repo_id = m.repo_id AND s.user_id = m.user_id
          GROUP BY m.repo_id, m.user_id
        ),
        source_totals AS (
          SELECT repo_id, SUM(source_count)::bigint AS watcher_repo_total_sum
          FROM pair_sources GROUP BY repo_id
        ),
        stars AS (
          SELECT repo_id, MAX(repo_stargazer_count) AS cached_stargazer_count
          FROM (
            SELECT repo_id, repo_stargazer_count FROM public.starred_repos
            WHERE repo_stargazer_count IS NOT NULL
            UNION ALL
            SELECT repo_id, repo_stargazer_count FROM public.owned_repo_star_baselines
            WHERE repo_stargazer_count IS NOT NULL
          ) known_stars
          GROUP BY repo_id
        ),
        ranked AS (
          SELECT n.repo_id,
                 n.repo_full_name,
                 w.watcher_user_count,
                 COALESCE(st.watcher_repo_total_sum, w.watcher_user_count)::bigint AS watcher_repo_total_sum,
                 s.cached_stargazer_count,
                 ROW_NUMBER() OVER (
                   ORDER BY w.watcher_user_count DESC,
                            COALESCE(st.watcher_repo_total_sum, w.watcher_user_count) ASC,
                            s.cached_stargazer_count DESC NULLS LAST,
                            n.repo_full_name ASC,
                            n.repo_id ASC
                 )::bigint AS priority_rank
          FROM names n
          JOIN watchers w ON w.repo_id = n.repo_id
          LEFT JOIN source_totals st ON st.repo_id = n.repo_id
          LEFT JOIN stars s ON s.repo_id = n.repo_id
        )
        SELECT r.repo_id,
               r.repo_full_name,
               r.watcher_user_count,
               r.watcher_repo_total_sum,
               r.cached_stargazer_count,
               r.priority_rank,
               l.last_success_at,
               l.last_attempt_at,
               l.last_error_text
        FROM ranked r
        LEFT JOIN public.repo_release_sync_state l ON l.repo_id = r.repo_id
        ORDER BY r.priority_rank ASC, r.repo_id ASC
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Target period actually used by pressure, coverage and the page caption.
///
/// A missing or unreadable settings row must not fail the read, so the default
/// period applies instead.
pub(crate) async fn load_interval_minutes(pool: &PgPool) -> i64 {
    let loaded = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT sync_auto_fetch_interval_minutes FROM public.admin_runtime_settings LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten();
    loaded
        .map(normalize_interval_minutes)
        .unwrap_or(DEFAULT_INTERVAL_MINUTES)
}

/// Clamp the configured period into the contract range.
pub(crate) fn normalize_interval_minutes(value: i64) -> i64 {
    value.clamp(1, 120)
}

/// Age of a repository in minutes, or `None` when it has no success yet.
pub(crate) fn age_minutes(last_success_at: Option<&str>, now: DateTime<Utc>) -> Option<i64> {
    let raw = last_success_at?;
    let parsed = DateTime::parse_from_rfc3339(raw).ok()?;
    Some(
        now.signed_duration_since(parsed.with_timezone(&Utc))
            .num_minutes(),
    )
}

/// Five-way aging bucket, shared by the page, the API and the public metrics.
pub(crate) fn age_bucket(age: Option<i64>) -> &'static str {
    match age {
        None => "missing",
        Some(minutes) if minutes <= BUCKET_FRESH_MAX => "fresh",
        Some(minutes) if minutes <= BUCKET_WARM_MAX => "warm",
        Some(minutes) if minutes <= BUCKET_AGING_MAX => "aging",
        Some(_) => "stale",
    }
}

/// `succeeded` / `failed` derived from the ledger, or `None` without an attempt.
pub(crate) fn last_attempt_status(
    last_attempt_at: Option<&str>,
    last_error_text: Option<&str>,
) -> Option<&'static str> {
    last_attempt_at?;
    Some(if last_error_text.is_some() {
        "failed"
    } else {
        "succeeded"
    })
}

/// Average aging multiple over repositories that have a success.
pub(crate) fn pressure_windows(ages: &[Option<i64>], interval_minutes: i64) -> f64 {
    let interval = normalize_interval_minutes(interval_minutes) as f64;
    let mut total = 0.0_f64;
    let mut counted = 0usize;
    for age in ages.iter().flatten() {
        let ratio = (*age as f64 / interval).min(AGING_PRESSURE_CAP);
        total += ratio.max(0.0);
        counted += 1;
    }
    if counted == 0 {
        0.0
    } else {
        total / counted as f64
    }
}

/// Share of the pool refreshed within two target periods.
pub(crate) fn coverage_ratio(ages: &[Option<i64>], interval_minutes: i64) -> f64 {
    if ages.is_empty() {
        return 0.0;
    }
    let cutoff = normalize_interval_minutes(interval_minutes) * 2;
    let covered = ages.iter().flatten().filter(|age| **age <= cutoff).count();
    covered as f64 / ages.len() as f64
}

/// Turn pool rows into the page-facing view with derived aging facts.
pub(crate) fn govern(repos: Vec<PoolRepo>, now: DateTime<Utc>) -> Vec<GovernedRepo> {
    repos
        .into_iter()
        .map(|repo| {
            let age = age_minutes(repo.last_success_at.as_deref(), now);
            let status = last_attempt_status(
                repo.last_attempt_at.as_deref(),
                repo.last_error_text.as_deref(),
            );
            GovernedRepo {
                repo_id: repo.repo_id,
                repo_full_name: repo.repo_full_name,
                watcher_user_count: repo.watcher_user_count,
                watcher_repo_total_sum: repo.watcher_repo_total_sum,
                cached_stargazer_count: repo.cached_stargazer_count,
                priority_rank: repo.priority_rank,
                age_minutes: age,
                age_bucket: age_bucket(age),
                last_success_at: repo.last_success_at,
                last_attempt_at: repo.last_attempt_at,
                last_attempt_status: status,
                last_attempt_error: repo.last_error_text,
            }
        })
        .collect()
}

/// Build the pool statistics shared by the overview and the public metrics.
pub(crate) fn stats(repos: Vec<GovernedRepo>, interval_minutes: i64) -> PoolStats {
    let ages: Vec<Option<i64>> = repos.iter().map(|repo| repo.age_minutes).collect();
    PoolStats {
        pressure_windows: pressure_windows(&ages, interval_minutes),
        coverage_ratio: coverage_ratio(&ages, interval_minutes),
        interval_minutes,
        repos,
    }
}

/// Count distinct users that still contribute at least one pool repository.
pub(crate) async fn active_user_count(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(DISTINCT v.user_id)::bigint
        FROM public.user_release_visible_repos v
        JOIN public.users u ON u.id = v.user_id
        WHERE u.is_disabled = 0 AND u.paused_at IS NULL
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Completed time of the last successful scheduler-driven account sync.
pub(crate) async fn last_account_sync_at(pool: &PgPool) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT MAX(finished_at)::text
        FROM public.job_tasks
        WHERE task_type = 'sync.releases'
          AND status = 'succeeded'
          AND source = 'scheduler'
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Number of account-level sync tasks currently running.
pub(crate) async fn running_account_syncs(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*)::bigint
        FROM public.job_tasks
        WHERE task_type = 'sync.releases' AND status = 'running'
        "#,
    )
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(minutes_ago: i64) -> Option<String> {
        let base = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        Some((base - chrono::Duration::minutes(minutes_ago)).to_rfc3339())
    }

    #[test]
    fn bucket_edges_match_the_spec() {
        assert_eq!(age_bucket(None), "missing");
        assert_eq!(age_bucket(Some(0)), "fresh");
        assert_eq!(age_bucket(Some(30)), "fresh");
        assert_eq!(age_bucket(Some(31)), "warm");
        assert_eq!(age_bucket(Some(360)), "warm");
        assert_eq!(age_bucket(Some(361)), "aging");
        assert_eq!(age_bucket(Some(1440)), "aging");
        assert_eq!(age_bucket(Some(1441)), "stale");
    }

    #[test]
    fn age_is_absent_without_a_success_and_null_when_unparsable() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        assert_eq!(age_minutes(None, now), None);
        assert_eq!(age_minutes(Some("not-a-timestamp"), now), None);
        assert_eq!(age_minutes(at(90).as_deref(), now), Some(90));
    }

    #[test]
    fn pressure_ignores_missing_repos_and_caps_at_four() {
        let interval = 10;
        assert_eq!(pressure_windows(&[], interval), 0.0);
        assert_eq!(pressure_windows(&[None, None], interval), 0.0);
        assert!((pressure_windows(&[Some(10), Some(20)], interval) - 1.5).abs() < 1e-9);
        assert!((pressure_windows(&[Some(10_000)], interval) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn coverage_uses_two_target_periods_and_the_whole_pool() {
        let interval = 10;
        assert_eq!(coverage_ratio(&[], interval), 0.0);
        // 20 is inside 2x10, 30 is not, missing never counts.
        assert!(
            (coverage_ratio(&[Some(20), Some(30), None, Some(5)], interval) - 0.5).abs() < 1e-9
        );
    }

    #[test]
    fn attempt_status_needs_an_attempt_and_uses_the_error_text() {
        assert_eq!(last_attempt_status(None, None), None);
        assert_eq!(
            last_attempt_status(Some("2026-12-01T10:00:00Z"), None),
            Some("succeeded")
        );
        assert_eq!(
            last_attempt_status(Some("2026-12-01T10:00:00Z"), Some("http_500: boom")),
            Some("failed")
        );
    }

    #[test]
    fn interval_normalization_clamps_to_the_config_range() {
        assert_eq!(normalize_interval_minutes(0), 1);
        assert_eq!(normalize_interval_minutes(10), 10);
        assert_eq!(normalize_interval_minutes(500), 120);
    }

    #[test]
    fn govern_derives_bucket_status_and_age_together() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        let repos = govern(
            vec![
                PoolRepo {
                    repo_id: 1,
                    repo_full_name: "a/one".to_owned(),
                    watcher_user_count: 2,
                    watcher_repo_total_sum: 3,
                    cached_stargazer_count: Some(10),
                    priority_rank: 1,
                    last_success_at: at(45),
                    last_attempt_at: at(5),
                    last_error_text: Some("http_500: boom".to_owned()),
                },
                PoolRepo {
                    repo_id: 2,
                    repo_full_name: "a/two".to_owned(),
                    watcher_user_count: 1,
                    watcher_repo_total_sum: 1,
                    cached_stargazer_count: None,
                    priority_rank: 2,
                    last_success_at: None,
                    last_attempt_at: None,
                    last_error_text: None,
                },
            ],
            now,
        );
        assert_eq!(repos[0].age_minutes, Some(45));
        assert_eq!(repos[0].age_bucket, "warm");
        assert_eq!(repos[0].last_attempt_status, Some("failed"));
        assert_eq!(repos[1].age_minutes, None);
        assert_eq!(repos[1].age_bucket, "missing");
        assert_eq!(repos[1].last_attempt_status, None);
    }
}
