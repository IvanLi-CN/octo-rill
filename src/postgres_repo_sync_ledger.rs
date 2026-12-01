//! Shared per-repository sync ledger.
//!
//! Both release read paths — the account-level `sync.releases` executor and the
//! single-repository `sync.repo_release` worker — record what happened to one
//! repository in `public.repo_release_sync_state`. The governance page and the
//! public metrics API derive aging, pressure and coverage from that ledger, so
//! the three-state semantics live here and nowhere else:
//!
//! - success (including `304 Not Modified`) advances `last_success_at` and
//!   `last_attempt_at`, keeps the newest validators and clears the error.
//! - failure advances `last_attempt_at` and records the error; it never rewrites
//!   `last_success_at`.
//! - deferral (anonymous read budget exhausted) writes nothing: the repository
//!   keeps its last known fact and stays `missing` until a real read happens.

use sqlx::{Executor, Postgres};

/// One successful read of a repository's releases.
pub(crate) struct SyncLedgerSuccess<'a> {
    pub(crate) repo_id: i64,
    pub(crate) etag: Option<&'a str>,
    pub(crate) last_modified: Option<&'a str>,
    pub(crate) not_modified: bool,
    pub(crate) pages_fetched: usize,
    pub(crate) fetched_count: usize,
    pub(crate) inserted_count: usize,
    pub(crate) updated_count: usize,
    pub(crate) unchanged_count: usize,
    pub(crate) stopped_reason: &'a str,
    pub(crate) now: &'a str,
}

/// Record a successful repository read for every consumer of the ledger.
pub(crate) async fn record_success<'e, E>(
    executor: E,
    success: &SyncLedgerSuccess<'_>,
) -> sqlx::Result<()>
where
    E: Executor<'e, Database = Postgres>,
{
    let not_modified_at = success.not_modified.then_some(success.now);
    sqlx::query(
        r#"
        INSERT INTO public.repo_release_sync_state (
          repo_id, etag, last_modified, last_success_at, last_attempt_at,
          last_not_modified_at, last_error_text, backoff_until, last_page_count,
          last_fetched_count, last_inserted_count, last_updated_count,
          last_unchanged_count, last_stopped_reason, updated_at
        )
        VALUES ($1, $2, $3, $4, $4, $5, NULL, NULL, $6, $7, $8, $9, $10, $11, $4)
        ON CONFLICT (repo_id) DO UPDATE SET
          etag = COALESCE(EXCLUDED.etag, public.repo_release_sync_state.etag),
          last_modified = COALESCE(EXCLUDED.last_modified, public.repo_release_sync_state.last_modified),
          last_success_at = EXCLUDED.last_success_at,
          last_attempt_at = EXCLUDED.last_attempt_at,
          last_not_modified_at = COALESCE(EXCLUDED.last_not_modified_at, public.repo_release_sync_state.last_not_modified_at),
          last_error_text = NULL,
          backoff_until = NULL,
          last_page_count = CASE
            WHEN EXCLUDED.last_page_count > 0 THEN EXCLUDED.last_page_count
            ELSE public.repo_release_sync_state.last_page_count
          END,
          last_fetched_count = CASE
            WHEN EXCLUDED.last_not_modified_at IS NOT NULL
              THEN public.repo_release_sync_state.last_fetched_count
            ELSE EXCLUDED.last_fetched_count
          END,
          last_inserted_count = CASE
            WHEN EXCLUDED.last_not_modified_at IS NOT NULL
              THEN public.repo_release_sync_state.last_inserted_count
            ELSE EXCLUDED.last_inserted_count
          END,
          last_updated_count = CASE
            WHEN EXCLUDED.last_not_modified_at IS NOT NULL
              THEN public.repo_release_sync_state.last_updated_count
            ELSE EXCLUDED.last_updated_count
          END,
          last_unchanged_count = CASE
            WHEN EXCLUDED.last_not_modified_at IS NOT NULL
              THEN public.repo_release_sync_state.last_unchanged_count
            ELSE EXCLUDED.last_unchanged_count
          END,
          last_stopped_reason = EXCLUDED.last_stopped_reason,
          updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(success.repo_id)
    .bind(success.etag)
    .bind(success.last_modified)
    .bind(success.now)
    .bind(not_modified_at)
    .bind(count_i64(success.pages_fetched))
    .bind(count_i64(success.fetched_count))
    .bind(count_i64(success.inserted_count))
    .bind(count_i64(success.updated_count))
    .bind(count_i64(success.unchanged_count))
    .bind(success.stopped_reason)
    .execute(executor)
    .await?;
    Ok(())
}

/// Record a failed repository read without disturbing the last success.
///
/// `backoff_until` is only supplied by callers whose scheduler re-queues the
/// repository automatically; the account-level sync retries on its next round
/// and passes `None`.
///
/// `preserve_backoff` keeps the durable gate another caller already set: the
/// account-level lane cannot express a retry window, so it must not clear the
/// single-repository worker's backoff. Callers that own the gate pass `false`,
/// which also clears it when `backoff_until` is `None` (non-retryable failure).
pub(crate) async fn record_failure<'e, E>(
    executor: E,
    repo_id: i64,
    error_text: &str,
    backoff_until: Option<&str>,
    preserve_backoff: bool,
    now: &str,
) -> sqlx::Result<()>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query(
        r#"
        INSERT INTO public.repo_release_sync_state (
          repo_id, last_attempt_at, last_error_text, backoff_until, updated_at
        )
        VALUES ($1, $2, $3, $4, $2)
        ON CONFLICT (repo_id) DO UPDATE SET
          last_attempt_at = EXCLUDED.last_attempt_at,
          last_error_text = EXCLUDED.last_error_text,
          backoff_until = CASE
            WHEN $5 THEN public.repo_release_sync_state.backoff_until
            ELSE EXCLUDED.backoff_until
          END,
          updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(repo_id)
    .bind(now)
    .bind(error_text)
    .bind(backoff_until)
    .bind(preserve_backoff)
    .execute(executor)
    .await?;
    Ok(())
}

fn count_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_saturate_instead_of_wrapping() {
        assert_eq!(count_i64(0), 0);
        assert_eq!(count_i64(7), 7);
        assert_eq!(count_i64(usize::MAX), i64::MAX);
    }
}
