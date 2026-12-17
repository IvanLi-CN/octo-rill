//! Shared repository-release read decision for the PostgreSQL lanes.
//!
//! The legacy lane (`crate::sync::execute_repo_release_work_item`) never
//! assumed that the user who asked for a refresh could still read the
//! repository: it rotated through active candidate users and, for a repository
//! with a `github_public` usage row, fell back to an unauthenticated read.
//! Both PostgreSQL executors (`sync.repo_release` and `sync.releases`) need the
//! same decision, so it lives here once instead of drifting apart per lane.
//!
//! A connection GitHub refused (`github_connections.auth_invalid_at`) is not a
//! credential: the nomination skips a user whose every connection carries the
//! marker, and the account-wide enqueue skips a repository that has neither a
//! nominated candidate nor public evidence. Without that rule one refused token
//! re-read the same private repository every cycle and recorded the same 401
//! forever. Public evidence is the same rule in both places: a `github_public`
//! usage row, a star row, or an owned-repository star baseline. A repository
//! without it is never probed anonymously, because a private repository must
//! not be discovered by a read GitHub would count.
//!
//! The unauthenticated fallback is bounded by one process-wide
//! [`AnonymousBudget`]: GitHub counts anonymous requests per egress IP (60 per
//! hour), so a per-token accounting cannot see the exhaustion coming. A read
//! that finds the budget spent is deferred, not failed.
//!
//! The accelerator in front of `api.github.com` intermittently answers a 5xx
//! or a non-JSON body while the next request succeeds, so every page request
//! is sent at most twice: the initial call and one retry after a short
//! backoff. Only transport failures and upstream 5xx answers are retried; a
//! final denial for the credential or repository is not.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, LazyLock, Mutex as StdMutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode, header};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres};
use tracing::{debug, warn};

use crate::crypto::EncryptionKey;
use crate::postgres_auth_ext::mark_github_connection_auth_invalid;

/// Releases requested per page. GitHub allows 100, but the production
/// accelerator times out on the resulting large bodies for huge repositories
/// (a `openai/codex` page is ~50 MB at 100). Fifty keeps a page near 17 MB,
/// and twenty pages still span GitHub's 1000-result window exactly.
pub(crate) const RELEASES_PER_PAGE: usize = 50;
/// Page budget for one repository read; `MAX_PAGES * RELEASES_PER_PAGE` equals
/// the 1000-result limit GitHub exposes for list endpoints.
pub(crate) const MAX_PAGES: usize = 20;
/// GitHub list endpoints expose at most 1000 results; asking past that is a
/// guaranteed 422, and some intermediaries turn it into an HTML page.
const MAX_RELEASES_RESULTS: usize = 1_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Requests per page: the initial call plus one retry. One retry absorbs a
/// single proxy hiccup; more attempts would multiply the cost of an upstream
/// outage across every repository of an account.
const MAX_REQUEST_ATTEMPTS: usize = 2;
/// Backoff before each retry. Two attempts only spend the first tier; the
/// second documents the ceiling should the attempt budget ever grow.
const RETRY_BACKOFFS: [Duration; 2] = [Duration::from_millis(300), Duration::from_secs(1)];
const USER_AGENT: &str = "OctoRill";
const API_VERSION: &str = "2022-11-28";
/// Failure classes whose outcome can differ for another candidate user: the
/// credential cannot read *this* repository, or GitHub is throttling that
/// token. Rate limits are counted per token (and per token plus IP for the
/// secondary limit), so one throttled candidate says nothing about the next.
/// Every other class describes the upstream call itself (timeout, network,
/// decode) and would fail identically for any candidate.
const ROTATING_REASON_CODES: [&str; 6] = [
    "credentials_missing",
    "credentials_invalid",
    "credentials_forbidden",
    "scope_insufficient",
    "repo_inaccessible",
    "rate_limited",
];

/// Unauthenticated reads share GitHub's primary allowance for the egress IP:
/// 60 requests per hour. The local budget starts below that ceiling because the
/// same address also serves redirect hops and any other client behind the same
/// NAT, and because one repository refresh may spend several pages of it.
pub(crate) const ANONYMOUS_BUDGET_LIMIT: u32 = 50;
/// GitHub's primary rate-limit window; the fallback when no header names it.
const ANONYMOUS_BUDGET_WINDOW_SECS: i64 = 3_600;

/// A read that was not sent because the anonymous budget is spent.
///
/// This is not a failure: nothing upstream rejected the request and no error
/// state must be recorded. The next scheduled cycle retries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetDeferral {
    /// Anonymous requests left when the read was deferred; always zero.
    pub(crate) remaining: u32,
    /// Unix seconds when GitHub refills the allowance, when a response said so.
    pub(crate) reset_at_unix: Option<i64>,
}

impl BudgetDeferral {
    pub(crate) fn summary(self) -> String {
        match self
            .reset_at_unix
            .and_then(|reset| chrono::DateTime::from_timestamp(reset, 0))
        {
            Some(reset) => format!(
                "deferred_budget: anonymous GitHub read budget exhausted; refills at {}",
                reset.to_rfc3339()
            ),
            None => "deferred_budget: anonymous GitHub read budget exhausted".to_owned(),
        }
    }
}

/// Why a repository read produced no snapshot.
#[derive(Debug, Clone)]
pub(crate) enum ReleaseFetchError {
    /// The upstream read, or the local bookkeeping around it, failed.
    Failed(RefreshFailure),
    /// The anonymous budget is spent, so no request was sent at all.
    Deferred(BudgetDeferral),
}

impl ReleaseFetchError {
    /// Whether another candidate user may still read the repository.
    fn rotates_candidate(&self) -> bool {
        match self {
            Self::Failed(failure) => failure.rotates_candidate(),
            Self::Deferred(_) => false,
        }
    }

    fn http_status(&self) -> Option<u16> {
        match self {
            Self::Failed(failure) => failure.status,
            Self::Deferred(_) => None,
        }
    }
}

impl From<RefreshFailure> for ReleaseFetchError {
    fn from(failure: RefreshFailure) -> Self {
        Self::Failed(failure)
    }
}

/// Process-wide allowance for unauthenticated GitHub requests.
///
/// GitHub counts anonymous requests per egress IP, so every anonymous read of
/// this process — the single-repository worker lane and the account lane alike —
/// draws from the instance behind [`shared_anonymous_budget`]. The guarded
/// struct is constructed directly by tests so the window logic needs neither a
/// server nor the wall clock.
#[derive(Debug)]
pub(crate) struct AnonymousBudget {
    limit: u32,
    state: StdMutex<BudgetState>,
}

#[derive(Debug)]
struct BudgetState {
    remaining: u32,
    /// Unix seconds when GitHub refills the allowance, when known.
    reset_at_unix: Option<i64>,
    /// Unix seconds of the last charge, the fallback window anchor.
    last_spend_unix: Option<i64>,
}

impl BudgetState {
    /// Whether the local window has ended.
    ///
    /// The instant comes from GitHub's reset header. Without one, the guard
    /// falls back to an hour after the last charge: a local counter that
    /// outlived its real allowance would otherwise wedge anonymous reads.
    fn refill_due(&self, now_unix: i64) -> bool {
        self.reset_at_unix
            .or_else(|| {
                self.last_spend_unix
                    .map(|spent| spent + ANONYMOUS_BUDGET_WINDOW_SECS)
            })
            .is_some_and(|refill_at| now_unix >= refill_at)
    }
}

/// The one budget of this process. Both release executors share this `Arc`.
///
/// The metrics registry publishes `ANONYMOUS_BUDGET_LIMIT` itself, so creating
/// this budget must not publish a second initial value.
static SHARED_ANONYMOUS_BUDGET: LazyLock<Arc<AnonymousBudget>> =
    LazyLock::new(|| Arc::new(AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT)));

pub(crate) fn shared_anonymous_budget() -> Arc<AnonymousBudget> {
    Arc::clone(&SHARED_ANONYMOUS_BUDGET)
}

impl AnonymousBudget {
    pub(crate) fn with_limit(limit: u32) -> Self {
        Self {
            limit,
            state: StdMutex::new(BudgetState {
                remaining: limit,
                reset_at_unix: None,
                last_spend_unix: None,
            }),
        }
    }

    /// Requests left before the next refill. Read by the budget tests.
    #[cfg(test)]
    pub(crate) fn remaining(&self) -> u32 {
        self.guard().remaining
    }

    /// Charge one anonymous request, or report that the read must be deferred.
    ///
    /// The caller charges *before* sending, so a request that ends in an error
    /// or a 304 still counts: GitHub charged it too.
    pub(crate) fn acquire(&self, now_unix: i64) -> std::result::Result<(), BudgetDeferral> {
        let mut state = self.guard();
        if state.refill_due(now_unix) {
            // The window rolled over. Refill to the local ceiling; the next
            // response header calibrates the true count.
            state.remaining = self.limit;
            state.reset_at_unix = None;
            state.last_spend_unix = None;
        }
        if state.remaining == 0 {
            return Err(BudgetDeferral {
                remaining: 0,
                reset_at_unix: state.reset_at_unix,
            });
        }
        state.remaining -= 1;
        state.last_spend_unix = Some(now_unix);
        let remaining = state.remaining;
        drop(state);
        publish_anonymous_budget(remaining);
        Ok(())
    }

    /// Account for one redirect hop the shared HTTP client followed.
    ///
    /// The hop was already sent, so this only records it: it never defers, and
    /// it cannot take the count below zero.
    pub(crate) fn charge_redirect(&self) {
        let mut state = self.guard();
        state.remaining = state.remaining.saturating_sub(1);
        let remaining = state.remaining;
        drop(state);
        publish_anonymous_budget(remaining);
    }

    /// Reconcile with the `X-RateLimit-*` headers of a request just spent.
    ///
    /// The remaining count is authoritative only downwards: those headers also
    /// count anonymous requests this process never issued from the same egress
    /// IP. A later reset window is the exception — GitHub refilled the counter,
    /// so that header value replaces the stale local count.
    pub(crate) fn observe(&self, remaining: Option<u32>, reset_at_unix: Option<i64>) {
        let mut state = self.guard();
        let new_window = matches!(
            (reset_at_unix, state.reset_at_unix),
            (Some(reset), Some(stored)) if reset > stored
        );
        if new_window {
            state.remaining = remaining.unwrap_or(self.limit).min(self.limit);
            state.reset_at_unix = reset_at_unix;
        } else {
            if reset_at_unix.is_some() {
                state.reset_at_unix = reset_at_unix;
            }
            if let Some(remaining) = remaining {
                state.remaining = state.remaining.min(remaining);
            }
        }
        let remaining = state.remaining;
        drop(state);
        publish_anonymous_budget(remaining);
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, BudgetState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Publish the remaining allowance for scrapers; a no-op without a registry.
fn publish_anonymous_budget(remaining: u32) {
    if let Some(metrics) = crate::metrics::global() {
        metrics.set_anonymous_github_budget(remaining);
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// GitHub's primary rate-limit view of a response, for anonymous calibration.
fn parse_rate_limit(headers: &reqwest::header::HeaderMap) -> (Option<u32>, Option<i64>) {
    let parse = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<i64>().ok())
    };
    (
        parse("x-ratelimit-remaining").and_then(|value| u32::try_from(value).ok()),
        parse("x-ratelimit-reset"),
    )
}

/// Classified upstream or local failure for one repository refresh.
#[derive(Debug, Clone)]
pub(crate) struct RefreshFailure {
    pub(crate) reason_code: &'static str,
    pub(crate) message: String,
    pub(crate) retryable: bool,
    pub(crate) status: Option<u16>,
}

impl RefreshFailure {
    pub(crate) fn new(
        reason_code: &'static str,
        message: impl Into<String>,
        retryable: bool,
        status: Option<u16>,
    ) -> Self {
        Self {
            reason_code,
            message: message.into(),
            retryable,
            status,
        }
    }

    /// A local write/read failure that has no upstream classification.
    pub(crate) fn local(error: impl fmt::Display) -> Self {
        Self::new("local_error", error.to_string(), false, None)
    }

    pub(crate) fn summary(&self) -> String {
        format!("{}: {}", self.reason_code, self.message)
    }

    /// Whether another candidate user may still read the repository.
    pub(crate) fn rotates_candidate(&self) -> bool {
        ROTATING_REASON_CODES.contains(&self.reason_code)
    }

    /// Whether re-sending the same request could plausibly succeed.
    ///
    /// Only transport-level failures and upstream 5xx answers qualify: the
    /// proxy in front of the API is known to inject single 502/503/504
    /// responses and HTML error bodies between two healthy calls. Rate limits
    /// are excluded on purpose — an immediate retry spends the same exhausted
    /// allowance, so candidate rotation stays in charge — as are denials for
    /// the credential or the repository itself.
    pub(crate) fn retries_request(&self) -> bool {
        if matches!(
            self.reason_code,
            "network_error" | "timeout" | "decode_error"
        ) {
            return self.retryable;
        }
        self.status
            .is_some_and(|status| (500..=599).contains(&status))
    }
}

impl fmt::Display for RefreshFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.summary().as_str())
    }
}

/// One repository read: conditional state, pages and parsed releases.
#[derive(Debug, Default)]
pub(crate) struct RepositoryFetch {
    pub(crate) not_modified: bool,
    pub(crate) releases: Vec<Value>,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    pub(crate) pages_fetched: usize,
    pub(crate) stopped_reason: String,
}

/// Which credential produced a successful read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FetchVia {
    /// The user named by the task payload.
    User,
    /// A rotated candidate user (follower, publisher, baseline owner).
    Candidate,
    /// Unauthenticated read of a public repository.
    Public,
}

impl FetchVia {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Candidate => "candidate",
            Self::Public => "public",
        }
    }
}

/// A successful read plus the access path that produced it.
#[derive(Debug)]
pub(crate) struct ReleaseFetchOutcome {
    pub(crate) fetch: RepositoryFetch,
    pub(crate) via: FetchVia,
    /// The candidate user whose token was used; unset for the public path.
    pub(crate) candidate_user_id: Option<String>,
    pub(crate) public_usage: PublicReleaseUsageAccess,
}

/// Whether the repository is registered by API consumers.
///
/// `exists` keeps the legacy usage bookkeeping decision: a repository without
/// any registration row updates nothing. Whether the anonymous path is allowed
/// is a separate read (see [`load_public_evidence`]), so a healthy repository
/// never pays for it.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PublicReleaseUsageAccess {
    pub(crate) exists: bool,
}

/// The repository scope plus the user the task was queued for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReleaseFetchRequest<'a> {
    pub(crate) repo_id: i64,
    pub(crate) repo_full_name: &'a str,
    pub(crate) requested_by_user_id: &'a str,
}

#[derive(Debug, Clone, FromRow)]
struct CredentialRow {
    id: String,
    access_token_ciphertext: Vec<u8>,
    access_token_nonce: Vec<u8>,
}

/// Memoized GitHub connections per user for one task execution.
///
/// The account-wide lane reads many repositories for the same viewer, so the
/// credential lookup must not run once per repository.
#[derive(Debug, Default)]
pub(crate) struct ReleaseCredentialCache {
    connections: tokio::sync::Mutex<HashMap<String, Vec<CredentialRow>>>,
}

impl ReleaseCredentialCache {
    /// Shared by every concurrent repository fetch of one task, so N parallel
    /// repositories load each candidate user's connections at most once.
    async fn connections_for(
        &self,
        pool: &PgPool,
        user_id: &str,
    ) -> sqlx::Result<Vec<CredentialRow>> {
        if let Some(cached) = self.connections.lock().await.get(user_id) {
            return Ok(cached.clone());
        }
        let rows = sqlx::query_as::<_, CredentialRow>(
            // A connection GitHub refused is not a credential the rotation can
            // spend: trying it next to a usable connection only repeats the
            // same 401 for every repository of the run. Re-authorizing clears
            // `auth_invalid_at`, so the list picks the connection up again.
            "SELECT id, access_token_ciphertext, access_token_nonce FROM public.github_connections WHERE user_id = $1 AND auth_invalid_at IS NULL ORDER BY linked_at ASC, id ASC",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await?;
        self.connections
            .lock()
            .await
            .entry(user_id.to_owned())
            .or_insert_with(|| rows.clone());
        Ok(rows)
    }
}

#[derive(Debug, FromRow)]
struct SyncStateRow {
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(Debug, FromRow)]
struct UsageCountsRow {
    total_count: i64,
}

/// Read one repository's releases, rotating candidate users and falling back
/// to an unauthenticated read of a repository with public evidence.
///
/// `budget` is the process-wide anonymous allowance; only the fallback draws
/// from it, so candidate rotation is decided exactly as before.
pub(crate) async fn fetch_releases(
    pool: &PgPool,
    http: &Client,
    encryption_key: &EncryptionKey,
    request: &ReleaseFetchRequest<'_>,
    credentials: &ReleaseCredentialCache,
    budget: &AnonymousBudget,
) -> std::result::Result<ReleaseFetchOutcome, ReleaseFetchError> {
    let public_usage = load_public_release_usage_access(pool, request.repo_id).await?;
    let mut candidates = load_candidate_user_ids(pool, request.repo_id).await?;
    // The user the task was queued for keeps the first attempt when the rule
    // set still nominates them; the rest keep the activity ordering.
    if let Some(index) = candidates
        .iter()
        .position(|candidate| candidate == request.requested_by_user_id)
    {
        let requested = candidates.remove(index);
        candidates.insert(0, requested);
    }
    let sync_state = load_sync_state(pool, request.repo_id).await?;

    // A refused credential no longer nominates its user, so a repository whose
    // every watcher was refused has nothing to rotate through. The anonymous
    // path is then the only access path left; without public evidence the
    // failure names the credential, never the repository, because the
    // repository itself was never observed to be unreadable.
    if candidates.is_empty() {
        return fetch_anonymously_if_public(
            pool,
            http,
            request,
            sync_state.as_ref(),
            budget,
            public_usage,
            None,
        )
        .await;
    }

    let (fetch, via, candidate_user_id) = match rotate_candidates(
        &candidates,
        request.requested_by_user_id,
        request.repo_full_name,
        &CredentialAttempt {
            pool,
            http,
            encryption_key,
            request,
            sync_state: sync_state.as_ref(),
            credentials,
        },
    )
    .await
    {
        Ok(read) => read,
        // A deferral describes the budget, not the repository: retrying another
        // credential or the anonymous path would spend money we do not have.
        Err(deferral @ ReleaseFetchError::Deferred(_)) => return Err(deferral),
        Err(ReleaseFetchError::Failed(failure)) => {
            // Only a credential-shaped failure leaves another access path
            // open: a transport or decode failure would repeat anonymously.
            if !failure.rotates_candidate() {
                return Err(failure.into());
            }
            // The failure is handed over so a refused anonymous read keeps the
            // credential classification instead of becoming a 404.
            return fetch_anonymously_if_public(
                pool,
                http,
                request,
                sync_state.as_ref(),
                budget,
                public_usage,
                Some(failure),
            )
            .await;
        }
    };
    Ok(ReleaseFetchOutcome {
        fetch,
        via,
        candidate_user_id: Some(candidate_user_id),
        public_usage,
    })
}

/// Unauthenticated read of a repository that has public evidence, or the
/// failure that must be reported when the read is not allowed or also fails.
///
/// `credential_failure` is the classification candidate rotation ended with,
/// when a candidate was attempted. A refusal of the anonymous read must not
/// overrule it: the governance page has to keep naming the real cause
/// (`credentials_invalid: ... 401`) instead of a 404-shaped
/// `repo_inaccessible`. A spent anonymous budget is not a failure and stays a
/// deferral, so the next cycle retries the repository.
///
/// Public evidence is loaded here, not on every repository fetch: only a read
/// that has to choose between the anonymous path and a failure pays for it.
async fn fetch_anonymously_if_public(
    pool: &PgPool,
    http: &Client,
    request: &ReleaseFetchRequest<'_>,
    sync_state: Option<&SyncStateRow>,
    budget: &AnonymousBudget,
    public_usage: PublicReleaseUsageAccess,
    credential_failure: Option<RefreshFailure>,
) -> std::result::Result<ReleaseFetchOutcome, ReleaseFetchError> {
    if !load_public_evidence(pool, request.repo_id).await? {
        let failure = credential_failure.unwrap_or_else(|| {
            RefreshFailure::new(
                "credentials_missing",
                format!(
                    "no usable GitHub connection remains for {}",
                    request.repo_full_name
                ),
                false,
                None,
            )
        });
        return Err(failure.into());
    }
    match fetch_public(http, request, sync_state, budget).await {
        Ok(fetch) => Ok(ReleaseFetchOutcome {
            fetch,
            via: FetchVia::Public,
            candidate_user_id: None,
            public_usage,
        }),
        Err(ReleaseFetchError::Failed(failure)) => Err(match credential_failure {
            // The anonymous denial says nothing new about the repository: the
            // credential is still the cause the page must name.
            Some(credential_failure) => credential_failure.into(),
            None => failure.into(),
        }),
        Err(deferral @ ReleaseFetchError::Deferred(_)) => Err(deferral),
    }
}

/// One candidate user's chance at reading the repository.
///
/// Both callers of [`rotate_candidates`] live in this module: the production
/// implementation over GitHub connections, and the rotation tests over
/// scripted answers.
#[async_trait]
trait CandidateAttempt {
    async fn attempt(
        &self,
        candidate: &str,
    ) -> std::result::Result<RepositoryFetch, ReleaseFetchError>;
}

/// The production attempt: every GitHub connection of one candidate user.
struct CredentialAttempt<'a> {
    pool: &'a PgPool,
    http: &'a Client,
    encryption_key: &'a EncryptionKey,
    request: &'a ReleaseFetchRequest<'a>,
    sync_state: Option<&'a SyncStateRow>,
    credentials: &'a ReleaseCredentialCache,
}

#[async_trait]
impl CandidateAttempt for CredentialAttempt<'_> {
    async fn attempt(
        &self,
        candidate: &str,
    ) -> std::result::Result<RepositoryFetch, ReleaseFetchError> {
        fetch_for_user(
            self.pool,
            self.http,
            self.encryption_key,
            self.request,
            candidate,
            self.sync_state,
            self.credentials,
        )
        .await
    }
}

/// Try the candidate users in order, returning the first read that succeeds.
///
/// A failure classified as [`RefreshFailure::rotates_candidate`] means another
/// candidate may still read the repository, so the rotation continues; any
/// other failure describes the upstream call itself and stops it. When every
/// candidate fails, the classification carrying an HTTP status wins over a
/// purely local one, and the first attempt decides between two of equal rank.
async fn rotate_candidates(
    candidates: &[String],
    requested_by_user_id: &str,
    repo_full_name: &str,
    attempt: &impl CandidateAttempt,
) -> std::result::Result<(RepositoryFetch, FetchVia, String), ReleaseFetchError> {
    let mut first_failure: Option<ReleaseFetchError> = None;
    let mut upstream_failure: Option<ReleaseFetchError> = None;
    for candidate in candidates {
        match attempt.attempt(candidate.as_str()).await {
            Ok(fetch) => {
                let via = if candidate == requested_by_user_id {
                    FetchVia::User
                } else {
                    FetchVia::Candidate
                };
                if via == FetchVia::Candidate {
                    warn!(
                        event = "upstream.call",
                        operation = "repo_release_fetch",
                        repo = repo_full_name,
                        requested_by = requested_by_user_id,
                        candidate_user_id = candidate,
                        "reading repository releases through a rotated candidate user"
                    );
                }
                return Ok((fetch, via, candidate.clone()));
            }
            Err(error) => {
                let rotates = error.rotates_candidate();
                // A candidate without a usable connection says nothing about
                // the repository, so an actual upstream classification wins.
                if error.http_status().is_some() && upstream_failure.is_none() {
                    upstream_failure = Some(error.clone());
                }
                first_failure.get_or_insert(error);
                if !rotates {
                    // Not a credential or throttle problem: another candidate
                    // token would hit the same upstream condition. The
                    // anonymous read can still succeed, so stop rotating but
                    // keep the fallback.
                    break;
                }
            }
        }
    }
    Err(upstream_failure.or(first_failure).unwrap_or_else(|| {
        RefreshFailure::new(
            "credentials_missing",
            format!("no usable GitHub connection for {repo_full_name}"),
            false,
            None,
        )
        .into()
    }))
}

/// SQL predicate naming the users who may be nominated as candidates for one
/// repository. `user` is a `public.users` expression and `repo` an SQL
/// expression carrying the repository id.
///
/// The rule set mirrors the legacy `load_repo_release_candidate_users`. The
/// follow arm is spelled out over the three sources of
/// `public.user_following_repos` (`user_repo_associations`, `starred_repos`,
/// `owned_repo_star_baselines`) instead of reading that view, so the query
/// keeps working when a fixture or migration rebuilds the view's inputs.
/// Disabled and paused users never sync, and a `private_owner_published` usage
/// row stops nominating its publisher once it is marked inaccessible.
///
/// A connection GitHub refused (`auth_invalid_at` set) is not a credential the
/// rotation can use: re-authorizing clears the marker in
/// `upsert_github_connection`, so the user returns to the nomination on the
/// next cycle without a restart. Keep `auth_invalid_at` a `text` comparison;
/// the production column is text and only a reader that needs to order by the
/// instant may cast it.
fn candidate_nomination_sql(user: &str, repo: &str) -> String {
    format!(
        r#"
        {user}.is_disabled = 0
        AND {user}.paused_at IS NULL
        AND EXISTS (
          SELECT 1
          FROM public.github_connections gc
          WHERE gc.user_id = {user}.id
            AND gc.auth_invalid_at IS NULL
        )
        AND (
          EXISTS (
            SELECT 1
            FROM public.user_repo_associations sr
            WHERE sr.user_id = {user}.id
              AND sr.repo_id = {repo}
              AND sr.is_following <> 0
          )
          OR EXISTS (
            SELECT 1
            FROM public.starred_repos st
            WHERE st.user_id = {user}.id
              AND st.repo_id = {repo}
              -- An association row is the user's explicit follow state:
              -- a residual star must not nominate an unfollowed user.
              AND NOT EXISTS (
                SELECT 1
                FROM public.user_repo_associations ura
                WHERE ura.user_id = {user}.id
                  AND ura.repo_full_name_lower = lower(st.full_name)
              )
          )
          OR EXISTS (
            SELECT 1
            FROM public.public_repo_release_usage pu
            WHERE pu.repo_id = {repo}
              AND pu.access_kind = 'private_owner_published'
              AND pu.published_by_user_id = {user}.id
              AND pu.last_sync_status <> 'inaccessible'
          )
          OR EXISTS (
            SELECT 1
            FROM public.owned_repo_star_baselines ob
            WHERE ob.user_id = {user}.id
              AND ob.repo_id = {repo}
          )
        )
        "#
    )
}

/// SQL `SELECT` of the repository ids that prove a repository is public
/// without a token.
///
/// An API consumer's `github_public` usage row names a repository already
/// served through the anonymous read path; a row marked `inaccessible` must not
/// send another anonymous request to a repository GitHub has already refused.
/// A star row and an owned-repository star baseline only exist for repositories
/// GitHub exposes publicly. The set is spliced into the read decision and the
/// account-sync enqueue so the two cannot disagree: a private repository must
/// never be probed anonymously.
fn public_evidence_repo_ids_sql() -> &'static str {
    r#"
    SELECT repo_id
    FROM public.public_repo_release_usage
    WHERE access_kind = 'github_public'
      AND last_sync_status <> 'inaccessible'
      AND repo_id IS NOT NULL
    UNION
    SELECT repo_id FROM public.starred_repos
    UNION
    SELECT repo_id FROM public.owned_repo_star_baselines
    "#
}

/// Users that may nominate a repository at all: active accounts with at least
/// one GitHub connection GitHub has not refused.
fn candidate_users_sql() -> &'static str {
    r#"
    SELECT u.id
    FROM public.users u
    WHERE u.is_disabled = 0
      AND u.paused_at IS NULL
      AND EXISTS (
        SELECT 1
        FROM public.github_connections gc
        WHERE gc.user_id = u.id
          AND gc.auth_invalid_at IS NULL
      )
    "#
}

/// SQL `SELECT` of the repositories at least one candidate user may read.
///
/// This is the set form of [`candidate_nomination_sql`]: the same four arms,
/// but expanded per candidate user through the `(user_id, …)` indexes instead
/// of evaluated as a correlated subquery per visible repository. The
/// per-row form made the account-sync read scale with pool size times users
/// rather than with the candidate users' own repository count.
fn nominated_repo_ids_sql() -> &'static str {
    r#"
    SELECT sr.repo_id
    FROM candidates c
    JOIN public.user_repo_associations sr ON sr.user_id = c.id
    WHERE sr.is_following <> 0
      AND sr.repo_id IS NOT NULL
    UNION
    SELECT st.repo_id
    FROM candidates c
    JOIN public.starred_repos st ON st.user_id = c.id
    WHERE st.repo_id IS NOT NULL
      -- An association row is the user's explicit follow state: a residual
      -- star must not nominate an unfollowed user.
      AND NOT EXISTS (
        SELECT 1
        FROM public.user_repo_associations ura
        WHERE ura.user_id = st.user_id
          AND ura.repo_full_name_lower = lower(st.full_name)
      )
    UNION
    SELECT pu.repo_id
    FROM candidates c
    JOIN public.public_repo_release_usage pu ON pu.published_by_user_id = c.id
    WHERE pu.access_kind = 'private_owner_published'
      AND pu.last_sync_status <> 'inaccessible'
      AND pu.repo_id IS NOT NULL
    UNION
    SELECT ob.repo_id
    FROM candidates c
    JOIN public.owned_repo_star_baselines ob ON ob.user_id = c.id
    WHERE ob.repo_id IS NOT NULL
    "#
}

/// Active users who may be able to read the repository, payload user first.
///
/// A user whose every GitHub connection was refused is not nominated: the only
/// thing the rotation could do with that user is repeat the same 401.
async fn load_candidate_user_ids(
    pool: &PgPool,
    repo_id: i64,
) -> std::result::Result<Vec<String>, RefreshFailure> {
    sqlx::query_scalar::<_, String>(&format!(
        "SELECT u.id FROM public.users u WHERE {} ORDER BY u.last_active_at DESC NULLS LAST, u.id ASC",
        candidate_nomination_sql("u", "$1"),
    ))
    .bind(repo_id)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        RefreshFailure::new(
            "sync_state_error",
            format!("load repo release candidate users: {error}"),
            false,
            None,
        )
    })
}

/// One repository of an account-wide release sync.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct AccountSyncRepo {
    pub(crate) repo_id: i64,
    pub(crate) full_name: String,
    /// Last successful read from `repo_release_sync_state`, or `None` without
    /// one. Only the account lane reads it, to order the run.
    pub(crate) last_success_at: Option<String>,
}

/// Repositories one account-wide `sync.releases` run must refresh.
///
/// The account lane is the periodic retry for the whole refresh pool, so it is
/// also the place where a repository with no usable credential and no public
/// evidence has to stop: every cycle would attempt the same doomed read. Such a
/// repository is skipped here instead of being backed off, because the durable
/// backoff (`repo_release_sync_state.backoff_until`) only gates
/// `sync.repo_release` claims while this lane re-derives its list every run.
/// The predicate is evaluated on every call, so re-authorizing a connection
/// brings the repository back on the next cycle without a restart.
///
/// A repository can appear more than once: the view is a UNION ALL and rename
/// history keeps one row per former name. This lane keys work on `repo_id`, so
/// collapse to one row per repository and keep the newest name, which is the
/// one GitHub still resolves.
///
/// The returned list is ordered oldest-success first (missing or unparsable
/// counts as oldest, ties break on `repo_id`). A cycle's anonymous budget only
/// covers part of a list, so a fixed repository-id order would spend it on the
/// same head every hour and starve the tail forever; refreshing the stalest
/// first lets every anonymous repository reach the front on a later cycle.
pub(crate) async fn load_account_sync_repos(
    pool: &PgPool,
    user_id: &str,
) -> sqlx::Result<Vec<AccountSyncRepo>> {
    let mut repos = sqlx::query_as::<_, AccountSyncRepo>(&format!(
        r#"
        WITH candidates AS (
          {candidates}
        ),
        nominated_repos AS (
          {nominated}
        ),
        readable_repos AS (
          SELECT repo_id FROM nominated_repos
          UNION
          SELECT repo_id FROM ({evidence}) evidence
        ),
        visible AS (
          SELECT DISTINCT ON (visible.repo_id) visible.repo_id, visible.full_name
          FROM public.user_release_visible_repos visible
          WHERE visible.user_id = $1
            AND visible.repo_id IN (SELECT repo_id FROM readable_repos)
          ORDER BY visible.repo_id,
                   visible.updated_at::timestamptz DESC NULLS LAST,
                   visible.full_name
        )
        SELECT visible.repo_id,
               visible.full_name,
               ledger.last_success_at
        FROM visible
        LEFT JOIN public.repo_release_sync_state ledger
          ON ledger.repo_id = visible.repo_id
        "#,
        candidates = candidate_users_sql(),
        nominated = nominated_repo_ids_sql(),
        evidence = public_evidence_repo_ids_sql(),
    ))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    repos.sort_by(|left, right| {
        refresh_priority(left.last_success_at.as_deref())
            .cmp(&refresh_priority(right.last_success_at.as_deref()))
            .then(left.repo_id.cmp(&right.repo_id))
    });
    Ok(repos)
}

/// The instant a repository was last refreshed, for ordering the account run.
///
/// A missing or unparsable timestamp is `None`, which sorts before every real
/// instant: a repository that never succeeded is the stalest of all.
fn refresh_priority(last_success_at: Option<&str>) -> Option<DateTime<Utc>> {
    last_success_at
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|parsed| parsed.with_timezone(&Utc))
}

/// Whether an unauthenticated read is still allowed for the repository.
async fn load_public_release_usage_access(
    pool: &PgPool,
    repo_id: i64,
) -> std::result::Result<PublicReleaseUsageAccess, RefreshFailure> {
    let row = sqlx::query_as::<_, UsageCountsRow>(
        r#"
        SELECT COUNT(*) AS total_count
        FROM public.public_repo_release_usage
        WHERE repo_id = $1
          AND last_sync_status <> 'inaccessible'
        "#,
    )
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        RefreshFailure::new(
            "sync_state_error",
            format!("load public release usage: {error}"),
            false,
            None,
        )
    })?;
    Ok(PublicReleaseUsageAccess {
        exists: row.total_count > 0,
    })
}

/// Whether the repository has evidence that GitHub serves it without a token.
///
/// Loaded only when the read decision has to choose the anonymous path, so a
/// healthy repository fetch does not spend a query on it. The set itself is
/// shared with the account-sync enqueue (see [`public_evidence_repo_ids_sql`]).
async fn load_public_evidence(
    pool: &PgPool,
    repo_id: i64,
) -> std::result::Result<bool, RefreshFailure> {
    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS (SELECT 1 FROM ({evidence}) evidence WHERE evidence.repo_id = $1)",
        evidence = public_evidence_repo_ids_sql(),
    ))
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        RefreshFailure::new(
            "sync_state_error",
            format!("load public release evidence: {error}"),
            false,
            None,
        )
    })
}

async fn load_sync_state(
    pool: &PgPool,
    repo_id: i64,
) -> std::result::Result<Option<SyncStateRow>, RefreshFailure> {
    sqlx::query_as::<_, SyncStateRow>(
        "SELECT etag, last_modified FROM public.repo_release_sync_state WHERE repo_id = $1 LIMIT 1",
    )
    .bind(repo_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        RefreshFailure::new(
            "sync_state_error",
            format!("load repo release sync state: {error}"),
            false,
            None,
        )
    })
}

/// Record the outcome for every API consumer of the repository.
///
/// `ready` on success, `inaccessible` when GitHub denies the repository, and
/// `failed` for any other class, exactly like the legacy usage bookkeeping. A
/// repository without usage rows simply updates nothing.
pub(crate) async fn mark_public_usage_ready<'e, E>(
    executor: E,
    repo_id: i64,
    now: &str,
) -> sqlx::Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    mark_public_usage(executor, repo_id, "ready", None, now).await
}

pub(crate) async fn mark_public_usage_failed<'e, E>(
    executor: E,
    repo_id: i64,
    failure: &RefreshFailure,
    now: &str,
) -> sqlx::Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let status = if failure.reason_code == "repo_inaccessible" {
        "inaccessible"
    } else {
        "failed"
    };
    mark_public_usage(
        executor,
        repo_id,
        status,
        Some(failure.summary().as_str()),
        now,
    )
    .await
}

async fn mark_public_usage<'e, E>(
    executor: E,
    repo_id: i64,
    status: &str,
    error_text: Option<&str>,
    now: &str,
) -> sqlx::Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query(
        r#"
        UPDATE public.public_repo_release_usage
        SET last_sync_status = $2,
            last_sync_error = $3,
            updated_at = $4
        WHERE repo_id = $1
        "#,
    )
    .bind(repo_id)
    .bind(status)
    .bind(error_text)
    .bind(now)
    .execute(executor)
    .await?;
    Ok(())
}

/// Try every GitHub connection of one user, rotating on token-scoped failures.
async fn fetch_for_user(
    pool: &PgPool,
    http: &Client,
    encryption_key: &EncryptionKey,
    request: &ReleaseFetchRequest<'_>,
    user_id: &str,
    sync_state: Option<&SyncStateRow>,
    credentials: &ReleaseCredentialCache,
) -> std::result::Result<RepositoryFetch, ReleaseFetchError> {
    let connections = credentials
        .connections_for(pool, user_id)
        .await
        .map_err(|error| {
            RefreshFailure::new(
                "sync_state_error",
                format!("load github connections: {error}"),
                false,
                None,
            )
        })?;
    if connections.is_empty() {
        return Err(RefreshFailure::new(
            "credentials_missing",
            format!("no GitHub connection for user {user_id}"),
            false,
            None,
        )
        .into());
    }
    let mut last_failure = None;
    for connection in connections {
        let token = match encryption_key.decrypt_str(
            &connection.access_token_ciphertext,
            &connection.access_token_nonce,
        ) {
            Ok(token) => token,
            Err(error) => {
                warn!(
                    event = "upstream.call",
                    operation = "repo_release_fetch",
                    connection_id = connection.id,
                    error = %error,
                    "GitHub connection token could not be decrypted"
                );
                last_failure.get_or_insert_with(|| {
                    RefreshFailure::new(
                        "credentials_invalid",
                        format!("decrypt GitHub connection {}: {error}", connection.id),
                        false,
                        None,
                    )
                    .into()
                });
                continue;
            }
        };
        match fetch_with_token(http, request, Some(token.as_str()), sync_state, None).await {
            Ok(fetch) => return Ok(fetch),
            Err(ReleaseFetchError::Failed(failure)) if failure.rotates_candidate() => {
                warn!(
                    event = "upstream.call",
                    operation = "repo_release_fetch",
                    connection_id = connection.id,
                    repo = request.repo_full_name,
                    error_kind = failure.reason_code,
                    error_chain = failure.message,
                    http_status = failure.status,
                    "GitHub connection could not read repository releases"
                );
                // A 401 is the token, not this repository. Rotation keeps its
                // candidates exactly as before; the marker only lets the
                // scheduler stop minting the viewer-scoped syncs that cannot
                // rotate at all. A 403 here names one repository's permission
                // (`credentials_forbidden` or `scope_insufficient`), which says
                // nothing about the credential staying usable elsewhere, so it
                // is not recorded.
                if failure.reason_code == "credentials_invalid"
                    && let Err(mark_error) = mark_github_connection_auth_invalid(
                        pool,
                        connection.id.as_str(),
                        failure.message.as_str(),
                        Utc::now().to_rfc3339().as_str(),
                    )
                    .await
                {
                    warn!(
                        event = "upstream.call",
                        operation = "repo_release_fetch",
                        connection_id = connection.id,
                        error = %mark_error,
                        "GitHub connection auth marker could not be written"
                    );
                }
                last_failure = Some(failure.into());
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_failure.unwrap_or_else(|| {
        RefreshFailure::new(
            "credentials_missing",
            format!("no usable GitHub connection for user {user_id}"),
            false,
            None,
        )
        .into()
    }))
}

/// Unauthenticated read of a public repository.
///
/// Every page of it is charged to the process-wide anonymous budget before the
/// request leaves, and GitHub's rate-limit headers recalibrate that budget on
/// the way back.
async fn fetch_public(
    http: &Client,
    request: &ReleaseFetchRequest<'_>,
    sync_state: Option<&SyncStateRow>,
    budget: &AnonymousBudget,
) -> std::result::Result<RepositoryFetch, ReleaseFetchError> {
    fetch_with_token(http, request, None, sync_state, Some(budget)).await
}

/// One page request, already classified into the only three shapes the paging
/// loop cares about.
#[derive(Debug)]
struct PageResponse {
    not_modified: bool,
    /// GitHub refused the page because the endpoint caps its result set.
    pagination_limit: bool,
    releases: Vec<Value>,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Send one page, retrying the same URL at most once for transient failures.
///
/// The retry repeats the request instead of advancing the cursor, so the paging
/// loop never counts a page twice and never appends a partially decoded body.
/// Anonymous attempts charge the budget per request, exactly like GitHub counts
/// them, so a retried anonymous page spends two units.
async fn request_page(
    http: &Client,
    request: &ReleaseFetchRequest<'_>,
    token: Option<&str>,
    sync_state: Option<&SyncStateRow>,
    budget: Option<&AnonymousBudget>,
    page: usize,
    url: &str,
) -> std::result::Result<PageResponse, ReleaseFetchError> {
    for attempt in 1..=MAX_REQUEST_ATTEMPTS {
        let mut builder = http
            .get(url.to_owned())
            .timeout(REQUEST_TIMEOUT)
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION);
        if let Some(token) = token {
            builder = builder.bearer_auth(token);
        }
        if page == 1 {
            if let Some(etag) = sync_state.and_then(|state| state.etag.as_deref()) {
                builder = builder.header(header::IF_NONE_MATCH, etag);
            }
            if let Some(last_modified) = sync_state.and_then(|state| state.last_modified.as_deref())
            {
                builder = builder.header(header::IF_MODIFIED_SINCE, last_modified);
            }
        }
        // Charge before sending: GitHub counts the request even when it answers
        // 304 or an error, and a redirect hop is another request on the wire.
        if let Some(budget) = budget {
            budget
                .acquire(unix_now())
                .map_err(|deferral| defer_anonymous_read(request, page, deferral))?;
        }
        let response = match builder.send().await {
            Ok(response) => response,
            Err(error) => {
                let failure = classify_request_error(error);
                if retry_page(request, page, attempt, &failure).await {
                    continue;
                }
                return Err(failure.into());
            }
        };
        let status = response.status();
        let headers = response.headers().clone();
        if let Some(budget) = budget {
            // A renamed repository answers 301 and the shared client follows
            // it; that hop is another request from the same address. The client
            // hides how many hops it took, so charge the one that is certain and
            // let the rate-limit header below correct any residue.
            if response.url().as_str() != url {
                budget.charge_redirect();
            }
            let (remaining, reset_at_unix) = parse_rate_limit(&headers);
            budget.observe(remaining, reset_at_unix);
        }
        let etag = header_value(&headers, header::ETAG);
        let last_modified = header_value(&headers, header::LAST_MODIFIED);
        if status == StatusCode::NOT_MODIFIED {
            return Ok(PageResponse {
                not_modified: true,
                pagination_limit: false,
                releases: Vec::new(),
                etag,
                last_modified,
            });
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            // GitHub caps some list endpoints at 1000 results and answers the
            // next page with 422. That is the end of the repository's readable
            // history, not a failed read: stop here and keep what was already
            // fetched instead of discarding the whole snapshot.
            if page > 1 && status == StatusCode::UNPROCESSABLE_ENTITY && is_pagination_limit(&body)
            {
                debug!(
                    event = "upstream.call",
                    operation = "repo_release_fetch",
                    repo = request.repo_full_name,
                    page,
                    "GitHub release pagination reached its result cap"
                );
                return Ok(PageResponse {
                    not_modified: false,
                    pagination_limit: true,
                    releases: Vec::new(),
                    etag,
                    last_modified,
                });
            }
            let failure = classify_http_error(status, &headers, &body);
            if retry_page(request, page, attempt, &failure).await {
                continue;
            }
            return Err(failure.into());
        }
        match response.json::<Vec<Value>>().await {
            Ok(releases) => {
                return Ok(PageResponse {
                    not_modified: false,
                    pagination_limit: false,
                    releases,
                    etag,
                    last_modified,
                });
            }
            Err(error) => {
                // A malformed or truncated body is the proxy failure this
                // retry exists for. `json()` reports serde failures as
                // `is_decode()`, not `is_body()`, so both kinds must qualify.
                let failure = RefreshFailure::new(
                    "decode_error",
                    format!("decode GitHub releases: {error}"),
                    error.is_body()
                        || error.is_decode()
                        || error.is_connect()
                        || error.is_timeout(),
                    None,
                );
                if retry_page(request, page, attempt, &failure).await {
                    continue;
                }
                return Err(failure.into());
            }
        }
    }
    unreachable!("the last page attempt returns instead of exhausting the loop")
}

/// Whether a 422 body names GitHub's 1000-result pagination cap.
fn is_pagination_limit(body: &str) -> bool {
    body.to_ascii_lowercase()
        .contains("only the first 1000 results")
}

/// Wait out the retry backoff and report the retry. Returns `false` when the
/// failure is final or the attempt budget is spent.
async fn retry_page(
    request: &ReleaseFetchRequest<'_>,
    page: usize,
    attempt: usize,
    failure: &RefreshFailure,
) -> bool {
    if attempt >= MAX_REQUEST_ATTEMPTS || !failure.retries_request() {
        return false;
    }
    let backoff = RETRY_BACKOFFS
        .get(attempt - 1)
        .copied()
        .unwrap_or_else(|| RETRY_BACKOFFS[RETRY_BACKOFFS.len() - 1]);
    debug!(
        event = "upstream.call",
        operation = "repo_release_fetch",
        repo = request.repo_full_name,
        page,
        attempt,
        error_kind = failure.reason_code,
        backoff_ms = backoff.as_millis(),
        "retrying transient GitHub release page failure"
    );
    tokio::time::sleep(backoff).await;
    true
}

async fn fetch_with_token(
    http: &Client,
    request: &ReleaseFetchRequest<'_>,
    token: Option<&str>,
    sync_state: Option<&SyncStateRow>,
    budget: Option<&AnonymousBudget>,
) -> std::result::Result<RepositoryFetch, ReleaseFetchError> {
    let mut fetch = RepositoryFetch {
        stopped_reason: "page_budget".to_owned(),
        ..RepositoryFetch::default()
    };
    for page in 1..=MAX_PAGES {
        let url = format!(
            "{}/repos/{}/releases?per_page={RELEASES_PER_PAGE}&page={page}",
            crate::github_api::rest_base(),
            request.repo_full_name
        );
        let page_response =
            request_page(http, request, token, sync_state, budget, page, url.as_str()).await?;
        if page_response.pagination_limit {
            fetch.stopped_reason = "pagination_limit".to_owned();
            return Ok(fetch);
        }
        fetch.pages_fetched = page;
        if page == 1 {
            fetch.etag = page_response.etag;
            fetch.last_modified = page_response.last_modified;
        }
        if page_response.not_modified {
            fetch.not_modified = true;
            fetch.stopped_reason = "not_modified".to_owned();
            return Ok(fetch);
        }
        let page_len = page_response.releases.len();
        fetch.releases.extend(page_response.releases);
        if page_len == 0 {
            fetch.stopped_reason = "empty_page".to_owned();
            return Ok(fetch);
        }
        if page_len < RELEASES_PER_PAGE {
            fetch.stopped_reason = "short_page".to_owned();
            return Ok(fetch);
        }
        if reached_result_cap(page) {
            fetch.stopped_reason = "pagination_limit".to_owned();
            return Ok(fetch);
        }
    }
    Ok(fetch)
}

/// Whether the next page would cross GitHub's 1000-result window.
fn reached_result_cap(page: usize) -> bool {
    page * RELEASES_PER_PAGE >= MAX_RELEASES_RESULTS
}

fn header_value(headers: &reqwest::header::HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Report a spent anonymous budget: the request was never sent.
fn defer_anonymous_read(
    request: &ReleaseFetchRequest<'_>,
    page: usize,
    deferral: BudgetDeferral,
) -> ReleaseFetchError {
    warn!(
        event = "upstream.call",
        operation = "repo_release_fetch",
        repo = request.repo_full_name,
        page,
        deferred_reason = "anonymous_budget",
        anonymous_budget_remaining = deferral.remaining,
        anonymous_budget_reset_at = deferral.reset_at_unix,
        "anonymous GitHub read deferred: budget exhausted"
    );
    if let Some(metrics) = crate::metrics::global() {
        metrics.record_anonymous_github_deferral();
    }
    ReleaseFetchError::Deferred(deferral)
}

pub(crate) fn classify_request_error(error: reqwest::Error) -> RefreshFailure {
    let operation = "sync repo releases";
    if error.is_timeout() {
        return RefreshFailure::new("timeout", format!("{operation}: {error}"), true, None);
    }
    if error.is_connect() || error.is_request() {
        return RefreshFailure::new("network_error", format!("{operation}: {error}"), true, None);
    }
    RefreshFailure::new(
        "request_error",
        format!("{operation}: {error}"),
        false,
        None,
    )
}

pub(crate) fn classify_http_error(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) -> RefreshFailure {
    let operation = "sync repo releases";
    let remaining = headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let body_lower = body.to_ascii_lowercase();
    let rate_limit_signal = remaining == "0"
        || headers.contains_key("retry-after")
        || body_lower.contains("secondary rate limit")
        || body_lower.contains("abuse detection");
    let status_code = Some(status.as_u16());

    if status == StatusCode::UNAUTHORIZED {
        return RefreshFailure::new(
            "credentials_invalid",
            format!("{operation}: github returned 401"),
            false,
            status_code,
        );
    }
    if status == StatusCode::NOT_FOUND || status.as_u16() == 451 {
        return RefreshFailure::new(
            "repo_inaccessible",
            format!("{operation}: github returned {status}"),
            false,
            status_code,
        );
    }
    if status == StatusCode::FORBIDDEN && !rate_limit_signal {
        let reason_code =
            if body_lower.contains("scope") || body_lower.contains("resource not accessible") {
                "scope_insufficient"
            } else {
                "credentials_forbidden"
            };
        return RefreshFailure::new(
            reason_code,
            format!("{operation}: github returned 403"),
            false,
            status_code,
        );
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
        || rate_limit_signal
    {
        return RefreshFailure::new(
            "rate_limited",
            format!("{operation}: github returned {status}"),
            true,
            status_code,
        );
    }
    RefreshFailure::new(
        "github_http_error",
        format!("{operation}: github returned {status}"),
        false,
        status_code,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    type AttemptResult = std::result::Result<RepositoryFetch, ReleaseFetchError>;

    /// Budget operations publish into the process-wide gauge, so tests that
    /// spend budget must not interleave.
    static BUDGET_PUBLISH_LOCK: StdMutex<()> = StdMutex::new(());

    fn budget_publish_lock() -> std::sync::MutexGuard<'static, ()> {
        BUDGET_PUBLISH_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn http_errors_are_classified_like_the_legacy_lane() {
        let headers = reqwest::header::HeaderMap::new();
        let inaccessible = classify_http_error(StatusCode::NOT_FOUND, &headers, "");
        assert_eq!(inaccessible.reason_code, "repo_inaccessible");
        assert!(!inaccessible.retryable);

        let throttled = classify_http_error(StatusCode::TOO_MANY_REQUESTS, &headers, "");
        assert_eq!(throttled.reason_code, "rate_limited");
        assert!(throttled.retryable);

        let scope = classify_http_error(
            StatusCode::FORBIDDEN,
            &headers,
            "Resource not accessible by integration",
        );
        assert_eq!(scope.reason_code, "scope_insufficient");
        assert!(!scope.retryable);

        let upstream = classify_http_error(StatusCode::BAD_GATEWAY, &headers, "");
        assert_eq!(upstream.reason_code, "rate_limited");
        assert!(upstream.retryable);

        let unauthorized = classify_http_error(StatusCode::UNAUTHORIZED, &headers, "");
        assert_eq!(unauthorized.reason_code, "credentials_invalid");
    }

    #[test]
    fn credential_permission_and_throttle_classes_rotate() {
        for code in ROTATING_REASON_CODES {
            assert!(
                RefreshFailure::new(code, "synthetic", false, None).rotates_candidate(),
                "{code} must rotate"
            );
        }
        for code in [
            "timeout",
            "network_error",
            "request_error",
            "decode_error",
            "github_http_error",
            "sync_state_error",
            "local_error",
        ] {
            assert!(
                !RefreshFailure::new(code, "synthetic", true, None).rotates_candidate(),
                "{code} must not rotate"
            );
        }
    }

    /// The failure GitHub produces for a token whose primary limit is spent.
    fn throttled_403() -> RefreshFailure {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        let failure = classify_http_error(StatusCode::FORBIDDEN, &headers, "");
        assert_eq!(failure.reason_code, "rate_limited");
        assert_eq!(failure.status, Some(403));
        failure
    }

    /// Rotation probe whose answers are scripted, so candidate order and the
    /// final classification are asserted without a database or network.
    struct ScriptedAttempt {
        calls: std::sync::Mutex<Vec<String>>,
        answer: fn(&str) -> AttemptResult,
    }

    impl ScriptedAttempt {
        fn new(answer: fn(&str) -> AttemptResult) -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                answer,
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl CandidateAttempt for ScriptedAttempt {
        async fn attempt(&self, candidate: &str) -> AttemptResult {
            self.calls.lock().unwrap().push(candidate.to_owned());
            (self.answer)(candidate)
        }
    }

    fn readable() -> RepositoryFetch {
        RepositoryFetch {
            pages_fetched: 1,
            stopped_reason: "empty_page".to_owned(),
            ..RepositoryFetch::default()
        }
    }

    /// The classification of a rotation that ended in failure. A deferral is a
    /// different outcome, so the rotation tests must never see one.
    fn failure_of(error: ReleaseFetchError) -> RefreshFailure {
        match error {
            ReleaseFetchError::Failed(failure) => failure,
            ReleaseFetchError::Deferred(deferral) => {
                panic!("credential rotation reported a budget deferral: {deferral:?}")
            }
        }
    }

    fn throttled_first(candidate: &str) -> AttemptResult {
        if candidate == "user-a" {
            return Err(throttled_403().into());
        }
        Ok(readable())
    }

    fn always_throttled(_candidate: &str) -> AttemptResult {
        Err(throttled_403().into())
    }

    fn missing_then_throttled(candidate: &str) -> AttemptResult {
        if candidate == "user-a" {
            return Err(RefreshFailure::new(
                "credentials_missing",
                "no usable connection",
                false,
                None,
            )
            .into());
        }
        Err(throttled_403().into())
    }

    fn upstream_http_error(_candidate: &str) -> AttemptResult {
        Err(RefreshFailure::new(
            "github_http_error",
            "sync repo releases: github returned 500",
            false,
            Some(500),
        )
        .into())
    }

    #[tokio::test]
    async fn rate_limited_candidate_rotates_to_the_next_user() {
        let candidates = vec!["user-a".to_owned(), "user-b".to_owned()];
        let attempt = ScriptedAttempt::new(throttled_first);
        let (fetch, via, candidate_user_id) =
            rotate_candidates(&candidates, "user-a", "private/repo", &attempt)
                .await
                .expect("the second candidate reads the repository");
        assert_eq!(attempt.calls().as_slice(), ["user-a", "user-b"]);
        assert_eq!(via, FetchVia::Candidate);
        assert_eq!(candidate_user_id, "user-b");
        assert_eq!(fetch.pages_fetched, 1);
    }

    #[tokio::test]
    async fn exhausted_throttled_rotation_reports_rate_limited() {
        let candidates = vec!["user-a".to_owned(), "user-b".to_owned()];
        let attempt = ScriptedAttempt::new(always_throttled);
        let failure = failure_of(
            rotate_candidates(&candidates, "user-a", "private/repo", &attempt)
                .await
                .expect_err("every candidate is throttled"),
        );
        assert_eq!(attempt.calls().as_slice(), ["user-a", "user-b"]);
        assert_eq!(failure.reason_code, "rate_limited");
        assert_eq!(failure.status, Some(403));
    }

    #[tokio::test]
    async fn a_local_failure_does_not_hide_the_upstream_status() {
        let candidates = vec!["user-a".to_owned(), "user-b".to_owned()];
        let attempt = ScriptedAttempt::new(missing_then_throttled);
        let failure = failure_of(
            rotate_candidates(&candidates, "user-a", "private/repo", &attempt)
                .await
                .expect_err("no candidate reads the repository"),
        );
        assert_eq!(attempt.calls().as_slice(), ["user-a", "user-b"]);
        // `first_failure` is the status-less credentials_missing, but the
        // surfaced classification must stay the throttled upstream answer so
        // the worker keeps its retry backoff.
        assert_eq!(failure.reason_code, "rate_limited");
        assert_eq!(failure.status, Some(403));
        assert!(failure.retryable);
    }

    #[tokio::test]
    async fn non_rotating_failures_stop_the_rotation() {
        let candidates = vec!["user-a".to_owned(), "user-b".to_owned()];
        let attempt = ScriptedAttempt::new(upstream_http_error);
        let failure = failure_of(
            rotate_candidates(&candidates, "user-a", "private/repo", &attempt)
                .await
                .expect_err("the upstream call itself failed"),
        );
        assert_eq!(attempt.calls().as_slice(), ["user-a"]);
        assert_eq!(failure.reason_code, "github_http_error");
    }

    #[test]
    fn failure_summary_carries_the_reason_code() {
        let failure = RefreshFailure::new("timeout", "sync repo releases", true, None);
        assert_eq!(failure.summary(), "timeout: sync repo releases");
        assert_eq!(failure.to_string(), failure.summary());
    }

    #[test]
    fn transient_failures_retry_the_same_request() {
        let headers = reqwest::header::HeaderMap::new();
        // The accelerator answers 502/503/504 with an HTML body; the next call
        // for the same page often succeeds, so the page is re-sent.
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let failure = classify_http_error(status, &headers, "<html>bad gateway</html>");
            assert_eq!(failure.reason_code, "rate_limited", "{status}");
            assert!(failure.retryable, "{status}");
            assert!(failure.retries_request(), "{status} must retry");
        }
        for code in ["network_error", "timeout", "decode_error"] {
            assert!(
                RefreshFailure::new(code, "synthetic", true, None).retries_request(),
                "{code} must retry"
            );
        }
        // A 200 answer whose body is not the releases array is the same
        // transient class the proxy injects; only body-level decode errors
        // carry `retryable`, which is what the predicate reads.
        assert!(!RefreshFailure::new("decode_error", "synthetic", false, None).retries_request());
    }

    #[test]
    fn final_failures_do_not_retry_the_same_request() {
        let headers = reqwest::header::HeaderMap::new();
        for failure in [
            classify_http_error(StatusCode::NOT_FOUND, &headers, ""),
            classify_http_error(StatusCode::UNAUTHORIZED, &headers, ""),
            classify_http_error(
                StatusCode::FORBIDDEN,
                &headers,
                "Resource not accessible by integration",
            ),
            classify_http_error(StatusCode::TOO_MANY_REQUESTS, &headers, ""),
            throttled_403(),
        ] {
            assert!(
                !failure.retries_request(),
                "{} must be final (status {:?})",
                failure.reason_code,
                failure.status
            );
        }
        assert!(
            !RefreshFailure::new("repo_inaccessible", "synthetic", false, Some(451))
                .retries_request()
        );
        assert!(
            !RefreshFailure::new("deferred_budget", "synthetic", false, None).retries_request()
        );
    }

    #[test]
    fn retry_backoff_starts_short_and_is_capped_at_one_second() {
        // Two attempts per page spend only the first tier; the table documents
        // the policy the PR body publishes.
        assert_eq!(MAX_REQUEST_ATTEMPTS, 2);
        assert_eq!(
            RETRY_BACKOFFS,
            [Duration::from_millis(300), Duration::from_secs(1)]
        );
    }

    /// Serve one scripted HTTP response per connection, in order, and return
    /// the base URL plus the number of connections the client opened.
    async fn scripted_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<usize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback test server");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut served = 0usize;
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.expect("accept test request");
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write test response");
                served += 1;
            }
            served
        });
        (base, server)
    }

    fn fetch_request() -> ReleaseFetchRequest<'static> {
        ReleaseFetchRequest {
            repo_id: 1,
            repo_full_name: "seed/repo",
            requested_by_user_id: "user-a",
        }
    }

    #[tokio::test]
    async fn a_transient_page_failure_is_retried_once_without_double_counting() {
        let (base, server) = scripted_server(vec![
            ("504 Gateway Timeout", "<html>gateway timeout</html>"),
            ("200 OK", r#"[{"id":1,"tag_name":"v1"}]"#),
        ])
        .await;
        let http = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/repos/seed/repo/releases?per_page=100&page=1");
        let page = request_page(&http, &fetch_request(), None, None, None, 1, &url)
            .await
            .expect("the retried page is read");
        assert!(!page.not_modified);
        assert_eq!(page.releases.len(), 1);
        // The page was requested twice but decoded and appended once.
        assert_eq!(server.await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_permanent_page_failure_is_not_retried() {
        let (base, server) = scripted_server(vec![("404 Not Found", "{}")]).await;
        let http = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/repos/seed/repo/releases?per_page=100&page=1");
        let failure = failure_of(
            request_page(&http, &fetch_request(), None, None, None, 1, &url)
                .await
                .expect_err("a 404 is a final answer"),
        );
        assert_eq!(failure.reason_code, "repo_inaccessible");
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_non_json_success_body_is_retried_once() {
        // The accelerator sometimes answers 200 with an HTML error page.
        // reqwest reports the serde failure as `Kind::Decode`, which must
        // still qualify as retryable.
        let (base, server) = scripted_server(vec![
            ("200 OK", "<html>proxy error</html>"),
            ("200 OK", r#"[{"id":1,"tag_name":"v1"}]"#),
        ])
        .await;
        let http = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/repos/seed/repo/releases?per_page=100&page=1");
        let page = request_page(&http, &fetch_request(), None, None, None, 1, &url)
            .await
            .expect("the retried body decodes");
        assert_eq!(page.releases.len(), 1);
        assert_eq!(server.await.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_result_cap_422_stops_pagination_without_failing() {
        // GitHub caps some list endpoints at 1000 results; the page past the
        // cap answers 422. The already fetched pages must be kept.
        let body = r#"{"message":"Only the first 1000 results are available.","status":"422"}"#;
        let (base, server) = scripted_server(vec![("422 Unprocessable Entity", body)]).await;
        let http = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/repos/seed/repo/releases?per_page=50&page=21");
        let page = request_page(&http, &fetch_request(), None, None, None, 21, &url)
            .await
            .expect("the result cap is a normal stop");
        assert!(page.pagination_limit);
        assert!(page.releases.is_empty());
        assert_eq!(server.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn another_422_stays_a_failure() {
        let (base, server) = scripted_server(vec![(
            "422 Unprocessable Entity",
            r#"{"message":"Validation Failed"}"#,
        )])
        .await;
        let http = Client::builder().no_proxy().build().unwrap();
        let url = format!("{base}/repos/seed/repo/releases?per_page=100&page=2");
        let failure = failure_of(
            request_page(&http, &fetch_request(), None, None, None, 2, &url)
                .await
                .expect_err("a validation error is final"),
        );
        assert_eq!(failure.reason_code, "github_http_error");
        assert_eq!(server.await.unwrap(), 1);
    }

    #[test]
    fn pagination_cap_detection_is_specific_to_the_github_message() {
        assert!(is_pagination_limit(
            r#"{"message":"Only the first 1000 results are available."}"#
        ));
        assert!(is_pagination_limit(
            "ONLY THE FIRST 1000 RESULTS ARE AVAILABLE"
        ));
        assert!(!is_pagination_limit(r#"{"message":"Validation Failed"}"#));
        assert!(!is_pagination_limit(""));
    }

    #[test]
    fn page_budget_stops_exactly_at_the_github_result_cap() {
        assert_eq!(RELEASES_PER_PAGE, 50);
        assert_eq!(MAX_PAGES * RELEASES_PER_PAGE, MAX_RELEASES_RESULTS);
        assert!(!reached_result_cap(19));
        assert!(reached_result_cap(20));
    }

    #[test]
    fn fetch_via_names_the_chosen_access_path() {
        assert_eq!(FetchVia::User.as_str(), "user");
        assert_eq!(FetchVia::Candidate.as_str(), "candidate");
        assert_eq!(FetchVia::Public.as_str(), "public");
    }

    #[test]
    fn anonymous_budget_defers_once_spent() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(2);
        assert!(budget.acquire(1_000).is_ok());
        assert!(budget.acquire(1_000).is_ok());
        assert_eq!(budget.remaining(), 0);
        let deferral = budget
            .acquire(1_000)
            .expect_err("a spent budget must defer, not borrow");
        assert_eq!(deferral.remaining, 0);
        assert_eq!(
            deferral.summary(),
            "deferred_budget: anonymous GitHub read budget exhausted"
        );
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn anonymous_budget_gauge_starts_at_the_limit() {
        let _lock = budget_publish_lock();
        // The registry seeds the gauge; the budget only publishes after a spend.
        let metrics = crate::metrics::install_global(Arc::new(crate::metrics::Metrics::new()));
        metrics.set_enabled(true);
        let budget = AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT);
        let body = metrics.encode().expect("encode metrics");
        assert!(body.contains("octorill_anonymous_github_budget_remaining 50"));
        assert!(budget.acquire(1_000).is_ok());
        let body = metrics.encode().expect("encode metrics");
        assert!(body.contains("octorill_anonymous_github_budget_remaining 49"));
    }

    #[test]
    fn anonymous_budget_refills_when_the_window_rolls_over() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(1);
        budget.observe(None, Some(2_000));
        assert!(budget.acquire(1_999).is_ok());
        let deferral = budget
            .acquire(1_999)
            .expect_err("the hour has not rolled over");
        assert_eq!(deferral.reset_at_unix, Some(2_000));
        // The reset timestamp is inclusive: GitHub refills at that second.
        assert!(budget.acquire(2_000).is_ok());
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn anonymous_budget_refills_an_hour_after_a_headerless_spend() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(1);
        assert!(budget.acquire(1_000).is_ok());
        assert!(budget.acquire(1_000).is_err());
        // No response ever named the reset instant: fall back to one window
        // after the last charge instead of wedging the budget forever.
        assert!(budget.acquire(1_000 + 3_599).is_err());
        assert!(budget.acquire(1_000 + 3_600).is_ok());
    }

    #[test]
    fn rate_limit_headers_lower_the_local_budget() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(50);
        assert!(budget.acquire(1_000).is_ok());
        // Another client on the same egress IP spent 48 of the allowance.
        budget.observe(Some(2), Some(5_000));
        assert_eq!(budget.remaining(), 2);
        assert!(budget.acquire(1_000).is_ok());
        assert!(budget.acquire(1_000).is_ok());
        assert!(budget.acquire(1_000).is_err());
    }

    #[test]
    fn a_later_reset_window_replaces_the_stale_count() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(50);
        budget.observe(Some(5), Some(5_000));
        assert_eq!(budget.remaining(), 5);
        // GitHub reports the next hour: the counter refilled, but never beyond
        // the local ceiling.
        budget.observe(Some(59), Some(8_600));
        assert_eq!(budget.remaining(), 50);
    }

    #[test]
    fn a_followed_redirect_is_charged_without_deferring() {
        let _lock = budget_publish_lock();
        let budget = AnonymousBudget::with_limit(2);
        assert!(budget.acquire(1_000).is_ok());
        budget.charge_redirect();
        assert_eq!(budget.remaining(), 0);
        // The hop was already on the wire: recording it must not overflow.
        budget.charge_redirect();
        assert_eq!(budget.remaining(), 0);
        assert!(budget.acquire(1_000).is_err());
    }

    #[test]
    fn rate_limit_headers_are_parsed_from_the_response() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(parse_rate_limit(&headers), (None, None));
        headers.insert("x-ratelimit-remaining", "7".parse().unwrap());
        headers.insert("x-ratelimit-reset", "1764000000".parse().unwrap());
        assert_eq!(parse_rate_limit(&headers), (Some(7), Some(1_764_000_000)));
        headers.insert("x-ratelimit-remaining", "not-a-number".parse().unwrap());
        assert_eq!(parse_rate_limit(&headers), (None, Some(1_764_000_000)));
    }

    #[test]
    fn candidate_query_matches_the_legacy_rule_set() {
        let source = include_str!("postgres_repo_release_fetch.rs");
        assert!(source.contains("public.user_repo_associations"));
        assert!(source.contains("public.starred_repos"));
        assert!(source.contains("private_owner_published"));
        assert!(source.contains("owned_repo_star_baselines"));
        assert!(source.contains("{user}.paused_at IS NULL"));
        assert!(source.contains("last_active_at DESC NULLS LAST"));
        assert!(source.contains("github_public"));
        assert!(source.contains("gc.auth_invalid_at IS NULL"));
        assert!(source.contains("IF_NONE_MATCH"));
        assert!(source.contains("bearer_auth"));
    }

    /// Production shapes for the release-read fixture. Every application
    /// timestamp is `text`, exactly as the 0015 import stores it; a fixture that
    /// declared `timestamptz` would hide the production-only cast behaviour.
    /// `user_release_visible_repos` is materialized as a table with the view's
    /// output columns because the subject here is the read predicate, not the
    /// view's own derivation.
    const RELEASE_SCHEMA: &str = r#"
        CREATE TABLE public.users (
            id text PRIMARY KEY,
            created_at text NOT NULL,
            updated_at text NOT NULL,
            is_disabled bigint NOT NULL DEFAULT 0,
            include_own_releases bigint NOT NULL DEFAULT 0,
            last_active_at text,
            paused_at text
        );
        CREATE TABLE public.github_connections (
            id text PRIMARY KEY,
            user_id text NOT NULL,
            github_user_id bigint NOT NULL UNIQUE,
            login text NOT NULL,
            access_token_ciphertext bytea NOT NULL,
            access_token_nonce bytea NOT NULL,
            scopes text NOT NULL,
            linked_at text NOT NULL,
            updated_at text NOT NULL,
            auth_invalid_at text,
            auth_error text
        );
        CREATE TABLE public.user_repo_associations (
            id text PRIMARY KEY,
            user_id text NOT NULL,
            repo_id bigint,
            repo_full_name text NOT NULL,
            repo_full_name_lower text NOT NULL,
            is_following bigint NOT NULL DEFAULT 0,
            updated_at text NOT NULL
        );
        CREATE TABLE public.starred_repos (
            id text PRIMARY KEY,
            user_id text NOT NULL,
            repo_id bigint NOT NULL,
            full_name text NOT NULL,
            updated_at text NOT NULL
        );
        CREATE TABLE public.owned_repo_star_baselines (
            id text PRIMARY KEY,
            user_id text NOT NULL,
            repo_id bigint NOT NULL,
            repo_full_name text NOT NULL
        );
        CREATE TABLE public.public_repo_release_usage (
            id text PRIMARY KEY,
            repo_id bigint,
            full_name_lower text NOT NULL,
            access_kind text NOT NULL DEFAULT 'github_public',
            published_by_user_id text,
            last_sync_status text NOT NULL DEFAULT 'pending',
            last_sync_error text,
            updated_at text NOT NULL
        );
        CREATE TABLE public.repo_release_sync_state (
            repo_id bigint PRIMARY KEY,
            etag text,
            last_modified text,
            last_success_at text,
            last_attempt_at text,
            last_not_modified_at text,
            last_error_text text,
            backoff_until text,
            updated_at text NOT NULL,
            last_page_count bigint NOT NULL DEFAULT 0,
            last_fetched_count bigint NOT NULL DEFAULT 0,
            last_inserted_count bigint NOT NULL DEFAULT 0,
            last_updated_count bigint NOT NULL DEFAULT 0,
            last_unchanged_count bigint NOT NULL DEFAULT 0,
            last_stopped_reason text
        );
        CREATE TABLE public.user_release_visible_repos (
            user_id text NOT NULL,
            repo_id bigint,
            full_name text NOT NULL,
            updated_at text NOT NULL
        );
    "#;

    async fn pg_pool(prefix: &str) -> anyhow::Result<(PgPool, PgPool, String)> {
        let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("{prefix}_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        sqlx::raw_sql(RELEASE_SCHEMA).execute(&pool).await?;
        Ok((admin, pool, database))
    }

    async fn drop_database(admin: PgPool, database: &str) {
        let _ = sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(&admin)
            .await;
        admin.close().await;
    }

    /// The environment variable is process-wide, so the PG tests that point it
    /// at their own stub serialize on this lock; the sync budget tests already
    /// prove no other test reads the GitHub base.
    fn github_base_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
            std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
        &LOCK
    }

    /// Point `OCTORILL_GITHUB_API_BASE` at one stub and restore it afterwards.
    struct GithubBaseGuard {
        previous: Option<String>,
    }

    impl GithubBaseGuard {
        fn point_at(base: &str) -> Self {
            let previous = std::env::var("OCTORILL_GITHUB_API_BASE").ok();
            // SAFETY: every writer holds `github_base_lock`; no other test reads
            // the variable while a stub is installed.
            unsafe { std::env::set_var("OCTORILL_GITHUB_API_BASE", base) };
            Self { previous }
        }
    }

    impl Drop for GithubBaseGuard {
        fn drop(&mut self) {
            // SAFETY: the guard is dropped while its test still holds the lock.
            unsafe {
                match self.previous.as_deref() {
                    Some(value) => std::env::set_var("OCTORILL_GITHUB_API_BASE", value),
                    None => std::env::remove_var("OCTORILL_GITHUB_API_BASE"),
                }
            }
        }
    }

    #[derive(Debug, Clone)]
    struct StubRequest {
        path: String,
        authorization: Option<String>,
    }

    /// One scripted GitHub answer per connection, recording what arrived.
    struct GithubStub {
        base: String,
        requests: Arc<StdMutex<Vec<StubRequest>>>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl GithubStub {
        async fn start(responses: Vec<(u16, &'static str)>) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind GitHub stub");
            let base = format!("http://{}", listener.local_addr().unwrap());
            let requests: Arc<StdMutex<Vec<StubRequest>>> = Arc::default();
            let log = Arc::clone(&requests);
            let handle = tokio::spawn(async move {
                let mut served = 0usize;
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buffer = [0u8; 8192];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buffer[..read]);
                    let mut lines = head.split("\r\n");
                    let path = lines
                        .next()
                        .and_then(|line| line.split(' ').nth(1))
                        .unwrap_or_default()
                        .to_owned();
                    let authorization = lines.find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_owned())
                    });
                    log.lock().unwrap().push(StubRequest {
                        path,
                        authorization,
                    });
                    let (status, body) = responses.get(served).copied().unwrap_or((500, "{}"));
                    served += 1;
                    let reason = match status {
                        200 => "200 OK",
                        401 => "401 Unauthorized",
                        404 => "404 Not Found",
                        _ => "500 Internal Server Error",
                    };
                    let response = format!(
                        "HTTP/1.1 {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            });
            Self {
                base,
                requests,
                handle,
            }
        }

        fn requests(&self) -> Vec<StubRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for GithubStub {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    /// 32 bytes of deterministic key material; the token ciphertext shape must
    /// match production or `decrypt_str` fails before the request is sent.
    fn fixture_key() -> EncryptionKey {
        EncryptionKey::from_base64("AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=")
            .expect("fixture encryption key")
    }

    fn fixture_http() -> Client {
        Client::builder()
            .no_proxy()
            .build()
            .expect("fixture client")
    }

    async fn insert_user(pool: &PgPool, id: &str, last_active_at: &str) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.users (id, created_at, updated_at, is_disabled, last_active_at)
             VALUES ($1, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', 0, $2)",
        )
        .bind(id)
        .bind(last_active_at)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn insert_connection(
        pool: &PgPool,
        id: &str,
        user_id: &str,
        github_user_id: i64,
        token: &str,
        auth_invalid_at: Option<&str>,
    ) -> anyhow::Result<()> {
        let encrypted = fixture_key().encrypt_str(token)?;
        sqlx::query(
            "INSERT INTO public.github_connections (
               id, user_id, github_user_id, login, access_token_ciphertext,
               access_token_nonce, scopes, linked_at, updated_at, auth_invalid_at, auth_error
             ) VALUES ($1, $2, $3, $1, $4, $5, 'repo', '2026-12-01T00:00:00Z',
                       '2026-12-01T00:00:00Z', $6, $7)",
        )
        .bind(id)
        .bind(user_id)
        .bind(github_user_id)
        .bind(encrypted.ciphertext)
        .bind(encrypted.nonce)
        .bind(auth_invalid_at)
        .bind(auth_invalid_at.map(|_| "sync repo releases: github returned 401"))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// A starred repository: `starred_repos` is also the public evidence.
    async fn insert_star(
        pool: &PgPool,
        user_id: &str,
        repo_id: i64,
        full_name: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.starred_repos (id, user_id, repo_id, full_name, updated_at)
             VALUES ($1, $2, $3, $4, '2026-12-01T00:00:00Z')",
        )
        .bind(format!("star-{user_id}-{repo_id}"))
        .bind(user_id)
        .bind(repo_id)
        .bind(full_name)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// A followed repository without a star row: visible, but no public evidence.
    async fn insert_follow(
        pool: &PgPool,
        user_id: &str,
        repo_id: i64,
        full_name: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.user_repo_associations (
               id, user_id, repo_id, repo_full_name, repo_full_name_lower, is_following, updated_at
             ) VALUES ($1, $2, $3, $4, $5, 1, '2026-12-01T00:00:00Z')",
        )
        .bind(format!("follow-{user_id}-{repo_id}"))
        .bind(user_id)
        .bind(repo_id)
        .bind(full_name)
        .bind(full_name.to_ascii_lowercase())
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn insert_visible(
        pool: &PgPool,
        user_id: &str,
        repo_id: i64,
        full_name: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.user_release_visible_repos (user_id, repo_id, full_name, updated_at)
             VALUES ($1, $2, $3, '2026-12-01T00:00:00Z')",
        )
        .bind(user_id)
        .bind(repo_id)
        .bind(full_name)
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn fetch_fixture_repo(
        pool: &PgPool,
        repo_id: i64,
        repo_full_name: &str,
        user_id: &str,
        budget: &AnonymousBudget,
    ) -> std::result::Result<ReleaseFetchOutcome, ReleaseFetchError> {
        fetch_releases(
            pool,
            &fixture_http(),
            &fixture_key(),
            &ReleaseFetchRequest {
                repo_id,
                repo_full_name,
                requested_by_user_id: user_id,
            },
            &ReleaseCredentialCache::default(),
            budget,
        )
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn refused_connection_is_not_nominated_as_a_candidate() -> anyhow::Result<()> {
        let (admin, pool, database) = pg_pool("release_candidate").await?;
        let result = async {
            insert_user(&pool, "dead-user", "2026-12-10T00:00:00Z").await?;
            insert_user(&pool, "live-user", "2026-12-11T00:00:00Z").await?;
            insert_connection(
                &pool,
                "dead-conn",
                "dead-user",
                1,
                "dead-token",
                Some("2026-12-14T04:23:00Z"),
            )
            .await?;
            insert_connection(&pool, "live-conn", "live-user", 2, "live-token", None).await?;
            insert_star(&pool, "dead-user", 98, "seed/starred").await?;
            insert_star(&pool, "live-user", 98, "seed/starred").await?;

            assert_eq!(
                load_candidate_user_ids(&pool, 98)
                    .await
                    .expect("candidate query"),
                vec!["live-user".to_owned()]
            );

            // Re-authorizing clears the marker: the user is nominated again on
            // the next query, keeping the activity ordering.
            sqlx::query(
                "UPDATE public.github_connections
                 SET auth_invalid_at = NULL, auth_error = NULL
                 WHERE id = 'dead-conn'",
            )
            .execute(&pool)
            .await?;
            assert_eq!(
                load_candidate_user_ids(&pool, 98)
                    .await
                    .expect("candidate query"),
                vec!["live-user".to_owned(), "dead-user".to_owned()]
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn a_refused_connection_is_not_tried_next_to_a_usable_one() -> anyhow::Result<()> {
        let _serial = github_base_lock().lock().await;
        let (admin, pool, database) = pg_pool("release_mixed_connections").await?;
        let result = async {
            insert_user(&pool, "user-a", "2026-12-10T00:00:00Z").await?;
            insert_connection(
                &pool,
                "dead-conn",
                "user-a",
                1,
                "dead-token",
                Some("2026-12-14T04:23:00Z"),
            )
            .await?;
            insert_connection(&pool, "live-conn", "user-a", 2, "live-token", None).await?;
            insert_star(&pool, "user-a", 98, "seed/starred").await?;

            let stub = GithubStub::start(vec![(200, "[]")]).await;
            let _base = GithubBaseGuard::point_at(stub.base.as_str());
            let budget = AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT);
            let outcome = fetch_fixture_repo(&pool, 98, "seed/starred", "user-a", &budget)
                .await
                .expect("the usable connection reads the repository");

            assert_eq!(outcome.via, FetchVia::User);
            assert_eq!(outcome.candidate_user_id.as_deref(), Some("user-a"));
            let requests = stub.requests();
            assert_eq!(
                requests.len(),
                1,
                "the refused connection must not be tried"
            );
            assert_eq!(
                requests[0].authorization.as_deref(),
                Some("Bearer live-token")
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn starred_only_repo_is_read_anonymously_and_clears_the_error() -> anyhow::Result<()> {
        let _serial = github_base_lock().lock().await;
        let (admin, pool, database) = pg_pool("release_public_fallback").await?;
        let result = async {
            insert_user(&pool, "dead-user", "2026-12-10T00:00:00Z").await?;
            insert_connection(
                &pool,
                "dead-conn",
                "dead-user",
                1,
                "dead-token",
                Some("2026-12-14T04:23:00Z"),
            )
            .await?;
            // Starred only: no association row, so the star is simultaneously
            // the visibility source and the public evidence.
            insert_star(&pool, "dead-user", 98, "seed/starred").await?;
            insert_visible(&pool, "dead-user", 98, "seed/starred").await?;
            sqlx::query(
                "INSERT INTO public.repo_release_sync_state (
                   repo_id, last_success_at, last_attempt_at, last_error_text, updated_at
                 ) VALUES (98, '2026-12-14T04:23:00Z', '2026-12-14T04:33:00Z',
                           'credentials_invalid: sync repo releases: github returned 401',
                           '2026-12-14T04:33:00Z')",
            )
            .execute(&pool)
            .await?;

            let stub = GithubStub::start(vec![(200, "[]")]).await;
            let _base = GithubBaseGuard::point_at(stub.base.as_str());
            let budget = AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT);
            let outcome = fetch_fixture_repo(&pool, 98, "seed/starred", "dead-user", &budget)
                .await
                .expect("a starred repository is read anonymously");

            assert_eq!(outcome.via, FetchVia::Public);
            assert_eq!(outcome.candidate_user_id, None);
            let requests = stub.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].authorization, None);
            assert_eq!(
                requests[0].path,
                "/repos/seed/starred/releases?per_page=50&page=1"
            );

            // The ledger success write is what clears the recorded error; the
            // fetch decision only reports the successful public read.
            crate::postgres_repo_sync_ledger::record_success(
                &pool,
                &crate::postgres_repo_sync_ledger::SyncLedgerSuccess {
                    repo_id: 98,
                    etag: outcome.fetch.etag.as_deref(),
                    last_modified: outcome.fetch.last_modified.as_deref(),
                    not_modified: outcome.fetch.not_modified,
                    pages_fetched: outcome.fetch.pages_fetched,
                    fetched_count: outcome.fetch.releases.len(),
                    inserted_count: 0,
                    updated_count: 0,
                    unchanged_count: 0,
                    stopped_reason: outcome.fetch.stopped_reason.as_str(),
                    now: "2026-12-17T10:00:00Z",
                },
            )
            .await?;
            let error_text: Option<String> = sqlx::query_scalar(
                "SELECT last_error_text FROM public.repo_release_sync_state WHERE repo_id = 98",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(error_text, None);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn a_repo_without_public_evidence_is_not_probed_anonymously() -> anyhow::Result<()> {
        let _serial = github_base_lock().lock().await;
        let (admin, pool, database) = pg_pool("release_no_evidence").await?;
        let result = async {
            insert_user(&pool, "user-a", "2026-12-10T00:00:00Z").await?;
            // Usable at nomination time: the read itself is what GitHub refuses.
            insert_connection(&pool, "conn-a", "user-a", 1, "token-a", None).await?;
            // Followed private repository: no star, usage row or baseline.
            insert_follow(&pool, "user-a", 11, "seed/private").await?;

            let stub = GithubStub::start(vec![(401, "{}")]).await;
            let _base = GithubBaseGuard::point_at(stub.base.as_str());
            let budget = AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT);
            let failure = failure_of(
                fetch_fixture_repo(&pool, 11, "seed/private", "user-a", &budget)
                    .await
                    .expect_err("the refused credential fails the read"),
            );
            assert_eq!(failure.reason_code, "credentials_invalid");
            assert_eq!(failure.status, Some(401));
            let requests = stub.requests();
            assert_eq!(requests.len(), 1, "a private repository must not be probed");
            assert_eq!(requests[0].authorization.as_deref(), Some("Bearer token-a"));

            // The refusal marked the only connection, so the next cycle has no
            // candidate at all: it must still refuse to probe anonymously.
            let failure = failure_of(
                fetch_fixture_repo(&pool, 11, "seed/private", "user-a", &budget)
                    .await
                    .expect_err("no candidate remains"),
            );
            assert_eq!(failure.reason_code, "credentials_missing");
            assert_eq!(stub.requests().len(), 1);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn a_refused_anonymous_read_keeps_the_credential_classification() -> anyhow::Result<()> {
        let _serial = github_base_lock().lock().await;
        let (admin, pool, database) = pg_pool("release_public_denied").await?;
        let result = async {
            insert_user(&pool, "user-a", "2026-12-10T00:00:00Z").await?;
            insert_connection(&pool, "conn-a", "user-a", 1, "token-a", None).await?;
            // Public evidence exists, but both the authenticated and the
            // anonymous reads are refused.
            insert_star(&pool, "user-a", 98, "seed/starred").await?;

            let stub = GithubStub::start(vec![(401, "{}"), (404, "{}")]).await;
            let _base = GithubBaseGuard::point_at(stub.base.as_str());
            let budget = AnonymousBudget::with_limit(ANONYMOUS_BUDGET_LIMIT);
            let failure = failure_of(
                fetch_fixture_repo(&pool, 98, "seed/starred", "user-a", &budget)
                    .await
                    .expect_err("both reads are refused"),
            );
            assert_eq!(failure.reason_code, "credentials_invalid");
            assert_eq!(failure.status, Some(401));
            assert!(failure.message.contains("github returned 401"));
            let requests = stub.requests();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].authorization.as_deref(), Some("Bearer token-a"));
            assert_eq!(requests[1].authorization, None);

            // The governance ledger must keep naming the real cause.
            crate::postgres_repo_sync_ledger::record_failure(
                &pool,
                98,
                failure.summary().as_str(),
                None,
                true,
                "2026-12-17T10:00:00Z",
            )
            .await?;
            let error_text: Option<String> = sqlx::query_scalar(
                "SELECT last_error_text FROM public.repo_release_sync_state WHERE repo_id = 98",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(error_text.as_deref(), Some(failure.summary().as_str()));
            assert!(
                error_text
                    .as_deref()
                    .is_some_and(|text| text.starts_with("credentials_invalid:"))
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn a_spent_anonymous_budget_defers_the_public_fallback() -> anyhow::Result<()> {
        let _serial = github_base_lock().lock().await;
        let (admin, pool, database) = pg_pool("release_budget_deferral").await?;
        let result = async {
            insert_user(&pool, "dead-user", "2026-12-10T00:00:00Z").await?;
            insert_connection(
                &pool,
                "dead-conn",
                "dead-user",
                1,
                "dead-token",
                Some("2026-12-14T04:23:00Z"),
            )
            .await?;
            insert_star(&pool, "dead-user", 98, "seed/starred").await?;
            let stub = GithubStub::start(vec![(200, "[]")]).await;
            let _base = GithubBaseGuard::point_at(stub.base.as_str());
            let budget = AnonymousBudget::with_limit(0);
            match fetch_fixture_repo(&pool, 98, "seed/starred", "dead-user", &budget).await {
                Err(ReleaseFetchError::Deferred(deferral)) => {
                    assert_eq!(deferral.remaining, 0);
                }
                Err(ReleaseFetchError::Failed(failure)) => {
                    panic!("a spent budget must defer, got {}", failure.summary())
                }
                Ok(_) => panic!("a spent budget must not send a request"),
            }
            assert!(stub.requests().is_empty());
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn account_sync_skips_unreadable_repos_and_heals_after_reauthorization()
    -> anyhow::Result<()> {
        let (admin, pool, database) = pg_pool("release_enqueue_skip").await?;
        let result = async {
            insert_user(&pool, "user-a", "2026-12-10T00:00:00Z").await?;
            insert_connection(
                &pool,
                "conn-a",
                "user-a",
                1,
                "token-a",
                Some("2026-12-14T04:23:00Z"),
            )
            .await?;
            // Followed private repository: the refused credential is the only
            // candidate and there is no public evidence, so no lane can read it.
            insert_follow(&pool, "user-a", 11, "seed/private").await?;
            insert_visible(&pool, "user-a", 11, "seed/private").await?;
            // Starred repository: public evidence keeps it in the account sync
            // even though the same credential is refused.
            insert_star(&pool, "user-a", 12, "seed/starred").await?;
            insert_visible(&pool, "user-a", 12, "seed/starred").await?;
            insert_star(&pool, "user-a", 13, "seed/older").await?;
            insert_visible(&pool, "user-a", 13, "seed/older").await?;
            // The list refreshes the stalest repository first, so a spent
            // anonymous budget cannot keep spending itself on the same head.
            for (repo_id, last_success_at) in [
                (12, "2026-12-17T09:00:00Z"),
                (13, "2026-12-01T00:00:00Z"),
            ] {
                sqlx::query(
                    "INSERT INTO public.repo_release_sync_state (
                       repo_id, last_success_at, updated_at
                     ) VALUES ($1, $2, $2)",
                )
                .bind(repo_id)
                .bind(last_success_at)
                .execute(&pool)
                .await?;
            }

            let repos = load_account_sync_repos(&pool, "user-a").await?;
            assert_eq!(
                repos.iter().map(|repo| repo.repo_id).collect::<Vec<_>>(),
                vec![13, 12],
                "a repository no lane can read must not be re-enqueued, and the oldest success goes first"
            );

            // Re-authorizing clears the marker; the next cycle picks the
            // repository up again without a restart.
            sqlx::query(
                "UPDATE public.github_connections
                 SET auth_invalid_at = NULL, auth_error = NULL
                 WHERE id = 'conn-a'",
            )
            .execute(&pool)
            .await?;
            let repos = load_account_sync_repos(&pool, "user-a").await?;
            assert_eq!(
                repos.iter().map(|repo| repo.repo_id).collect::<Vec<_>>(),
                vec![11, 13, 12],
                "a repository that never succeeded is the stalest"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_database(admin, &database).await;
        result
    }
}
