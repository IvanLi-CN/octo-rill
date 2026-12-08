//! PostgreSQL-native global content worker.
//!
//! The PostgreSQL runtime owns the authoritative content tables and this module
//! is their executor: it claims `content_work_items`, runs the shared pipeline
//! output contract and publishes the result projections.
//!
//! Scope of this module:
//! - claim one queued work item with a bounded lease (`FOR UPDATE SKIP LOCKED`),
//! - run the existing pipeline output contract (`build_prompt` +
//!   `validate_output`) through the routed provider client,
//! - persist attempt events, provider admissions and the LLM audit links,
//! - publish `content_result_projections` and `content_current_result_projections`,
//! - recover expired leases and expose a bounded producer for Release polishing,
//! - serve the `brief_polishing` pipeline, which polishes one whole daily-brief
//!   document under the same claim, lease, retry and audit machinery.
//!
//! This module also owns the **only** result-projection writer.
//!
//! Terminal-status ownership for one identity lives in exactly one place:
//!
//! * `content_work_items.status` is written by this worker
//!   (`claim_next`, `publish_ready`, `publish_failure`, recovery) and by
//!   admission when it must refuse to reopen a terminal identity;
//! * `translation_work_items` / `translation_requests` are the caller-facing
//!   smart-request adapter. A linked request only mirrors the work status
//!   ([`linked_work`] +
//!   [`sync_linked_request_status`]) and never decide a terminal state
//!   themselves.
//!
//! Reading polishing is admitted per audience: `smart_public` for public
//! readers and `smart_authorized` for authorized viewers, derived from the
//! published Release text alone (ADR 0022). A Release whose published text does
//! not state a change keeps only the established `smart` summary contract; a
//! public reader never falls back to that legacy variant.
//!
//! Brief polishing is not audience-scoped: one `brief_polishing` identity carries
//! the whole polished brief document, and the read path falls back to
//! deterministic content whenever that projection is not ready.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::{
    config::AiConfig,
    content_processing::{
        self, GLOBAL_MAX_TOKENS, GLOBAL_PROTOCOL_VERSION, RETRY_DELAYS_SECS, SourceSnapshot,
    },
    content_source_identity::ContentWorkIdentity,
    local_id,
    postgres_translate::{self, ContentProviderAdmission},
    translations::{self, TranslationRequestItemInput, TranslationSourceBlock},
};

const LEASE_OWNER: &str = "content-pg-1";
const LENGTH_RECOVERY_MAX_TOKENS: u32 = 6_000;
const RECOVERY_BATCH: i64 = 50;
const RETRY_EXPIRES_HOURS: i64 = 24;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const RECOVERY_INTERVAL: Duration = Duration::from_secs(15);
const WORKER_CONFIG_REFRESH: Duration = Duration::from_secs(10);
const CONTENT_WORKER_MAX_CONCURRENCY: usize = 32;
const TARGET_LANG: &str = "zh-CN";
/// Third global content pipeline: one polishing pass over a whole daily-brief
/// Markdown document. It shares this worker with Release polishing and only
/// differs in its source contract, so it is admitted and dispatched through the
/// same code paths.
pub(crate) const BRIEF_POLISH_PIPELINE: &str = "brief_polishing";
/// The single variant a brief document is polished under.
pub(crate) const BRIEF_POLISH_VARIANT: &str = "document";
/// The output slot a polished brief document is read back from.
pub(crate) const BRIEF_DOCUMENT_SLOT: &str = "document_markdown";
/// Every pipeline the shared polishing worker owns.
///
/// `claim_next`, `recover_expired_leases` and `unblock_reconfigured_work` all
/// build their predicate from this list, so a pipeline added here can never be
/// accepted by one site and forgotten by the others.
const POLISH_PIPELINES: [&str; 2] = ["polishing", BRIEF_POLISH_PIPELINE];
/// Upper bound on how many Releases one release sync may admit polishing work
/// for, so a cold repository cannot create an unbounded provider burst.
///
/// This bounds *Releases*, not work items. A Release that states a change is
/// admitted with its whole reading variant set, so counting inserted rows would
/// let ~12 Releases exhaust the budget and starve every later Release in the
/// batch of its reading variants. Such a truncated Release cannot catch up on a
/// later sync either: its existing variant row does not block the missing ones,
/// but every later sync applies the same cap again. See `admit_release_polish`
/// for the residual gap this leaves.
pub(crate) const POLISH_ADMISSION_CAP: usize = 25;

#[derive(Debug, Clone, sqlx::FromRow)]
struct ClaimedWork {
    id: String,
    canonical_resource_type: String,
    canonical_resource_id: String,
    pipeline: String,
    variant: String,
    target_lang: String,
    source_hash: String,
    protocol_version: String,
    source_snapshot_json: String,
    attempt_count: i32,
}

struct Claim {
    work: ClaimedWork,
    attempt_event_id: String,
    route_models: Vec<String>,
}

/// SQL predicate naming the work the shared polishing worker owns.
///
/// `claim_next`, `recover_expired_leases` and `unblock_reconfigured_work` all
/// build their predicate through this, so a pipeline added to
/// [`POLISH_PIPELINES`] can never be accepted by one site and forgotten by the
/// others, and none of them can pick up the single-summary Release variant
/// ADR 0030 retired. The admission batch is not the only way into the worker:
/// a row left queued, deferred or blocked before the deploy is claimable
/// until the retirement travels with the predicate.
///
/// `qualifier` is the alias the caller's query uses for `content_work_items`,
/// empty when the query leaves the table unqualified.
fn polish_work_predicate(qualifier: &str) -> String {
    let list = POLISH_PIPELINES
        .iter()
        .map(|pipeline| format!("'{pipeline}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{qualifier}pipeline IN ({list}) AND NOT ({qualifier}canonical_resource_type = 'release' AND {qualifier}variant = 'smart')"
    )
}

fn configuration_fingerprint(route_models: &[String]) -> String {
    crate::content_source_identity::sha256_hex(&format!(
        "{GLOBAL_PROTOCOL_VERSION}\nroute={}",
        serde_json::to_string(route_models).unwrap_or_default()
    ))
}

fn source_revision_json(raw_snapshot: &str) -> String {
    let snapshot = serde_json::from_str::<SourceSnapshot>(raw_snapshot).ok();
    let observed_at = snapshot
        .as_ref()
        .and_then(|snapshot| {
            snapshot
                .source_blocks
                .iter()
                .find(|block| block.slot == "source_observed_at")
        })
        .map(|block| block.text.clone());
    let tiebreak = snapshot
        .as_ref()
        .and_then(|snapshot| {
            snapshot
                .source_blocks
                .iter()
                .find(|block| block.slot == "source_revision_tiebreak")
        })
        .map(|block| block.text.clone());
    serde_json::to_string(&json!({
        "source_observed_at": observed_at,
        "source_revision_tiebreak": tiebreak,
    }))
    .unwrap_or_else(|_| "{}".to_owned())
}

/// Claim at most one queued work item.
///
/// The transaction locks the candidate row, records the attempt start with the
/// route snapshot the attempt is bound to, and only then makes it visible as
/// `running`.
async fn claim_next(pool: &PgPool, fallback_model: &str) -> Result<Option<Claim>> {
    let route = postgres_translate::attempt_route_for_runtime(pool, fallback_model)
        .await
        .map_err(|failure| anyhow::anyhow!("{}: {}", failure.class.as_str(), failure.message))?;
    // A claim increments `attempt_count` and, on a configuration failure, moves
    // the item to `blocked_config`. With every routed model in backoff the
    // attempt could not issue a provider request, so claiming would only spend
    // attempt budget to record a block the recovery sweep then has to undo.
    // Wait for a callable model instead.
    if route.callable.is_empty() {
        return Ok(None);
    }
    let route_models = route.models;
    if route_models.is_empty() {
        return Ok(None);
    }
    let fingerprint = configuration_fingerprint(&route_models);
    let route_snapshot_json = serde_json::to_string(&route_models)?;
    let configuration_snapshot_json = json!({
        "model_route": route_models.clone(),
        "protocol_version": GLOBAL_PROTOCOL_VERSION,
    })
    .to_string();

    let mut tx = pool.begin().await.context("begin content claim")?;
    let row = sqlx::query_as::<_, ClaimedWork>(&format!(
        r#"
        SELECT id, canonical_resource_type, canonical_resource_id, pipeline, variant,
               target_lang, source_hash, protocol_version, source_snapshot_json,
               attempt_count::integer AS attempt_count
        FROM public.content_work_items
        WHERE status IN ('queued', 'awaiting_session')
          AND {}
          AND evidence_status IN ('not_required', 'ready')
          AND (next_retry_at IS NULL OR next_retry_at::timestamptz <= now())
          -- The retry window bounds failure retries; waiting for a session is
          -- not a failure, so that branch is bounded by the slot gate instead.
          AND (
            (status = 'queued' AND (retry_expires_at IS NULL OR retry_expires_at::timestamptz > now()))
            OR (status = 'awaiting_session' AND {slot_gate})
          )
        ORDER BY priority DESC, created_at ASC
        FOR UPDATE SKIP LOCKED
        LIMIT 1
        "#,
        polish_work_predicate(""),
        slot_gate = crate::postgres_llm_sessions::slot_available_sql(),
    ))
    .fetch_optional(&mut *tx)
    .await
    .context("select queued content work")?;
    let Some(work) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    let attempt_count: i32 = sqlx::query_scalar(
        "UPDATE public.content_work_items SET status = 'running', attempt_count = attempt_count + 1, started_at = now(), lease_owner = $2, lease_expires_at = now() + interval '300 seconds', next_retry_at = NULL, retry_after_at = NULL, updated_at = now() WHERE id = $1 AND status IN ('queued', 'awaiting_session') RETURNING attempt_count::integer AS attempt_count",
    )
    .bind(&work.id)
    .bind(LEASE_OWNER)
    .fetch_one(&mut *tx)
    .await
    .context("mark content work running")?;
    for event_type in ["attempt_queued", "attempt_started"] {
        sqlx::query(
            "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, configuration_snapshot_json, route_snapshot_json, configuration_fingerprint, created_at) VALUES ($1, $2, $3, 'initial', $4, $5, $6, $7, now()) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
        )
        .bind(local_id::generate_local_id())
        .bind(&work.id)
        .bind(i64::from(attempt_count))
        .bind(event_type)
        .bind(&configuration_snapshot_json)
        .bind(&route_snapshot_json)
        .bind(&fingerprint)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("record content {event_type}"))?;
    }
    let attempt_event_id = sqlx::query_scalar::<_, String>(
        "SELECT id FROM public.content_attempt_events WHERE work_item_id = $1 AND attempt_no = $2 AND event_type = 'attempt_started'",
    )
    .bind(&work.id)
    .bind(i64::from(attempt_count))
    .fetch_one(&mut *tx)
    .await
    .context("load content attempt event")?;
    tx.commit().await.context("commit content claim")?;
    Ok(Some(Claim {
        work: ClaimedWork {
            attempt_count,
            ..work
        },
        attempt_event_id,
        route_models,
    }))
}

fn is_retryable(class: &str, attempt_count: i32) -> bool {
    if class == "output_contract_invalid"
        && i64::from(attempt_count) >= content_processing::OUTPUT_CONTRACT_MAX_ATTEMPTS
    {
        return false;
    }
    matches!(class, "empty_content" | "transient" | "rate_limited")
        || matches!(class, "output_contract_invalid" | "output_truncated")
}

fn remaining_route_models(route: &[String], attempted: &[String]) -> Vec<String> {
    route
        .iter()
        .filter(|model| !attempted.iter().any(|attempted| attempted == *model))
        .cloned()
        .collect()
}

fn next_retry_at(
    attempt_count: i32,
    retry_expires_at: Option<DateTime<Utc>>,
    class: &str,
) -> Option<DateTime<Utc>> {
    if !is_retryable(class, attempt_count) {
        return None;
    }
    let now = Utc::now();
    let expires_at = retry_expires_at.unwrap_or(now + chrono::Duration::hours(RETRY_EXPIRES_HOURS));
    let index = usize::try_from(attempt_count.saturating_sub(1))
        .unwrap_or(0)
        .min(RETRY_DELAYS_SECS.len() - 1);
    let candidate = now + chrono::Duration::seconds(RETRY_DELAYS_SECS[index]);
    (candidate < expires_at).then_some(candidate)
}

async fn read_retry_expires(pool: &PgPool, work_item_id: &str) -> Option<DateTime<Utc>> {
    sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT retry_expires_at::timestamptz FROM public.content_work_items WHERE id = $1",
    )
    .bind(work_item_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
}

/// One result-projection write for an identity that already passed its
/// pipeline output contract.
struct ProjectionWrite<'a> {
    identity_id: &'a str,
    canonical_resource_type: &'a str,
    canonical_resource_id: &'a str,
    pipeline: &'a str,
    variant: &'a str,
    target_lang: &'a str,
    protocol_version: &'a str,
    model_profile: &'a str,
    source_hash: &'a str,
    work_item_id: &'a str,
    payload_json: &'a str,
    published_at: DateTime<Utc>,
}

/// Register the canonical work identity a projection hangs off.
async fn ensure_identity_registered(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    identity: &ContentWorkIdentity,
    now: DateTime<Utc>,
) -> Result<String> {
    let identity_id = crate::content_source_identity::identity_id_for(identity)?;
    sqlx::query(
        "INSERT INTO public.content_work_identities (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) ON CONFLICT DO NOTHING",
    )
    .bind(&identity_id)
    .bind(&identity.canonical_resource_type)
    .bind(&identity.canonical_resource_id)
    .bind(&identity.pipeline)
    .bind(&identity.variant)
    .bind(&identity.target_lang)
    .bind(&identity.source_hash)
    .bind(&identity.protocol_version)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(identity_id)
}

/// Link a work item into an identity.
///
/// `content_current_result_projections` references the `(identity, work item)`
/// member pair, so the membership must exist before the current projection is
/// written — including for work items admitted before the global runtime.
async fn link_identity_member(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    work_item_id: &str,
    identity_id: &str,
    identity: &ContentWorkIdentity,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO public.content_work_identity_members (work_item_id, identity_id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, linked_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT DO NOTHING",
    )
    .bind(work_item_id)
    .bind(identity_id)
    .bind(&identity.canonical_resource_type)
    .bind(&identity.canonical_resource_id)
    .bind(&identity.pipeline)
    .bind(&identity.variant)
    .bind(&identity.target_lang)
    .bind(&identity.source_hash)
    .bind(&identity.protocol_version)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Write the result projection plus the identity's current projection.
///
/// Both statements are keyed by the canonical identity, so republishing one
/// identity updates the existing rows instead of appending duplicates.
async fn write_projection(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    write: ProjectionWrite<'_>,
) -> Result<()> {
    let projection_id: String = sqlx::query_scalar(
        "INSERT INTO public.content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, active_work_item_id, payload_json, published_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10, $11, $12, $12) ON CONFLICT (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash) DO UPDATE SET work_item_id = excluded.work_item_id, active_work_item_id = excluded.active_work_item_id, payload_json = excluded.payload_json, published_at = excluded.published_at, updated_at = excluded.updated_at RETURNING id",
    )
    .bind(local_id::generate_local_id())
    .bind(write.canonical_resource_type)
    .bind(write.canonical_resource_id)
    .bind(write.pipeline)
    .bind(write.variant)
    .bind(write.target_lang)
    .bind(write.protocol_version)
    .bind(write.model_profile)
    .bind(write.source_hash)
    .bind(write.work_item_id)
    .bind(write.payload_json)
    .bind(write.published_at)
    .fetch_one(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO public.content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ($1, $2, $2, $3, $4, $5, $5) ON CONFLICT (identity_id) DO UPDATE SET work_item_id = excluded.work_item_id, active_work_item_id = excluded.active_work_item_id, source_projection_id = excluded.source_projection_id, payload_json = excluded.payload_json, published_at = excluded.published_at, updated_at = excluded.updated_at",
    )
    .bind(write.identity_id)
    .bind(write.work_item_id)
    .bind(&projection_id)
    .bind(write.payload_json)
    .bind(write.published_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn publish_ready(
    pool: &PgPool,
    claim: &Claim,
    completions: &[postgres_translate::AuditedCompletion],
    output: &Value,
) -> Result<()> {
    let work = &claim.work;
    let now = Utc::now();
    let Some(completion) = completions.last() else {
        anyhow::bail!("ready content work has no completion");
    };
    let mut token_count = Some(0_i64);
    for completion in completions {
        match (completion.input_tokens, completion.output_tokens) {
            (Some(input), Some(output)) => {
                token_count =
                    token_count.map(|total| total.saturating_add(input).saturating_add(output));
            }
            _ => token_count = None,
        }
    }
    let mut tx = pool.begin().await.context("begin content publish")?;
    let owned = sqlx::query_scalar::<_, String>(
        "SELECT id FROM public.content_work_items WHERE id = $1 AND status = 'running' AND attempt_count = $2 AND lease_owner = $3 AND lease_expires_at::timestamptz > now() FOR UPDATE",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .bind(LEASE_OWNER)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        tx.rollback().await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, duration_ms, token_count, created_at) VALUES ($1, $2, $3, 'initial', 'attempt_completed', 'ready', 0, $4, $5, now()) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
    )
    .bind(local_id::generate_local_id())
    .bind(&work.id)
    .bind(i64::from(work.attempt_count))
    .bind(completion.duration_ms)
    .bind(token_count)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE public.content_work_items SET status = 'ready', finished_at = $2, lease_owner = NULL, lease_expires_at = NULL, next_retry_at = NULL, retry_after_at = NULL, updated_at = $2 WHERE id = $1",
    )
    .bind(&work.id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    for completion in completions {
        let provider_call_id = completion.provider_request_id.clone().unwrap_or_else(|| {
            format!(
                "llm-call:{}",
                completion.call_id.clone().unwrap_or_default()
            )
        });
        sqlx::query(
            "INSERT INTO public.content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, duration_ms, input_tokens, output_tokens, created_at) VALUES ($1, $2, $3, $4, 'succeeded', $5, $6, $7, $8) ON CONFLICT (attempt_event_id, provider_call_id) DO NOTHING",
        )
        .bind(
            completion
                .call_id
                .clone()
                .unwrap_or_else(local_id::generate_local_id),
        )
        .bind(&claim.attempt_event_id)
        .bind(&provider_call_id)
        .bind(&completion.model)
        .bind(completion.duration_ms)
        .bind(completion.input_tokens)
        .bind(completion.output_tokens)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    let identity = ContentWorkIdentity {
        canonical_resource_type: work.canonical_resource_type.clone(),
        canonical_resource_id: work.canonical_resource_id.clone(),
        pipeline: work.pipeline.clone(),
        variant: work.variant.clone(),
        target_lang: work.target_lang.clone(),
        source_hash: work.source_hash.clone(),
        protocol_version: work.protocol_version.clone(),
    };
    let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
    ensure_identity_registered(&mut tx, &identity, now).await?;
    link_identity_member(&mut tx, &work.id, &identity_id, &identity, now).await?;
    let payload_json = output.to_string();
    write_projection(
        &mut tx,
        ProjectionWrite {
            identity_id: &identity_id,
            canonical_resource_type: &work.canonical_resource_type,
            canonical_resource_id: &work.canonical_resource_id,
            pipeline: &work.pipeline,
            variant: &work.variant,
            target_lang: &work.target_lang,
            protocol_version: &work.protocol_version,
            model_profile: &completion.model,
            source_hash: &work.source_hash,
            work_item_id: &work.id,
            payload_json: &payload_json,
            published_at: now,
        },
    )
    .await?;
    tx.commit().await.context("commit content publish")?;
    info!(
        work_item_id = %work.id,
        pipeline = %work.pipeline,
        variant = %work.variant,
        model = %completion.model,
        "global content work published"
    );
    Ok(())
}

struct FailureOutcome {
    class: String,
    summary: Option<String>,
    /// Why the upstream refused, when the class alone cannot say. Recorded on the
    /// attempt event as `retry_disposition` so a later sweep can tell a quota
    /// block (wait for the allowance) from a credential block (wait for an
    /// operator), which share the configuration class and the same summary.
    disposition: Option<&'static str>,
}

async fn publish_failure(
    pool: &PgPool,
    claim: &Claim,
    failure: FailureOutcome,
    completions: &[postgres_translate::AuditedCompletion],
) -> Result<()> {
    let work = &claim.work;
    let now = Utc::now();
    let retry_expires = read_retry_expires(pool, &work.id)
        .await
        .unwrap_or(now + chrono::Duration::hours(RETRY_EXPIRES_HOURS));
    let next_retry = next_retry_at(work.attempt_count, Some(retry_expires), &failure.class);
    let blocked = failure.class == "configuration";
    let mut tx = pool.begin().await.context("begin content failure")?;
    let owned = sqlx::query_scalar::<_, String>(
        "SELECT id FROM public.content_work_items WHERE id = $1 AND status = 'running' AND attempt_count = $2 AND lease_owner = $3 AND lease_expires_at::timestamptz > now() FOR UPDATE",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .bind(LEASE_OWNER)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        tx.rollback().await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_disposition, retry_eligible, next_retry_at, created_at) VALUES ($1, $2, $3, 'initial', 'attempt_completed', 'failed', $4, $5, $6, $7, $8, $9, now()) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
    )
    .bind(local_id::generate_local_id())
    .bind(&work.id)
    .bind(i64::from(work.attempt_count))
    .bind(&failure.class)
    .bind(failure.summary.as_deref())
    .bind(&failure.class)
    .bind(failure.disposition)
    .bind(i64::from(next_retry.is_some()))
    .bind(next_retry)
    .execute(&mut *tx)
    .await?;
    for completion in completions {
        let provider_call_id = completion.provider_request_id.clone().unwrap_or_else(|| {
            format!(
                "llm-call:{}",
                completion.call_id.clone().unwrap_or_default()
            )
        });
        sqlx::query(
            "INSERT INTO public.content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, duration_ms, input_tokens, output_tokens, error_code, error_summary, created_at) VALUES ($1, $2, $3, $4, 'succeeded', $5, $6, $7, $8, $9, $10) ON CONFLICT (attempt_event_id, provider_call_id) DO NOTHING",
        )
        .bind(
            completion
                .call_id
                .clone()
                .unwrap_or_else(local_id::generate_local_id),
        )
        .bind(&claim.attempt_event_id)
        .bind(&provider_call_id)
        .bind(&completion.model)
        .bind(completion.duration_ms)
        .bind(completion.input_tokens)
        .bind(completion.output_tokens)
        .bind(&failure.class)
        .bind(failure.summary.as_deref())
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    // A retryable failure returns to `queued` with a future `next_retry_at`:
    // the claim filter already honours that timestamp, so the retry chain does
    // not depend on a second sweep and a lost sweep cannot strand the item.
    let status = if blocked {
        "blocked_config"
    } else if next_retry.is_some() {
        "queued"
    } else {
        "failed"
    };
    // A terminal failure keeps the documented manual-retry cooldown. Retryable
    // failures already carry their scheduled backoff in `next_retry_at`.
    let retry_after = if status == "failed" {
        Some(now + chrono::Duration::seconds(POLISH_RETRY_COOLDOWN_SECS))
    } else {
        next_retry
    };
    sqlx::query(
        "UPDATE public.content_work_items SET status = $2, failure_class = $3, next_retry_at = $4, retry_expires_at = COALESCE(retry_expires_at::timestamptz, $5), retry_after_at = $4, finished_at = $6, lease_owner = NULL, lease_expires_at = NULL, updated_at = $6 WHERE id = $1",
    )
    .bind(&work.id)
    .bind(status)
    .bind(&failure.class)
    .bind(retry_after)
    .bind(retry_expires)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await.context("commit content failure")?;
    warn!(
        work_item_id = %work.id,
        pipeline = %work.pipeline,
        failure_class = %failure.class,
        retry_scheduled = next_retry.is_some(),
        "global content work failed"
    );
    Ok(())
}

/// The attempt-scoped context of one content-stage provider call.
struct ContentStageCall<'a> {
    pool: &'a PgPool,
    http: &'a Client,
    ai_config: &'a AiConfig,
    work: &'a ClaimedWork,
    claim: &'a Claim,
    source_revision: &'a str,
    system: &'a str,
    user: &'a str,
    session_id: Option<&'a str>,
}

impl ContentStageCall<'_> {
    async fn run(
        &self,
        source: &str,
        max_tokens: u32,
        route: &[String],
        role: Option<&str>,
        call_ordinal_base: i64,
    ) -> Result<postgres_translate::AuditedCompletion, postgres_translate::CompletionFailure> {
        let admission = ContentProviderAdmission {
            pool: self.pool,
            work_item_id: &self.work.id,
            attempt_event_id: &self.claim.attempt_event_id,
            attempt_no: i64::from(self.work.attempt_count),
            lease_owner: LEASE_OWNER,
            source_hash: &self.work.source_hash,
            source_revision_json: self.source_revision,
            call_ordinal_base,
        };
        postgres_translate::complete_with_audit(
            self.pool,
            self.http,
            self.ai_config,
            postgres_translate::CompletionRequest {
                source,
                requested_by: None,
                parent_task: None,
                system: self.system,
                user: self.user,
                max_tokens,
                route_snapshot: Some(route),
                session_id: self.session_id,
                role,
            },
            Some(&admission),
        )
        .await
    }
}

/// Classify a provider failure for the work item.
///
/// A configuration verdict that arrives after the attempt already received a
/// provider answer is not a configuration block: the routed models ran out of
/// callable candidates mid-attempt. Parking the item as `blocked_config` would
/// strand work the retry ladder can still finish, so it is reported as the
/// contract failure it is. Genuine credential/quota verdicts and a first call
/// no model can serve stay parked.
fn provider_failure_outcome(
    failure: &postgres_translate::LlmFailure,
    provider_answered: bool,
) -> FailureOutcome {
    let route_exhausted = failure.class == crate::llm_contract::LlmFailureClass::Configuration
        && failure.disposition.is_none()
        && provider_answered;
    FailureOutcome {
        class: if route_exhausted {
            "output_contract_invalid".to_owned()
        } else {
            failure.class.as_str().to_owned()
        },
        summary: if route_exhausted {
            crate::translation_error::translation_error_summary(Some(
                "global content output did not satisfy its contract",
            ))
        } else {
            crate::translation_error::translation_error_summary(Some(&failure.message))
        },
        disposition: failure.disposition,
    }
}

/// The failure for a provider response the request budget cut short.
fn truncated_outcome() -> FailureOutcome {
    FailureOutcome {
        class: "output_truncated".to_owned(),
        summary: Some("global content output was truncated".to_owned()),
        disposition: None,
    }
}

/// Park a claimed work item until a model session can be granted.
///
/// The item releases its lease and waits as `awaiting_session`; `next_retry_at`
/// carries the backoff, which is the same gate the claim filter already applies.
async fn defer_for_session(pool: &PgPool, claim: &Claim) -> Result<()> {
    let now = Utc::now();
    let retry_at =
        now + chrono::Duration::seconds(crate::postgres_llm_sessions::SESSION_WAIT_BACKOFF_SECONDS);
    sqlx::query(
        // The park never issued a provider request, so it must not spend the
        // attempt budget the retry policy counts. The attempt discriminator
        // keeps a stalled worker from parking a row another worker reclaimed,
        // because a reclaim always increments `attempt_count`.
        "UPDATE public.content_work_items SET status = 'awaiting_session', attempt_count = attempt_count - 1, next_retry_at = $1, lease_owner = NULL, lease_expires_at = NULL, updated_at = $2 WHERE id = $3 AND status = 'running' AND lease_owner = $4 AND attempt_count = $5",
    )
    .bind(retry_at)
    .bind(now)
    .bind(&claim.work.id)
    .bind(LEASE_OWNER)
    .bind(claim.work.attempt_count)
    .execute(pool)
    .await
    .context("defer content work for a model session")?;
    Ok(())
}

/// Run one claimed work item end to end.
///
/// The item runs inside one model session, so every call it makes comes from
/// the model the session was granted. Work that cannot get a slot parks itself
/// instead of holding the worker, and the session is closed on every exit:
/// nothing else ever rewrites a running session row.
async fn execute(pool: &PgPool, http: &Client, ai_config: &AiConfig, claim: &Claim) -> Result<()> {
    let now = Utc::now();
    let candidates =
        postgres_translate::session_candidates_from(pool, &claim.route_models, now).await?;
    let owner = crate::postgres_llm_sessions::SessionOwner::work_item(
        &claim.work.id,
        i64::from(claim.work.attempt_count),
    );
    let Some(session) =
        crate::postgres_llm_sessions::acquire(pool, &candidates, owner, now).await?
    else {
        return defer_for_session(pool, claim).await;
    };
    let outcome = execute_claimed(pool, http, ai_config, claim, &session).await;
    if let Err(error) = crate::postgres_llm_sessions::finish(
        pool,
        &session.id,
        if outcome.is_ok() {
            "succeeded"
        } else {
            "failed"
        },
        Utc::now(),
    )
    .await
    {
        warn!(%error, session_id = %session.id, "closing the content session failed");
    }
    outcome
}

/// Run one claimed work item inside an already granted session.
async fn execute_claimed(
    pool: &PgPool,
    http: &Client,
    ai_config: &AiConfig,
    claim: &Claim,
    session: &crate::postgres_llm_sessions::SessionGrant,
) -> Result<()> {
    let work = &claim.work;
    // A malformed snapshot is a content failure, not an infrastructure error:
    // leaving the claim running would requeue the same poison row forever.
    let snapshot = match serde_json::from_str::<SourceSnapshot>(&work.source_snapshot_json) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return publish_failure(
                pool,
                claim,
                FailureOutcome {
                    // A malformed snapshot is deterministic: retrying it would
                    // only re-parse the same bytes.
                    class: "invalid_source_snapshot".to_owned(),
                    summary: Some(format!("invalid global source snapshot: {error}")),
                    disposition: None,
                },
                &[],
            )
            .await;
        }
    };
    let (system, user) = content_processing::build_prompt(&snapshot, &work.pipeline);
    let source_revision = source_revision_json(&work.source_snapshot_json);
    let mut completions = Vec::new();
    let mut attempted_models: Vec<String> = Vec::new();
    let mut attempted_contract_fallbacks = 0_usize;
    let mut call_ordinal_base = 0_i64;
    let mut route_snapshot = vec![session.model.clone()];
    let mut role: Option<&str> = None;

    loop {
        let source = format!(
            "content_processing.global.{}.stage.content_output.role.{}",
            work.pipeline,
            role.unwrap_or("primary")
        );
        let call = ContentStageCall {
            pool,
            http,
            ai_config,
            work,
            claim,
            source_revision: &source_revision,
            system: &system,
            user: &user,
            session_id: Some(session.id.as_str()),
        };
        let mut completion = match call
            .run(
                &source,
                GLOBAL_MAX_TOKENS,
                &route_snapshot,
                role,
                call_ordinal_base,
            )
            .await
        {
            Ok(completion) => completion,
            Err(postgres_translate::CompletionFailure::LeaseLost) => return Ok(()),
            Err(postgres_translate::CompletionFailure::Provider {
                failure,
                attempts_used,
            }) => {
                if !failure.is_length_truncated() {
                    return publish_failure(
                        pool,
                        claim,
                        provider_failure_outcome(&failure, !completions.is_empty()),
                        &completions,
                    )
                    .await;
                }
                // The provider stopped at the request budget before writing any
                // content (reasoning models spend it first): retry once at the
                // larger recovery budget instead of reporting an empty answer.
                // The failed walk already admitted `attempts_used` requests, so
                // the recovery continues this attempt's ordinal sequence.
                call_ordinal_base = call_ordinal_base.saturating_add(attempts_used);
                let recovery_source = format!(
                    "content_processing.global.{}.stage.content_output.role.length_recovery",
                    work.pipeline
                );
                let recovered = match call
                    .run(
                        &recovery_source,
                        LENGTH_RECOVERY_MAX_TOKENS,
                        &route_snapshot,
                        Some("length_recovery"),
                        call_ordinal_base,
                    )
                    .await
                {
                    Ok(recovered) => recovered,
                    Err(postgres_translate::CompletionFailure::LeaseLost) => return Ok(()),
                    Err(postgres_translate::CompletionFailure::Provider { failure, .. }) => {
                        // A recovery call that answered without content keeps its own
                        // verdict: only a budget truncation is `output_truncated`,
                        // everything else is classified like any other failure.
                        let outcome = if failure.is_length_truncated() {
                            truncated_outcome()
                        } else {
                            provider_failure_outcome(&failure, true)
                        };
                        return publish_failure(pool, claim, outcome, &completions).await;
                    }
                };
                if recovered.finish_reason.as_deref() == Some("length") {
                    completions.push(recovered);
                    return publish_failure(pool, claim, truncated_outcome(), &completions).await;
                }
                recovered
            }
        };
        call_ordinal_base = call_ordinal_base.saturating_add(completion.attempts_used);
        attempted_models.push(completion.model.clone());

        if completion.finish_reason.as_deref() == Some("length") {
            let recovery_model = completion.model.clone();
            completions.push(completion);
            let recovery_source = format!(
                "content_processing.global.{}.stage.content_output.role.length_recovery",
                work.pipeline
            );
            let recovery_route = [recovery_model];
            completion = match call
                .run(
                    &recovery_source,
                    LENGTH_RECOVERY_MAX_TOKENS,
                    &recovery_route,
                    Some("length_recovery"),
                    call_ordinal_base,
                )
                .await
            {
                Ok(completion) => completion,
                Err(postgres_translate::CompletionFailure::LeaseLost) => return Ok(()),
                Err(postgres_translate::CompletionFailure::Provider { failure, .. }) => {
                    // A recovery that answers with no content settles the
                    // truncation verdict itself, exactly like the empty-primary
                    // arm above; any other failure keeps its own classification.
                    //
                    // The primary's provider answer is already recorded in
                    // `completions` above, so a route-exhaustion verdict on this
                    // recovery is an output-contract failure, never a park.
                    let outcome = if failure.is_length_truncated() {
                        truncated_outcome()
                    } else {
                        provider_failure_outcome(&failure, true)
                    };
                    return publish_failure(pool, claim, outcome, &completions).await;
                }
            };
            call_ordinal_base = call_ordinal_base.saturating_add(completion.attempts_used);
            if completion.finish_reason.as_deref() == Some("length") {
                completions.push(completion);
                return publish_failure(pool, claim, truncated_outcome(), &completions).await;
            }
        }

        match content_processing::validate_output(
            &completion.content,
            &snapshot.target_slots,
            &snapshot.source_blocks,
        ) {
            Ok(output) => {
                completions.push(completion);
                return publish_ready(pool, claim, &completions, &output).await;
            }
            Err(error) => {
                completions.push(completion);
                if attempted_contract_fallbacks >= 2 {
                    return publish_failure(
                        pool,
                        claim,
                        FailureOutcome {
                            class: "output_contract_invalid".to_owned(),
                            summary: crate::translation_error::translation_error_summary(Some(
                                &error.to_string(),
                            )),
                            disposition: None,
                        },
                        &completions,
                    )
                    .await;
                }
                let remaining = remaining_route_models(&claim.route_models, &attempted_models);
                if remaining.is_empty() {
                    return publish_failure(
                        pool,
                        claim,
                        FailureOutcome {
                            class: "output_contract_invalid".to_owned(),
                            summary: crate::translation_error::translation_error_summary(Some(
                                &error.to_string(),
                            )),
                            disposition: None,
                        },
                        &completions,
                    )
                    .await;
                }
                // The session fixes the model: a contract fallback re-runs the
                // same model at the larger recovery budget instead of
                // switching, so every call in the session stays attributable.
                route_snapshot = vec![session.model.clone()];
                role = Some("fallback");
                attempted_contract_fallbacks += 1;
            }
        }
    }
}

/// Requeue work whose worker lease expired without a terminal attempt.
///
/// Only a state that could still run is ended. A `ready` summary keeps its
/// published projection and a `failed` one keeps its failure class and finish
/// time, because ADR 0030 keeps every terminal row as an untouched audit fact.
///
/// A retired Release summary left `running` by the deploy is ended here rather
/// than requeued: [`polish_work_predicate`] keeps every claim site off it, so
/// recovery would only stamp attempts on work nobody may execute.
pub(crate) async fn retire_legacy_release_smart_work(pool: &PgPool) -> Result<u64> {
    let retired = sqlx::query(
        "UPDATE public.content_work_items SET status = 'superseded', failure_class = NULL, next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE canonical_resource_type = 'release' AND pipeline = 'polishing' AND variant = 'smart' AND status IN ('queued', 'running', 'blocked_config', 'deferred_provider')",
    )
    .execute(pool)
    .await
    .context("retire the legacy release summary variant")?
    .rows_affected();
    Ok(retired)
}

pub(crate) async fn recover_expired_leases(pool: &PgPool) -> Result<u64> {
    let rows = sqlx::query_as::<_, (String, i32)>(&format!(
        "UPDATE public.content_work_items SET status = CASE WHEN retry_expires_at IS NOT NULL AND retry_expires_at::timestamptz <= now() THEN 'failed' ELSE 'queued' END, lease_owner = NULL, lease_expires_at = NULL, next_retry_at = CASE WHEN retry_expires_at IS NOT NULL AND retry_expires_at::timestamptz <= now() THEN NULL ELSE now() + interval '60 seconds' END, retry_expires_at = COALESCE(retry_expires_at::timestamptz, now() + interval '24 hours'), retry_after_at = now() + interval '60 seconds', updated_at = now() WHERE id IN (SELECT id FROM public.content_work_items WHERE status = 'running' AND {} AND lease_expires_at IS NOT NULL AND lease_expires_at::timestamptz <= now() ORDER BY lease_expires_at::timestamptz LIMIT $1 FOR UPDATE SKIP LOCKED) RETURNING id, attempt_count::integer AS attempt_count",
        polish_work_predicate(""),
    ))
        .bind(RECOVERY_BATCH)
        .fetch_all(pool)
        .await
        .context("recover expired content leases")?;
    for (id, attempt_count) in &rows {
        sqlx::query(
            "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, next_retry_at, created_at) VALUES ($1, $2, $3, 'automatic_recovery', 'attempt_completed', 'failed', 'runtime_lease_expired', 'worker lease expired', 'runtime_lease_expired', 1, now() + interval '60 seconds', now()) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
        )
        .bind(local_id::generate_local_id())
        .bind(id)
        .bind(i64::from(*attempt_count))
        .execute(pool)
        .await
        .context("record expired content lease")?;
    }
    if !rows.is_empty() {
        info!(
            recovered = rows.len(),
            "requeued expired content work leases"
        );
    }
    Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
}

/// Requeue configuration-blocked work once an attempt could make progress.
///
/// `blocked_config` is terminal for the claim filter and counts as active work
/// for producers, so without this sweep a repaired configuration would never
/// resume the work it blocked.
///
/// The question the sweep must answer is "can this row get anywhere now?", not
/// "did the persisted route change?". A credential park or cooldown lives only
/// in `llm_model_health`; it removes every callable model while leaving the
/// persisted route — and therefore its fingerprint — untouched, so a
/// fingerprint comparison can never observe a park clearing. That is why work
/// blocked during a provider outage stayed blocked after the outage ended, even
/// after an operator cleared every `cooldown_until`: the stored fingerprint
/// already equalled the live route, so `configuration_fingerprint <> $1` matched
/// nothing and the blocked rows stayed stranded until they were requeued by hand.
///
/// The gate is therefore the callable set from [`AttemptRoute`], the same view
/// the claim and execution paths use: while every routed model is backing off
/// nothing is requeued, and as soon as one can be called the blocked rows are
/// released.
///
/// A non-empty callable set is necessary but not sufficient. Only a 401/403
/// parks a model; a 400-class rejection leaves every candidate in place, so a
/// bare callable gate would requeue such a row on every 15-second tick and spend
/// an attempt and a provider call each time, without bound. The two cases are
/// distinguishable from facts already recorded: an attempt blocked by an
/// unreadable route never reached a provider, because `complete_with_audit`
/// returns before writing any admission when it has no candidate, whereas an
/// attempt the provider rejected has an admission row for that exact attempt.
///
/// So a row is released when its blocking attempt never reached a provider (the
/// "nothing was callable" block a park produces), or when the persisted route
/// changed since admission and a model can now be called.
///
/// One more case reached production: an attempt that already received a provider
/// answer, then could not call another candidate while the contract fallbacks ran
/// out. That is a contract failure, not a configuration block, but it was recorded
/// as `configuration` with an admission row, so neither earlier arm released it.
/// Such a row is released too: the blocking attempt recorded a successful provider
/// call, so no upstream verdict is waiting for an operator.
pub(crate) async fn unblock_reconfigured_work(pool: &PgPool, fallback_model: &str) -> Result<u64> {
    let Ok(route) = postgres_translate::attempt_route_for_runtime(pool, fallback_model).await
    else {
        return Ok(0);
    };
    if route.callable.is_empty() {
        return Ok(0);
    }
    let fingerprint = configuration_fingerprint(&route.models);
    let rows = sqlx::query_as::<_, (String, i32)>(&format!(
        r#"
        UPDATE public.content_work_items
        SET status = 'queued', failure_class = NULL, next_retry_at = NULL,
            retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL,
            lease_owner = NULL, lease_expires_at = NULL, updated_at = now()
        WHERE id IN (
            SELECT blocked.id
            FROM public.content_work_items blocked
            WHERE blocked.status = 'blocked_config'
              AND {}
              AND (
                  blocked.configuration_fingerprint <> $1
                  OR NOT EXISTS (
                      SELECT 1
                      FROM public.content_attempt_provider_admissions admission
                      WHERE admission.work_item_id = blocked.id
                        AND admission.attempt_no = blocked.attempt_count::bigint
                  )
                  OR (
                      -- A credential or quota verdict is an operator problem:
                      -- those rows keep waiting for a configuration update.
                      NOT EXISTS (
                          SELECT 1
                          FROM public.content_attempt_events completed
                          WHERE completed.work_item_id = blocked.id
                            AND completed.attempt_no = blocked.attempt_count
                            AND completed.event_type = 'attempt_completed'
                            AND completed.retry_disposition IS NOT NULL
                      )
                      AND EXISTS (
                          SELECT 1
                          FROM public.content_attempt_llm_calls call
                          JOIN public.content_attempt_events started
                            ON started.id = call.attempt_event_id
                          WHERE started.work_item_id = blocked.id
                            AND started.attempt_no = blocked.attempt_count
                            AND started.event_type = 'attempt_started'
                            AND call.status = 'succeeded'
                      )
                  )
              )
            ORDER BY blocked.updated_at
            LIMIT $2
            FOR UPDATE SKIP LOCKED
        )
        RETURNING id, attempt_count::integer AS attempt_count
        "#,
        polish_work_predicate("blocked."),
    ))
    .bind(&fingerprint)
    .bind(RECOVERY_BATCH)
    .fetch_all(pool)
    .await
    .context("unblock reconfigured content work")?;
    for (id, attempt_count) in &rows {
        sqlx::query(
            "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, created_at) VALUES ($1, $2, $3, 'automatic_recovery', 'attempt_queued', 'queued', 1, now()) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
        )
        .bind(local_id::generate_local_id())
        .bind(id)
        .bind(i64::from(*attempt_count) + 1)
        .execute(pool)
        .await
        .context("record unblocked content work")?;
    }
    if !rows.is_empty() {
        info!(unblocked = rows.len(), "resumed reconfigured content work");
    }
    Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
}

fn clamp_worker_concurrency(general: Option<i64>, llm: Option<i64>) -> usize {
    let default = crate::translation_runtime::DEFAULT_TRANSLATION_GENERAL_WORKER_CONCURRENCY;
    let general = general
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(default);
    let llm = llm
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(general);
    general.min(llm).clamp(1, CONTENT_WORKER_MAX_CONCURRENCY)
}

async fn load_worker_concurrency(pool: &PgPool) -> usize {
    match sqlx::query_as::<_, (i64, i64)>(
        "SELECT translation_general_worker_concurrency::bigint, llm_max_concurrency::bigint FROM public.admin_runtime_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    {
        Ok(Some((general, llm))) => clamp_worker_concurrency(Some(general), Some(llm)),
        Ok(None) => clamp_worker_concurrency(None, None),
        Err(error) => {
            warn!(%error, "content worker concurrency read failed");
            clamp_worker_concurrency(None, None)
        }
    }
}

async fn run_recovery_loop(pool: PgPool, ai_config: AiConfig, mut shutdown: watch::Receiver<bool>) {
    let mut recovery = tokio::time::interval(RECOVERY_INTERVAL);
    recovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
            }
            _ = recovery.tick() => {
                if let Err(error) = recover_expired_leases(&pool).await {
                    warn!(%error, "content worker lease recovery failed");
                }
                // A worker that died mid-attempt leaves its session running;
                // only this sweep returns the slot to the model's pool.
                if let Err(error) =
                    crate::postgres_llm_sessions::recover_stale(&pool, Utc::now()).await
                {
                    warn!(%error, "abandoned content session recovery failed");
                }
                if let Err(error) = retire_legacy_release_smart_work(&pool).await {
                    warn!(%error, "content worker legacy variant retirement failed");
                }
                if let Err(error) =
                    unblock_reconfigured_work(&pool, ai_config.model.as_str()).await
                {
                    warn!(%error, "content worker configuration recovery failed");
                }
            }
        }
    }
}

async fn run_worker_loop(
    pool: PgPool,
    http: Client,
    ai_config: AiConfig,
    mut shutdown: watch::Receiver<bool>,
    mut stop: watch::Receiver<bool>,
    worker_index: usize,
) {
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
            }
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(POLL_INTERVAL) => {
                match claim_next(&pool, ai_config.model.as_str()).await {
                    Ok(Some(claim)) => {
                        let execution = crate::metrics::observe_worker(
                            "content",
                            "attempt",
                            execute(&pool, &http, &ai_config, &claim),
                        )
                        .await;
                        if let Err(error) = execution {
                            warn!(
                                %error,
                                work_item_id = %claim.work.id,
                                worker = worker_index,
                                "content worker execution failed"
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(error) => warn!(%error, worker = worker_index, "content worker claim failed"),
                }
            }
        }
    }
}

/// Owns worker scaling. Recovery is a single shared task so adding workers
/// does not multiply lease or configuration scans.
async fn run_supervisor(
    pool: PgPool,
    http: Client,
    ai_config: AiConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let recovery = tokio::spawn(run_recovery_loop(
        pool.clone(),
        ai_config.clone(),
        shutdown.clone(),
    ));
    let mut workers: Vec<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> = Vec::new();
    let mut retiring: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut desired = load_worker_concurrency(&pool).await;
    let mut refresh = tokio::time::interval(WORKER_CONFIG_REFRESH);
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        retiring.retain(|handle| !handle.is_finished());
        let mut index = 0;
        while index < workers.len() {
            if workers[index].1.is_finished() {
                let (_, handle) = workers.remove(index);
                let _ = handle.await;
            } else {
                index += 1;
            }
        }
        while workers.len() < desired {
            let (stop_tx, stop_rx) = watch::channel(false);
            let index = workers.len();
            let handle = tokio::spawn(run_worker_loop(
                pool.clone(),
                http.clone(),
                ai_config.clone(),
                shutdown.clone(),
                stop_rx,
                index,
            ));
            workers.push((stop_tx, handle));
        }
        while workers.len() > desired {
            if let Some((stop, handle)) = workers.pop() {
                let _ = stop.send(true);
                retiring.push(handle);
            }
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = refresh.tick() => {
                desired = load_worker_concurrency(&pool).await;
            }
        }
    }

    for (stop, handle) in workers {
        let _ = stop.send(true);
        retiring.push(handle);
    }
    for handle in retiring {
        let _ = handle.await;
    }
    let _ = recovery.await;
}

/// Start the PostgreSQL content worker supervisors for this process.
pub(crate) fn spawn(
    pool: PgPool,
    http: Client,
    ai: Option<AiConfig>,
    shutdown: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let ai = ai?;
    Some(tokio::spawn(run_supervisor(pool, http, ai, shutdown)))
}

/// Source blocks shared by every polishing variant of one Release.
///
/// The blocks are the published Release text only: `metadata`, `title`,
/// `body_markdown` come from `repo_releases`, and the revision blocks carry the
/// identity tiebreak. No block can carry compare evidence.
fn release_polish_source_blocks(
    repo_identity: &str,
    tag_name: &str,
    title: &str,
    body: &str,
    observed_at: Option<&str>,
    tiebreak: &str,
) -> Vec<TranslationSourceBlock> {
    let mut source_blocks = vec![
        TranslationSourceBlock {
            slot: "metadata".to_owned(),
            text: format!("{repo_identity}\n{}", tag_name.trim()),
        },
        TranslationSourceBlock {
            slot: "title".to_owned(),
            text: title.to_owned(),
        },
    ];
    if !body.is_empty() {
        source_blocks.push(TranslationSourceBlock {
            slot: "body_markdown".to_owned(),
            text: body.to_owned(),
        });
    }
    if let Some(observed_at) = observed_at.filter(|value| !value.trim().is_empty()) {
        source_blocks.insert(
            0,
            TranslationSourceBlock {
                slot: "source_revision_tiebreak".to_owned(),
                text: tiebreak.to_owned(),
            },
        );
        source_blocks.insert(
            0,
            TranslationSourceBlock {
                slot: "source_observed_at".to_owned(),
                text: observed_at.to_owned(),
            },
        );
    }
    source_blocks
}

/// Published-Release-text evidence named to the reading contract.
///
/// `validate_output` requires `reading_evidence_json` to declare readable
/// evidence. Only the published title/body is named here: this producer never
/// collects compare evidence, so nothing private can reach either audience
/// (ADR 0022).
fn published_release_text_evidence(
    release_id: i64,
) -> Vec<crate::translation_types::ReleaseReadingEvidence> {
    vec![crate::translation_types::ReleaseReadingEvidence {
        kind: "release_text".to_owned(),
        reference: release_id.to_string(),
        scope: Some("published title/body; compare evidence not used".to_owned()),
    }]
}

/// One polishing request item for one variant of a Release.
fn release_polish_item(
    release_id: i64,
    variant: &str,
    source_blocks: &[TranslationSourceBlock],
) -> TranslationRequestItemInput {
    let mut source_blocks = source_blocks.to_vec();
    let mut target_slots = vec!["title_zh".to_owned(), "summary_md".to_owned()];
    if variant != "smart" {
        // Reading variants answer with the structured `reading` slot; the output
        // contract derives title_zh/summary_md from it.
        target_slots.push("reading".to_owned());
        source_blocks.push(TranslationSourceBlock {
            slot: "reading_contract".to_owned(),
            text: "human_changes_direct; machine_materials_collapsible; no_source_section; no_version_repetition; no_author_attribution".to_owned(),
        });
        source_blocks.push(TranslationSourceBlock {
            slot: "reading_evidence_json".to_owned(),
            text: serde_json::to_string(&published_release_text_evidence(release_id))
                .unwrap_or_else(|_| "[]".to_owned()),
        });
        source_blocks.push(TranslationSourceBlock {
            slot: "reading_compare".to_owned(),
            text: "Published Release title/body is the only evidence; no code compare was used."
                .to_owned(),
        });
    }
    TranslationRequestItemInput {
        producer_ref: "sync.releases.polish".to_owned(),
        kind: "release_smart".to_owned(),
        variant: variant.to_owned(),
        entity_id: release_id.to_string(),
        target_lang: TARGET_LANG.to_owned(),
        max_wait_ms: 0,
        source_blocks,
        target_slots,
    }
}

/// Whether the published Release text already states a change a reader can see.
///
/// This gates the audience reading variants. They are built from the published
/// title/body alone, so a Release that publishes only its version, a changelog
/// link or machine metadata would be answered with `insufficient` although no
/// compare evidence was ever checked — the exact confusion the release-reading
/// evidence rules forbid. Such a Release keeps only the `smart` summary contract
/// until the compare-evidence producer exists.
///
/// This is intentionally stricter than `api::release_body_has_actionable_content`
/// and does not reuse it: that gate decides whether compare evidence should be
/// fetched and already counts a template shell like `See full changelog below.`
/// as actionable. Reading admission needs the stronger fact that the published
/// text alone grounds a change statement, because a variant admitted here can
/// never fall back to compare evidence.
pub(crate) fn published_release_states_a_change(title: &str, body: &str) -> bool {
    const LOW_VALUE_PREFIXES: [&str; 15] = [
        "http://",
        "https://",
        "完整变更日志",
        "full changelog",
        "see full changelog",
        "查看 commits",
        "view commits",
        "更新内容",
        "主要更新",
        "release notes",
        "what's changed",
        "release-identity:",
        "source-sha:",
        "commit:",
        "sha:",
    ];
    let title = title.trim();
    if title.is_empty() {
        return false;
    }
    let lower_title = title.to_ascii_lowercase();
    let normalized_title = lower_title.trim_start_matches('v').to_owned();
    let version_only = normalized_title
        .strip_prefix("release ")
        .or_else(|| normalized_title.strip_prefix("version "))
        .unwrap_or(&normalized_title)
        .trim_matches(|ch: char| matches!(ch, ':' | '：' | '-' | '_' | '(' | ')' | '[' | ']'))
        .trim_start_matches('v');
    let title_is_version_only = semver::Version::parse(version_only).is_ok();
    if !title_is_version_only
        && title.chars().count() >= 8
        && !LOW_VALUE_PREFIXES
            .iter()
            .any(|prefix| lower_title.starts_with(prefix))
    {
        // The title itself states the change; a body is not required.
        return true;
    }
    for raw_line in body.replace("\r\n", "\n").lines() {
        let line = raw_line
            .trim()
            .trim_start_matches(['-', '*', '>', '#'])
            .trim();
        if line.chars().count() < 8 {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if LOW_VALUE_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            continue;
        }
        let normalized = lower
            .strip_prefix("release ")
            .or_else(|| lower.strip_prefix("version "))
            .unwrap_or(&lower)
            .trim()
            .trim_start_matches('v');
        if semver::Version::parse(normalized).is_ok() || normalized == normalized_title {
            continue;
        }
        return true;
    }
    false
}

/// Admit one polishing variant of one Release.
///
/// Returns 1 when a work item was created and 0 when an equivalent projection
/// or an active work item already covers the variant.
#[derive(Clone, Copy)]
struct ReleaseRevision<'a> {
    observed_at: Option<&'a str>,
    tiebreak: &'a str,
}

/// Which existing work may suppress an admission.
///
/// The scope decides which active rows suppress a new insert: the backfill
/// sweep suppresses on any active row for the variant, while sync and on-demand
/// resolve suppress only an active row for the exact current source version and
/// supersede older source versions before returning.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveScope {
    Variant,
    SourceHash,
}

struct ReleaseAdmission<'a> {
    revision: ReleaseRevision<'a>,
    fingerprint: &'a str,
    token_estimate: i64,
    active_scope: ActiveScope,
}

async fn admit_polish_variant(
    pool: &PgPool,
    release_id: i64,
    variant: &str,
    item: &TranslationRequestItemInput,
    admission: ReleaseAdmission<'_>,
) -> Result<usize> {
    let mut tx = pool.begin().await?;
    let inserted =
        admit_polish_variant_in_tx(&mut tx, release_id, variant, item, admission).await?;
    tx.commit().await?;
    Ok(inserted)
}

async fn admit_polish_variant_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    release_id: i64,
    variant: &str,
    item: &TranslationRequestItemInput,
    admission: ReleaseAdmission<'_>,
) -> Result<usize> {
    let source_hash = crate::content_source_identity::source_hash_for_item(item);
    let identity = ContentWorkIdentity {
        canonical_resource_type: "release".to_owned(),
        canonical_resource_id: release_id.to_string(),
        pipeline: "polishing".to_owned(),
        variant: variant.to_owned(),
        target_lang: TARGET_LANG.to_owned(),
        source_hash: source_hash.clone(),
        protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
    };
    let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
    // ADR 0015: admitting the current source retires the same variant's older
    // work even when the current identity already has a projection. Otherwise
    // an edit that is reverted (A→B→A) leaves B runnable and publishable after
    // A is current again. This runs before both early returns. The backfill
    // sweep keeps its variant scope and does not supersede.
    if admission.active_scope == ActiveScope::SourceHash {
        sqlx::query(
            "UPDATE public.content_work_items SET status = 'superseded', failure_class = NULL, next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND source_hash <> $5 AND status NOT IN ('cancelled', 'superseded')",
        )
        .bind(release_id.to_string())
        .bind(variant)
        .bind(TARGET_LANG)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(&source_hash)
        .execute(&mut **tx)
        .await?;
    }
    let has_projection: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.content_current_result_projections WHERE identity_id = $1)",
    )
    .bind(&identity_id)
    .fetch_one(&mut **tx)
    .await?;
    if has_projection {
        return Ok(0);
    }
    let already_active: bool = match admission.active_scope {
        ActiveScope::Variant => sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND status IN ('queued', 'running', 'ready', 'deferred_provider', 'blocked_config'))",
        )
        .bind(release_id.to_string())
        .bind(variant)
        .bind(TARGET_LANG)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .fetch_one(&mut **tx)
        .await?,
        ActiveScope::SourceHash => sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND source_hash = $5 AND status IN ('queued', 'running', 'ready', 'deferred_provider', 'blocked_config'))",
        )
        .bind(release_id.to_string())
        .bind(variant)
        .bind(TARGET_LANG)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(&source_hash)
        .fetch_one(&mut **tx)
        .await?,
    };
    if already_active {
        return Ok(0);
    }
    let snapshot = serde_json::to_string(&json!({
        "source_blocks": item.source_blocks,
        "target_slots": item.target_slots,
        "source_revision": {
            "source_observed_at": admission.revision.observed_at,
            "source_revision_tiebreak": admission.revision.tiebreak,
        },
        "evidence_snapshot_id": Value::Null,
        "evidence_status": "not_required",
    }))?;
    let inserted = sqlx::query(
        // `cache_hit` stays out of the insert: the migrated schema declares it
        // boolean, the imported one bigint, and both default to a falsy value,
        // so only the column default is portable.
        "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ($1, 'release', $2, 'polishing', $3, $4, $5, $6, 'postgres-default', $7, $8, 'queued', 0, $9, 0, 'not_required', now(), now()) ON CONFLICT (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile) DO NOTHING",
    )
    .bind(local_id::generate_local_id())
    .bind(release_id.to_string())
    .bind(variant)
    .bind(TARGET_LANG)
    .bind(&source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&snapshot)
    .bind(admission.fingerprint)
    .bind(admission.token_estimate)
    .execute(&mut **tx)
    .await
    .context("admit release polishing work")?;
    if inserted.rows_affected() == 0 {
        // A terminal row for the same source hash cannot be re-admitted, and
        // the unique conflict is the only signal. Surface it instead of letting
        // the release look silently polished.
        let terminal: Option<String> = sqlx::query_scalar(
            "SELECT status FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND source_hash = $5 AND model_profile = 'postgres-default' LIMIT 1",
        )
        .bind(release_id.to_string())
        .bind(variant)
        .bind(TARGET_LANG)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(&source_hash)
        .fetch_optional(&mut **tx)
        .await?;
        if terminal.as_deref() == Some("superseded") {
            // The same content became current again after an edit/revert. No
            // active row for this exact identity exists (checked above), so
            // reopening it cannot retire a newer version.
            let reopened = sqlx::query(
                "UPDATE public.content_work_items SET status = 'queued', failure_class = NULL, next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND source_hash = $5 AND model_profile = 'postgres-default' AND status = 'superseded'",
            )
            .bind(release_id.to_string())
            .bind(variant)
            .bind(TARGET_LANG)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&source_hash)
            .execute(&mut **tx)
            .await?;
            if reopened.rows_affected() > 0 {
                return Ok(1);
            }
        }
        if matches!(terminal.as_deref(), Some("failed" | "cancelled")) {
            tracing::debug!(
                release_id = %release_id,
                variant,
                status = terminal.as_deref().unwrap_or_default(),
                "release polishing work stayed terminal; not re-admitted"
            );
        }
    }
    Ok(usize::try_from(inserted.rows_affected()).unwrap_or(0))
}

/// Server-derived source one Release polishing request is built from.
///
/// Both the sync admission sweep and an on-demand feed-card request derive the
/// same source blocks and identity from this row, so a projection admitted by
/// either path is readable by the same feed lookup.
struct ReleasePolishSource {
    base_blocks: Vec<TranslationSourceBlock>,
    observed_at: Option<String>,
    tiebreak: String,
    token_estimate: i64,
    actionable: bool,
}

async fn load_release_polish_source<'e, E>(
    executor: E,
    release_id: i64,
) -> Result<Option<ReleasePolishSource>>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let Some(row) = sqlx::query(
        "SELECT repo_id, html_url, tag_name, name, body, updated_at, detected_at FROM public.repo_releases WHERE release_id = $1 FOR SHARE",
    )
    .bind(release_id)
    .fetch_optional(executor)
    .await?
    else {
        return Ok(None);
    };
    release_polish_source_from_row(&row)
}

fn release_polish_source_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<Option<ReleasePolishSource>> {
    let repo_id: i64 = row.try_get("repo_id")?;
    let html_url: String = row.try_get("html_url")?;
    let tag_name: String = row.try_get("tag_name")?;
    let name: Option<String> = row.try_get("name")?;
    let body: Option<String> = row.try_get("body")?;
    let updated_at: Option<String> = row.try_get("updated_at").ok().flatten();
    let detected_at: Option<String> = row.try_get("detected_at").ok().flatten();
    let body = body
        .map(|value| value.replace("\r\n", "\n"))
        .map(|value| value.trim().to_owned())
        .unwrap_or_default();
    let title = name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| tag_name.trim().to_owned());
    if title.is_empty() && body.is_empty() {
        return Ok(None);
    }
    let repo_identity = crate::postgres_content_overlay::release_repo_identity(&html_url, repo_id);
    let observed_at = crate::content_source_identity::authoritative_release_revision(
        updated_at.as_deref().unwrap_or_default(),
        detected_at.as_deref(),
    )
    .map(str::to_owned);
    let tiebreak = crate::content_source_identity::release_source_revision_content_tiebreak(&[
        html_url.as_str(),
        tag_name.as_str(),
        title.as_str(),
        body.as_str(),
    ]);
    let base_blocks = release_polish_source_blocks(
        &repo_identity,
        tag_name.as_str(),
        title.as_str(),
        body.as_str(),
        observed_at.as_deref(),
        tiebreak.as_str(),
    );
    let token_estimate =
        i64::try_from(body.chars().count() + title.chars().count()).unwrap_or(i64::MAX);
    let actionable = published_release_states_a_change(title.as_str(), body.as_str());
    Ok(Some(ReleasePolishSource {
        base_blocks,
        observed_at,
        tiebreak,
        token_estimate,
        actionable,
    }))
}

/// Canonical source hash for one Release polishing variant.
///
/// Returns `None` when the Release has no readable text or its published text
/// cannot ground an audience reading.
pub(crate) async fn release_smart_source_hash(
    pool: &PgPool,
    release_id: i64,
    variant: &str,
) -> Result<Option<String>> {
    let Some(source) = load_release_polish_source(pool, release_id).await? else {
        return Ok(None);
    };
    if variant != "smart" && !source.actionable {
        return Ok(None);
    }
    let item = release_polish_item(release_id, variant, &source.base_blocks);
    Ok(Some(crate::content_source_identity::source_hash_for_item(
        &item,
    )))
}

/// Load the canonical source hashes for one resolve batch in a single query.
pub(crate) async fn load_release_smart_requests(
    pool: &PgPool,
    specs: &[(i64, String)],
) -> Result<HashMap<(i64, String), String>> {
    if specs.is_empty() {
        return Ok(HashMap::new());
    }
    let release_ids: Vec<i64> = specs
        .iter()
        .map(|(id, _)| *id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let rows = sqlx::query(
        "SELECT release_id, repo_id, html_url, tag_name, name, body, updated_at, detected_at FROM public.repo_releases WHERE release_id = ANY($1)",
    )
    .bind(&release_ids)
    .fetch_all(pool)
    .await?;
    let mut sources = HashMap::new();
    for row in rows {
        let release_id: i64 = row.try_get("release_id")?;
        if let Some(source) = release_polish_source_from_row(&row)? {
            sources.insert(release_id, source);
        }
    }
    let mut hashes = HashMap::new();
    for (release_id, variant) in specs {
        let Some(source) = sources.get(release_id) else {
            continue;
        };
        if variant != "smart" && !source.actionable {
            continue;
        }
        let item = release_polish_item(*release_id, variant, &source.base_blocks);
        let source_hash = crate::content_source_identity::source_hash_for_item(&item);
        hashes.insert((*release_id, variant.clone()), source_hash);
    }
    Ok(hashes)
}

/// Admit the current source version for one Release polishing variant.
///
/// The sync sweep admits a Release's whole variant set; an on-demand request
/// names exactly one reading audience. The source and identity are rebuilt
/// inside the admission transaction, so a caller whose snapshot went stale can
/// never supersede a newer source version. Returns the hash actually admitted.
pub(crate) async fn admit_release_smart_request(
    pool: &PgPool,
    release_id: i64,
    variant: &str,
    fallback_model: &str,
) -> Result<Option<String>> {
    let route_models = postgres_translate::route_models_for_runtime(pool, fallback_model).await?;
    if route_models.is_empty() {
        return Ok(None);
    }
    let fingerprint = configuration_fingerprint(&route_models);
    let mut tx = pool.begin().await?;
    let Some(source) = load_release_polish_source(&mut *tx, release_id).await? else {
        tx.rollback().await?;
        return Ok(None);
    };
    if variant != "smart" && !source.actionable {
        tx.rollback().await?;
        return Ok(None);
    }
    let item = release_polish_item(release_id, variant, &source.base_blocks);
    let source_hash = crate::content_source_identity::source_hash_for_item(&item);
    admit_polish_variant_in_tx(
        &mut tx,
        release_id,
        variant,
        &item,
        ReleaseAdmission {
            revision: ReleaseRevision {
                observed_at: source.observed_at.as_deref(),
                tiebreak: source.tiebreak.as_str(),
            },
            fingerprint: &fingerprint,
            token_estimate: source.token_estimate,
            active_scope: ActiveScope::SourceHash,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Some(source_hash))
}

/// Admit one on-demand announcement polishing request as global content work.
///
/// The legacy translation worker owns release detail/summary and notification
/// targets only; `announcement_smart` belongs to the polishing pipeline, so a
/// feed card request must become a `content_work_items` row like its Release
/// counterpart. The caller builds `item` from the server-side announcement
/// source, so this identity is the same one the feed read path hashes.
pub(crate) async fn admit_announcement_smart_work(
    pool: &PgPool,
    item: &TranslationRequestItemInput,
    fallback_model: &str,
) -> Result<bool> {
    let route_models = postgres_translate::route_models_for_runtime(pool, fallback_model).await?;
    if route_models.is_empty() {
        return Ok(false);
    }
    let fingerprint = configuration_fingerprint(&route_models);
    let source_hash = crate::content_source_identity::source_hash_for_item(item);
    let identity = ContentWorkIdentity {
        canonical_resource_type: "announcement".to_owned(),
        canonical_resource_id: item.entity_id.clone(),
        pipeline: "polishing".to_owned(),
        variant: item.variant.clone(),
        target_lang: item.target_lang.clone(),
        source_hash: source_hash.clone(),
        protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
    };
    let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
    let mut tx = pool.begin().await?;
    let has_projection: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.content_current_result_projections WHERE identity_id = $1)",
    )
    .bind(&identity_id)
    .fetch_one(&mut *tx)
    .await?;
    if has_projection {
        tx.commit().await?;
        return Ok(true);
    }
    let already_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.content_work_items WHERE canonical_resource_type = 'announcement' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = $2 AND target_lang = $3 AND protocol_version = $4 AND source_hash = $5 AND status IN ('queued', 'running', 'ready', 'deferred_provider', 'blocked_config'))",
    )
    .bind(item.entity_id.as_str())
    .bind(item.variant.as_str())
    .bind(item.target_lang.as_str())
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&source_hash)
    .fetch_one(&mut *tx)
    .await?;
    if already_active {
        tx.commit().await?;
        return Ok(true);
    }
    // Announcement readers look up projections by exact identity hash, so two
    // source versions coexist without overwriting each other. Superseding here
    // would let a stale caller retire the current version; extra old work is
    // harmless, a wrongly retired current version is not.
    let snapshot = serde_json::to_string(&json!({
        "source_blocks": item.source_blocks,
        "target_slots": item.target_slots,
        "source_revision": {},
        "evidence_snapshot_id": Value::Null,
        "evidence_status": "not_required",
    }))?;
    let token_estimate = i64::try_from(
        item.source_blocks
            .iter()
            .map(|block| block.text.chars().count())
            .sum::<usize>(),
    )
    .unwrap_or(i64::MAX);
    let work_item_id = local_id::generate_local_id();
    let inserted = sqlx::query(
        "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ($1, 'announcement', $2, 'polishing', $3, $4, $5, $6, 'postgres-default', $7, $8, 'queued', 0, $9, 0, 'not_required', now(), now()) ON CONFLICT (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile) DO NOTHING",
    )
    .bind(&work_item_id)
    .bind(item.entity_id.as_str())
    .bind(item.variant.as_str())
    .bind(item.target_lang.as_str())
    .bind(&source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&snapshot)
    .bind(&fingerprint)
    .bind(token_estimate)
    .execute(&mut *tx)
    .await
    .context("admit announcement polishing work")?;
    if inserted.rows_affected() > 0 {
        // Register the identity at admission so the caller's next poll reads the
        // queued work status instead of admitting the same request again.
        let registered_identity_id =
            ensure_identity_registered(&mut tx, &identity, Utc::now()).await?;
        link_identity_member(
            &mut tx,
            &work_item_id,
            &registered_identity_id,
            &identity,
            Utc::now(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Brief polishing

/// Source item of one whole daily-brief document.
///
/// `body_markdown` carries the entire document, so its hash moves whenever any
/// part of the brief changes, while the `metadata` block keeps two different
/// briefs with identical bodies apart.
fn brief_polish_item(brief_id: &str, markdown: &str) -> TranslationRequestItemInput {
    TranslationRequestItemInput {
        producer_ref: "sync.briefs.polish".to_owned(),
        kind: "brief_document".to_owned(),
        variant: BRIEF_POLISH_VARIANT.to_owned(),
        entity_id: brief_id.to_owned(),
        target_lang: TARGET_LANG.to_owned(),
        max_wait_ms: 0,
        source_blocks: vec![
            TranslationSourceBlock {
                slot: "metadata".to_owned(),
                text: brief_id.to_owned(),
            },
            TranslationSourceBlock {
                slot: "body_markdown".to_owned(),
                text: markdown.to_owned(),
            },
        ],
        target_slots: vec![BRIEF_DOCUMENT_SLOT.to_owned()],
    }
}

/// Canonical source hash of one brief document's polishing identity.
///
/// Stable for identical input. The caller keeps the returned hash and reads the
/// projection back through [`read_brief_polish_document`], so both sides must
/// derive the identity from this one function.
pub(crate) fn brief_polish_source_hash(brief_id: &str, markdown: &str) -> String {
    crate::content_source_identity::source_hash_for_item(&brief_polish_item(brief_id, markdown))
}

/// Admit one whole-document brief polishing request as global content work.
///
/// Returns the admitted source hash, or `None` when no model route is
/// configured. A brief has exactly one variant, so the identity is fixed by the
/// document itself; an admission of a hash that is already active or already
/// projected inserts nothing, and a terminal row for the same hash is never
/// reopened.
pub(crate) async fn admit_brief_polish_request(
    pool: &sqlx::PgPool,
    brief_id: &str,
    markdown: &str,
    fallback_model: &str,
) -> Result<Option<String>> {
    let route_models = postgres_translate::route_models_for_runtime(pool, fallback_model).await?;
    if route_models.is_empty() {
        return Ok(None);
    }
    let fingerprint = configuration_fingerprint(&route_models);
    let source_hash = brief_polish_source_hash(brief_id, markdown);
    let item = brief_polish_item(brief_id, markdown);
    let identity = ContentWorkIdentity {
        canonical_resource_type: "brief".to_owned(),
        canonical_resource_id: brief_id.to_owned(),
        pipeline: BRIEF_POLISH_PIPELINE.to_owned(),
        variant: BRIEF_POLISH_VARIANT.to_owned(),
        target_lang: TARGET_LANG.to_owned(),
        source_hash: source_hash.clone(),
        protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
    };
    let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
    let mut tx = pool.begin().await?;
    let has_projection: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.content_current_result_projections WHERE identity_id = $1)",
    )
    .bind(&identity_id)
    .fetch_one(&mut *tx)
    .await?;
    if has_projection {
        tx.commit().await?;
        return Ok(Some(source_hash));
    }
    let already_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.content_work_items WHERE canonical_resource_type = 'brief' AND canonical_resource_id = $1 AND pipeline = $2 AND variant = $3 AND target_lang = $4 AND protocol_version = $5 AND source_hash = $6 AND status IN ('queued', 'running', 'ready', 'deferred_provider', 'blocked_config'))",
    )
    .bind(brief_id)
    .bind(BRIEF_POLISH_PIPELINE)
    .bind(BRIEF_POLISH_VARIANT)
    .bind(TARGET_LANG)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&source_hash)
    .fetch_one(&mut *tx)
    .await?;
    if already_active {
        tx.commit().await?;
        return Ok(Some(source_hash));
    }
    // Readers look the document up by exact identity hash, so two source
    // versions may coexist without overwriting each other. Superseding here
    // would let a stale caller retire the current version; extra old work is
    // harmless, a wrongly retired current version is not.
    let snapshot = serde_json::to_string(&json!({
        "source_blocks": item.source_blocks,
        "target_slots": item.target_slots,
        "source_revision": {},
        "evidence_snapshot_id": Value::Null,
        "evidence_status": "not_required",
    }))?;
    let token_estimate = i64::try_from(
        item.source_blocks
            .iter()
            .map(|block| block.text.chars().count())
            .sum::<usize>(),
    )
    .unwrap_or(i64::MAX);
    let work_item_id = local_id::generate_local_id();
    let inserted = sqlx::query(
        "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ($1, 'brief', $2, $3, $4, $5, $6, $7, 'postgres-default', $8, $9, 'queued', 0, $10, 0, 'not_required', now(), now()) ON CONFLICT (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile) DO NOTHING",
    )
    .bind(&work_item_id)
    .bind(brief_id)
    .bind(BRIEF_POLISH_PIPELINE)
    .bind(BRIEF_POLISH_VARIANT)
    .bind(TARGET_LANG)
    .bind(&source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&snapshot)
    .bind(&fingerprint)
    .bind(token_estimate)
    .execute(&mut *tx)
    .await
    .context("admit brief polishing work")?;
    if inserted.rows_affected() > 0 {
        // Register the identity with the admitted work so the next read finds
        // the queued row instead of admitting the same document again.
        let registered_identity_id =
            ensure_identity_registered(&mut tx, &identity, Utc::now()).await?;
        link_identity_member(
            &mut tx,
            &work_item_id,
            &registered_identity_id,
            &identity,
            Utc::now(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Some(source_hash))
}

/// Read the polished Markdown document of one exact brief identity.
///
/// `None` covers every state without a readable document: no work at all, and
/// work that is only queued, running, deferred, failed or configuration-blocked.
/// The caller then falls back to the deterministic brief. The pre-identity
/// projection shape is read the same way
/// [`crate::postgres_content_overlay::read_polishing_state`] reads one.
pub(crate) async fn read_brief_polish_document(
    pool: &sqlx::PgPool,
    brief_id: &str,
    source_hash: &str,
) -> Result<Option<String>> {
    let overlay = crate::postgres_content_overlay::OverlayState::load(pool).await;
    let raw = if overlay.identity_upgrade_complete() {
        let key = ContentWorkIdentity {
            canonical_resource_type: "brief".to_owned(),
            canonical_resource_id: brief_id.to_owned(),
            pipeline: BRIEF_POLISH_PIPELINE.to_owned(),
            variant: BRIEF_POLISH_VARIANT.to_owned(),
            target_lang: TARGET_LANG.to_owned(),
            source_hash: source_hash.to_owned(),
            protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
        };
        let identity_id = crate::content_source_identity::identity_id_for(&key)?;
        sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM public.content_current_result_projections WHERE identity_id = $1",
        )
        .bind(&identity_id)
        .fetch_optional(pool)
        .await?
    } else {
        sqlx::query_scalar::<_, String>(
            r#"
            SELECT payload_json
            FROM public.content_result_projections
            WHERE canonical_resource_type = 'brief'
              AND canonical_resource_id = $1
              AND pipeline = $2
              AND variant = $3
              AND target_lang = $4
              AND protocol_version = $5
              AND source_hash = $6
            ORDER BY updated_at DESC, id DESC
            LIMIT 1
            "#,
        )
        .bind(brief_id)
        .bind(BRIEF_POLISH_PIPELINE)
        .bind(BRIEF_POLISH_VARIANT)
        .bind(TARGET_LANG)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(source_hash)
        .fetch_optional(pool)
        .await?
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    let payload = serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
    Ok(payload
        .get(BRIEF_DOCUMENT_SLOT)
        .and_then(Value::as_str)
        .map(str::to_owned))
}

/// Five-minute cooldown shared with the SQLite manual-retry contract.
const POLISH_RETRY_COOLDOWN_SECS: i64 = 5 * 60;

/// Requeue one terminal failed polishing item for an explicit caller retry.
///
/// `retry_on_error` is the caller's manual retry signal. Only the exact failed
/// identity is reopened; `superseded`/`cancelled` stay strict terminals per
/// ADR 0015. A terminal failure observes the five-minute cooldown stamped by
/// `complete_content_failure`; the reset clears it so the next claim looks like
/// a normal retry and the worker owns the new attempt.
pub(crate) async fn retry_polishing_work(
    pool: &PgPool,
    canonical_resource_type: &str,
    canonical_resource_id: &str,
    variant: &str,
    source_hash: &str,
) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let work_item_id = sqlx::query_scalar::<_, String>(
        "SELECT id FROM public.content_work_items WHERE canonical_resource_type = $1 AND canonical_resource_id = $2 AND pipeline = 'polishing' AND variant = $3 AND target_lang = $4 AND protocol_version = $5 AND source_hash = $6 AND status = 'failed' AND (retry_after_at IS NULL OR retry_after_at::timestamptz <= now()) ORDER BY created_at DESC, id DESC LIMIT 1 FOR UPDATE",
    )
    .bind(canonical_resource_type)
    .bind(canonical_resource_id)
    .bind(variant)
    .bind(TARGET_LANG)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(source_hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(work_item_id) = work_item_id else {
        tx.commit().await?;
        return Ok(false);
    };
    sqlx::query(
        "UPDATE public.content_work_items SET status = 'queued', failure_class = NULL, next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE id = $1 AND status = 'failed'",
    )
    .bind(&work_item_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Admit Release polishing work that the stored Release source can satisfy.
///
/// Every Release keeps the established `smart` summary contract. When the
/// published Release text already states a change, the audience reading
/// variants are admitted beside it:
///
/// - `smart_public` for public readers,
/// - `smart_authorized` for authorized viewers.
///
/// Both are built from the published title/body only, so no work item here can
/// depend on private compare evidence (ADR 0022). A Release whose published
/// text does not state a change is not admitted as a reading variant: its
/// reading would need compare evidence this producer does not collect, and a
/// public projection must never fall back to the legacy `smart` row.
///
/// # Return value and cap
///
/// Returns the number of work items inserted, which is what the caller logs; an
/// already-satisfied variant contributes zero. The cap is not applied to that
/// number: at most [`POLISH_ADMISSION_CAP`] Releases are *considered* per call
/// and each considered Release gets its whole variant set, so the return value
/// can reach `3 * POLISH_ADMISSION_CAP`.
///
/// # Residual gap
///
/// `release_ids` is a single sync's newly inserted Releases, already ordered
/// newest-first per repository and concatenated by ascending `repo_id`. A call
/// considers only the first [`POLISH_ADMISSION_CAP`] entries, so on a large sync
/// the remaining Releases are dropped for this call and nothing retries them:
/// there is no queue and no background backfill. Dropped Releases therefore keep
/// only whatever an earlier sync gave them — typically `smart` without the
/// reading variants — and the next sync re-applies the same cap in the same
/// order, so they stay truncated indefinitely. Closing that needs a resumable
/// producer, which this function deliberately is not.
pub(crate) async fn admit_release_polish(
    pool: &PgPool,
    release_ids: &[i64],
    fallback_model: &str,
    supersede_older_sources: bool,
) -> Result<usize> {
    if release_ids.is_empty() {
        return Ok(0);
    }
    let route_models = postgres_translate::route_models_for_runtime(pool, fallback_model).await?;
    if route_models.is_empty() {
        return Ok(0);
    }
    let fingerprint = configuration_fingerprint(&route_models);
    // `admitted` counts inserted work items and is what the caller logs; the cap
    // below bounds `considered` Releases so one Release's variant set is never
    // split. A Release whose variants all conflict still consumes its slot: the
    // cap protects the provider burst, not the insert count, and every Release
    // past the cap would otherwise be re-examined on every sync.
    let mut admitted = 0usize;
    let mut considered = 0usize;
    for release_id in release_ids {
        if considered >= POLISH_ADMISSION_CAP {
            break;
        }
        let Some(source) = load_release_polish_source(pool, *release_id).await? else {
            continue;
        };
        // The reading variants are the whole contract: one work item per reading
        // audience for a source that states a change, and none for a source that
        // does not.
        let mut variants: Vec<&str> = Vec::new();
        if source.actionable {
            variants.push(translations::RELEASE_READING_PUBLIC_VARIANT);
            variants.push(translations::RELEASE_READING_AUTHORIZED_VARIANT);
        } else {
            // A source that stopped stating a change may no longer publish
            // reading variants; retire any audience work admitted earlier.
            sqlx::query(
                "UPDATE public.content_work_items SET status = 'superseded', failure_class = NULL, next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, finished_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant IN ('smart_public', 'smart_authorized') AND status NOT IN ('cancelled', 'superseded')",
            )
            .bind(release_id.to_string())
            .execute(pool)
            .await?;
        }
        considered += 1;
        let revision = ReleaseRevision {
            observed_at: source.observed_at.as_deref(),
            tiebreak: source.tiebreak.as_str(),
        };
        for variant in variants {
            let item = release_polish_item(*release_id, variant, &source.base_blocks);
            admitted += admit_polish_variant(
                pool,
                *release_id,
                variant,
                &item,
                ReleaseAdmission {
                    revision,
                    fingerprint: &fingerprint,
                    token_estimate: source.token_estimate,
                    active_scope: if supersede_older_sources {
                        ActiveScope::SourceHash
                    } else {
                        ActiveScope::Variant
                    },
                },
            )
            .await?;
        }
    }
    if admitted > 0 {
        info!(admitted, "global content polishing work admitted");
    }
    Ok(admitted)
}

/// Global work behind one caller-facing request row.
///
/// The link, not the request row, is authoritative: when a request is linked to
/// global work, its terminal status is `content_work_items.status`. `None` means
/// the row has no link (every kind this slice does not route), so the caller
/// keeps reading the row itself.
pub(crate) async fn linked_work(
    pool: &PgPool,
    request_id: &str,
    user_id: &str,
) -> Option<(String, String)> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT l.work_item_id, w.status FROM public.content_request_links l JOIN public.content_work_items w ON w.id = l.work_item_id WHERE l.request_id = $1 AND l.requester_id = $2 LIMIT 1",
    )
    .bind(request_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Mirror a terminal global status onto the requester's request row.
///
/// Only the global worker decides the terminal status; this propagates it to the
/// view so admin reads and legacy consumers observe the same fact. It never
/// writes a status the work item does not have, and never writes result text —
/// that stays a projection read.
pub(crate) async fn sync_linked_request_status(
    pool: &PgPool,
    request_id: &str,
    work_status: &str,
) -> Result<()> {
    let (view_status, result_status) = match work_status {
        "ready" => ("completed", Some("ready")),
        "running" => ("running", None),
        "queued" | "awaiting_session" | "blocked_config" | "deferred_provider" => ("queued", None),
        _ => ("failed", Some("error")),
    };
    sqlx::query(
        "UPDATE public.translation_requests SET status = $2, result_status = $3, updated_at = now() WHERE id = $1 AND (status <> $2 OR result_status IS DISTINCT FROM $3)",
    )
    .bind(request_id)
    .bind(view_status)
    .bind(result_status)
    .execute(pool)
    .await
    .context("mirror global work status onto the request view")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_contract_retry_stops_at_shared_cap() {
        assert!(is_retryable("output_contract_invalid", 1));
        assert!(!is_retryable("output_contract_invalid", 2));
        assert!(is_retryable("output_truncated", 10));
    }

    fn configuration_failure(disposition: Option<&'static str>) -> postgres_translate::LlmFailure {
        postgres_translate::LlmFailure {
            class: crate::llm_contract::LlmFailureClass::Configuration,
            message: "LLM configuration or request rejected".to_owned(),
            disposition,
            finish_reason: None,
        }
    }

    #[test]
    fn route_exhaustion_after_a_provider_answer_is_a_contract_failure() {
        let outcome = provider_failure_outcome(&configuration_failure(None), true);
        assert_eq!(outcome.class, "output_contract_invalid");
        assert_eq!(outcome.disposition, None);
    }

    #[test]
    fn an_unserved_route_still_blocks_the_work_item() {
        let outcome = provider_failure_outcome(&configuration_failure(None), false);
        assert_eq!(outcome.class, "configuration");
    }

    #[test]
    fn a_credential_verdict_keeps_the_item_parked() {
        let outcome = provider_failure_outcome(&configuration_failure(Some("credential")), true);
        assert_eq!(outcome.class, "configuration");
        assert_eq!(outcome.disposition, Some("credential"));
    }

    #[test]
    fn truncated_provider_output_is_reported_as_truncation() {
        let outcome = truncated_outcome();
        assert_eq!(outcome.class, "output_truncated");
        assert!(outcome.summary.is_some());
    }

    #[test]
    fn contract_fallback_route_skips_attempted_models() {
        let route = vec!["m1".to_owned(), "m2".to_owned(), "m3".to_owned()];
        assert_eq!(
            remaining_route_models(&route, &["m1".to_owned()]),
            vec!["m2".to_owned(), "m3".to_owned()]
        );
        assert!(remaining_route_models(&route, &route).is_empty());
    }

    #[test]
    fn worker_concurrency_uses_general_and_llm_caps() {
        assert_eq!(clamp_worker_concurrency(Some(5), Some(6)), 5);
        assert_eq!(clamp_worker_concurrency(Some(20), Some(6)), 6);
        assert_eq!(clamp_worker_concurrency(Some(0), Some(6)), 1);
        assert_eq!(
            clamp_worker_concurrency(None, None),
            crate::translation_runtime::DEFAULT_TRANSLATION_GENERAL_WORKER_CONCURRENCY
        );
    }

    /// Admission only offers reading variants to Releases whose published text
    /// already states a change; the reading contract can then answer without
    /// compare evidence, which this producer never collects.
    #[test]
    fn reading_variants_require_published_change_text() {
        assert!(published_release_states_a_change(
            "v1.2.0",
            "- 每轮最多处理 10 批，此前为 5 批"
        ));
        assert!(published_release_states_a_change(
            "CLI 4.8.0 新增 GitHub 注解支持",
            ""
        ));
        assert!(!published_release_states_a_change("v1.2.0", ""));
        assert!(!published_release_states_a_change(
            "v1.2.0",
            "See full changelog below."
        ));
        assert!(!published_release_states_a_change(
            "v3.11.3",
            "Release-Identity: b14681353067f0eb014d24b92871e898ce0bd3759b7ca2a52495f04287823ecd\nSource-SHA: d83dd15ae37130c6b424e9e6106e42638198ea6"
        ));
    }

    /// Reading variants must carry published-text evidence only: nothing in the
    /// prompt may let an audience projection derive from private compare facts.
    #[test]
    fn reading_variants_carry_published_text_evidence_only() {
        let blocks = release_polish_source_blocks(
            "acme/demo",
            "v1.2.0",
            "v1.2.0",
            "- 每轮最多处理 10 批",
            Some("2026-11-24T00:00:00Z"),
            "7",
        );
        for variant in [
            translations::RELEASE_READING_PUBLIC_VARIANT,
            translations::RELEASE_READING_AUTHORIZED_VARIANT,
        ] {
            let item = release_polish_item(42, variant, &blocks);
            assert_eq!(item.variant, variant);
            assert!(item.target_slots.iter().any(|slot| slot == "reading"));
            assert!(
                !item
                    .source_blocks
                    .iter()
                    .any(|block| block.slot == "reading_compare"
                        && block.text.contains("base_sha")),
                "reading variants must not embed compare scope"
            );
            let evidence = item
                .source_blocks
                .iter()
                .find(|block| block.slot == "reading_evidence_json")
                .map(|block| block.text.as_str())
                .expect("reading variants declare their evidence");
            assert!(evidence.contains("release_text"), "{evidence}");
            assert!(!evidence.contains("github_compare"), "{evidence}");
        }
        // The legacy summary contract keeps its published slots and no reading
        // evidence block at all.
        let smart = release_polish_item(42, "smart", &blocks);
        assert_eq!(smart.variant, "smart");
        assert!(!smart.target_slots.iter().any(|slot| slot == "reading"));
        assert!(
            !smart
                .source_blocks
                .iter()
                .any(|block| block.slot == "reading_evidence_json")
        );
    }

    /// Each audience variant is its own global identity, and no reader may fall
    /// back across audiences: public resolves only `smart_public`.
    #[test]
    fn audience_variants_are_distinct_identities() {
        let blocks = release_polish_source_blocks(
            "acme/demo",
            "v1.2.0",
            "v1.2.0",
            "- 每轮最多处理 10 批",
            None,
            "7",
        );
        let public = release_polish_item(42, translations::RELEASE_READING_PUBLIC_VARIANT, &blocks);
        let authorized = release_polish_item(
            42,
            translations::RELEASE_READING_AUTHORIZED_VARIANT,
            &blocks,
        );
        let smart = release_polish_item(42, "smart", &blocks);
        let hashes = [&public, &authorized, &smart]
            .map(crate::content_source_identity::source_hash_for_item);
        assert_ne!(hashes[0], hashes[1]);
        assert_ne!(hashes[0], hashes[2]);
        assert_ne!(hashes[1], hashes[2]);
        assert_eq!(
            crate::postgres_content_overlay::ReleaseAudience::Public.polishing_variants(),
            &[translations::RELEASE_READING_PUBLIC_VARIANT]
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_content_worker_publishes_a_polish_projection() -> anyhow::Result<()> {
        use axum::{Json, Router, routing::post};
        use sqlx::PgPool;

        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("content_worker_{}", local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;

        let app = Router::new().route(
            "/chat/completions",
            post({
                let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                // Per-prompt truncation budget: the length-recovery fixture is
                // truncated exactly once, then answered normally on retry.
                let truncated = std::sync::Arc::new(std::sync::Mutex::new(
                    std::collections::HashSet::<String>::new(),
                ));
                move |Json(payload): Json<Value>| {
                    let calls = calls.clone();
                    let truncated = truncated.clone();
                    async move {
                        let model = payload["model"].as_str().unwrap_or_default().to_owned();
                        let user = payload["messages"]
                            .as_array()
                            .and_then(|messages| {
                                messages
                                    .iter()
                                    .rev()
                                    .find(|message| message["role"] == "user")
                            })
                            .and_then(|message| message["content"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        let request: Value = serde_json::from_str(&user).unwrap_or(Value::Null);
                        let is_reading = request["target_slots"]
                            .as_array()
                            .is_some_and(|slots| slots.iter().any(|slot| slot == "reading"));
                        // The length-recovery fixture names itself in its source body
                        // and is truncated only on its first provider call, so the
                        // recovery call is answered normally.
                        let truncate = user.contains("truncate once")
                            && truncated.lock().is_ok_and(|mut seen| seen.insert(user.clone()));
                        // A response the request budget cut short carries no
                        // content: the provider stops with `finish_reason=length`
                        // and answers only on the recovery call at 6,000 tokens.
                        let empty_truncate = user.contains("empty length")
                            && truncated.lock().is_ok_and(|mut seen| seen.insert(user.clone()));
                        // A model that writes no content at any budget keeps
                        // truncating, so its recovery call truncates too.
                        let always_empty = user.contains("empty budget always");
                        // A model that truncates once with content and then writes
                        // nothing at the recovery budget: the success-path recovery
                        // truncation.
                        let empty_on_recovery = user.contains("empty recovery")
                            && payload["max_tokens"]
                                .as_u64()
                                .is_some_and(|limit| limit >= 6000);
                        // The success-path recovery meets a route-exhaustion
                        // verdict: a 4xx with no credential or quota disposition,
                        // so only the provider-answered classification decides the
                        // outcome.
                        let reject_recovery = user.contains("reject recovery")
                            && payload["max_tokens"]
                                .as_u64()
                                .is_some_and(|limit| limit >= 6000);
                        let index = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let finish_reason =
                            if truncate || empty_truncate || always_empty || empty_on_recovery {
                            "length"
                        } else {
                            "stop"
                        };
                        let content = if empty_truncate || always_empty || empty_on_recovery {
                            String::new()
                        } else if is_reading {
                            serde_json::to_string(&json!({
                                "title_zh": "项目 v1 发布",
                                "summary_md": "- 每轮最多处理 10 批",
                                "reading": {
                                    "version": "v1",
                                    "outcome": "changes",
                                    "title": "新增批处理重试",
                                    "changes": [{
                                        "text": "每轮最多处理 10 批",
                                        "versions": ["v1"]
                                    }],
                                    "machine_materials": [],
                                    "evidence": []
                                }
                            }))
                            .unwrap_or_default()
                        } else {
                            "{\"title_zh\":\"é¡¹ç›® v1 å‘å¸ƒ\",\"summary_md\":\"- æ–°å¢žäº†å¹¶å‘Œå¤„ç†\"}"
                                .to_owned()
                        };
                        if reject_recovery {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({"error": {"message": "upstream rejected"}})),
                            );
                        }
                        (
                            axum::http::StatusCode::OK,
                            Json(json!({
                                "id": format!("provider-call-{index}"),
                                "model": model,
                                "choices": [{
                                    "message": {"content": content},
                                    "finish_reason": finish_reason
                                }],
                                "usage": {"prompt_tokens": 11, "completion_tokens": 5, "total_tokens": 16}
                            })),
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve stub provider");
        });

        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY, llm_models_json text NOT NULL);
                INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '["m1"]');
                -- The worker runs every attempt inside a model session now, so the
                -- fixture needs the session table and the per-model slot limit.
                ALTER TABLE public.admin_runtime_settings ADD COLUMN llm_max_concurrency integer NOT NULL DEFAULT 1;
                CREATE TABLE public.llm_sessions(id text PRIMARY KEY, model text NOT NULL, status text NOT NULL, task_id text, work_item_id text, attempt_no bigint, created_at timestamptz NOT NULL, started_at timestamptz, finished_at timestamptz, updated_at timestamptz NOT NULL);
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at timestamptz, cooldown_until timestamptz, last_failure_class text, last_failure_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
                CREATE TABLE public.llm_calls(id text PRIMARY KEY, status text NOT NULL, source text NOT NULL, model text NOT NULL, requested_by text, parent_task_id text, parent_task_type text, max_tokens bigint NOT NULL, attempt_count bigint NOT NULL DEFAULT 0, scheduler_wait_ms bigint NOT NULL DEFAULT 0, duration_ms bigint, prompt_text text NOT NULL, response_text text, error_text text, created_at text NOT NULL, started_at text, finished_at text, updated_at text NOT NULL, input_messages_json text, output_messages_json text, input_tokens bigint, output_tokens bigint, cached_input_tokens bigint, total_tokens bigint, first_token_wait_ms bigint, parent_translation_batch_id text, runtime_owner_id text, lease_heartbeat_at text, failure_class text, final_model text, fallback_count bigint NOT NULL DEFAULT 0, retry_scheduled_at text, recovery_attempt_count bigint NOT NULL DEFAULT 0, parent_brief_id text, finish_reason text, provider_request_id text, provider_http_status bigint);
                CREATE TABLE public.llm_call_events(id text PRIMARY KEY, call_id text NOT NULL, event_type text NOT NULL, status text NOT NULL, source text NOT NULL, requested_by text, parent_task_id text, payload_json text, created_at text NOT NULL, failure_class text, model text, attempt bigint, retry_after_ms bigint, from_model text, to_model text, fallback_count bigint);
                CREATE TABLE public.repo_releases(release_id bigint PRIMARY KEY, repo_id bigint NOT NULL, html_url text NOT NULL, tag_name text NOT NULL, name text, body text, updated_at text, detected_at text);
                ALTER TABLE public.llm_calls ADD COLUMN session_id text;
                INSERT INTO public.repo_releases(release_id, repo_id, html_url, tag_name, name, body, updated_at) VALUES (42, 7, 'https://github.com/acme/demo/releases/tag/v1', 'v1', 'v1', 'Batching now processes up to 10 batches per round', '2026-11-24T00:00:00Z');
                CREATE TABLE public.content_work_items(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, model_profile text NOT NULL, source_snapshot_json text NOT NULL, configuration_fingerprint text NOT NULL, status text NOT NULL, priority integer NOT NULL DEFAULT 0, cache_hit boolean NOT NULL DEFAULT false, token_estimate integer NOT NULL DEFAULT 0, batch_id text, lease_owner text, lease_expires_at timestamptz, attempt_count integer NOT NULL DEFAULT 0, next_retry_at timestamptz, retry_expires_at timestamptz, retry_after_at timestamptz, failure_class text, supersedes_work_item_id text, cancelled_at timestamptz, created_at timestamptz NOT NULL, started_at timestamptz, finished_at timestamptz, updated_at timestamptz NOT NULL, evidence_snapshot_id text, evidence_status text NOT NULL DEFAULT 'not_required', UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile));
                CREATE TABLE public.content_attempt_events(id text PRIMARY KEY, work_item_id text NOT NULL, attempt_no bigint NOT NULL, trigger text NOT NULL, event_type text NOT NULL, result_status text, error_code text, error_summary text, failure_class text, retry_disposition text, retry_eligible bigint NOT NULL DEFAULT 0, next_retry_at text, duration_ms bigint, token_count bigint, cost_microunits bigint, created_at text NOT NULL, configuration_snapshot_json text, route_snapshot_json text, configuration_fingerprint text, UNIQUE (work_item_id, attempt_no, event_type));
                CREATE TABLE public.content_attempt_provider_admissions(id text PRIMARY KEY, attempt_event_id text NOT NULL, work_item_id text NOT NULL, attempt_no bigint NOT NULL, call_ordinal bigint NOT NULL, relation_role text NOT NULL, source_hash text NOT NULL, source_revision_json text NOT NULL DEFAULT '{}', admitted_at text NOT NULL, UNIQUE (attempt_event_id, call_ordinal));
                CREATE TABLE public.content_attempt_llm_calls(id text PRIMARY KEY, attempt_event_id text NOT NULL, provider_call_id text NOT NULL, model text NOT NULL, status text NOT NULL, duration_ms bigint, input_tokens bigint, output_tokens bigint, cost_microunits bigint, error_code text, error_summary text, created_at text NOT NULL, UNIQUE (attempt_event_id, provider_call_id));
                CREATE TABLE public.content_result_projections(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, protocol_version text NOT NULL, model_profile text NOT NULL, source_hash text NOT NULL, work_item_id text NOT NULL, active_work_item_id text, payload_json text NOT NULL, published_at timestamptz NOT NULL, updated_at timestamptz NOT NULL, UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash));
                CREATE TABLE public.content_work_identities(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, created_at text NOT NULL, updated_at text NOT NULL, UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version));
                CREATE TABLE public.content_work_identity_members(work_item_id text PRIMARY KEY, identity_id text NOT NULL, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, linked_at text NOT NULL, UNIQUE (identity_id, work_item_id));
                CREATE TABLE public.content_current_result_projections(identity_id text PRIMARY KEY, work_item_id text NOT NULL, active_work_item_id text, source_projection_id text, payload_json text NOT NULL, published_at text NOT NULL, updated_at text NOT NULL);
                "#,
            )
            .execute(&pool)
            .await?;

            let admitted = admit_release_polish(&pool, &[42], "m1", false).await?;
            assert_eq!(admitted, 2, "both reading variants are admitted");
            let admitted_again = admit_release_polish(&pool, &[42], "m1", false).await?;
            assert_eq!(admitted_again, 0, "an active work item is not re-admitted");

            let ai = AiConfig {
                base_url: url::Url::parse(&format!("http://{addr}/"))?,
                model: "m1".to_owned(),
                api_key: "test-key".to_owned(),
            };
            let http = Client::new();
            // Both reading variants run through the same worker. Their claim
            // order is not part of the contract, so the set is collected first.
            let mut claimed = Vec::new();
            for _ in 0..2 {
                let claim = claim_next(&pool, "m1")
                    .await?
                    .expect("reading work is claimable");
                assert_eq!(claim.work.pipeline, "polishing");
                execute(&pool, &http, &ai, &claim).await?;
                claimed.push(claim);
            }
            let mut claimed_variants: Vec<String> = claimed
                .iter()
                .map(|claim| claim.work.variant.clone())
                .collect();
            claimed_variants.sort();
            assert_eq!(
                claimed_variants,
                vec![
                    translations::RELEASE_READING_AUTHORIZED_VARIANT.to_owned(),
                    translations::RELEASE_READING_PUBLIC_VARIANT.to_owned(),
                ]
            );
            for claim in &claimed {
                let published_status: String = sqlx::query_scalar(
                    "SELECT status FROM public.content_work_items WHERE id = $1",
                )
                .bind(&claim.work.id)
                .fetch_one(&pool)
                .await?;
                assert_eq!(published_status, "ready");
            }
            let claim = claimed
                .iter()
                .find(|claim| claim.work.variant == translations::RELEASE_READING_PUBLIC_VARIANT)
                .expect("the public reading variant is claimed");

            let (status, attempt_count): (String, i32) = sqlx::query_as(
                "SELECT status, attempt_count FROM public.content_work_items WHERE id = $1",
            )
            .bind(&claim.work.id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(status, "ready");
            assert_eq!(attempt_count, 1);

            let payload: String = sqlx::query_scalar(
                "SELECT payload_json FROM public.content_current_result_projections p JOIN public.content_work_identities i ON i.id = p.identity_id WHERE i.variant = $1",
            )
            .bind(translations::RELEASE_READING_PUBLIC_VARIANT)
            .fetch_one(&pool)
            .await?;
            let payload: Value = serde_json::from_str(&payload)?;
            assert_eq!(payload["reading"]["outcome"], json!("changes"));

            let events: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_events WHERE work_item_id = $1",
            )
            .bind(&claim.work.id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(events, 3, "queued, started and completed");
            let admissions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_provider_admissions WHERE work_item_id = $1",
            )
            .bind(&claim.work.id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(admissions, 1);
            let calls: (String, String) = sqlx::query_as(
                "SELECT status, model FROM public.llm_calls ORDER BY created_at DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(calls.0, "succeeded");
            assert_eq!(calls.1, "m1");
            let linked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_llm_calls WHERE attempt_event_id = $1",
            )
            .bind(&claim.attempt_event_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(linked, 1);

            // Production databases imported from SQLite carry these columns as
            // text; every comparison must cast so the same SQL works on both
            // the migrated schema and the imported one.
            sqlx::raw_sql(
                r#"
                ALTER TABLE public.content_work_items
                    ALTER COLUMN created_at TYPE text USING created_at::text,
                    ALTER COLUMN updated_at TYPE text USING updated_at::text,
                    ALTER COLUMN started_at TYPE text USING started_at::text,
                    ALTER COLUMN finished_at TYPE text USING finished_at::text,
                    ALTER COLUMN lease_expires_at TYPE text USING lease_expires_at::text,
                    ALTER COLUMN next_retry_at TYPE text USING next_retry_at::text,
                    ALTER COLUMN retry_expires_at TYPE text USING retry_expires_at::text,
                    ALTER COLUMN retry_after_at TYPE text USING retry_after_at::text,
                    ALTER COLUMN cancelled_at TYPE text USING cancelled_at::text;
                ALTER TABLE public.content_result_projections
                    ALTER COLUMN published_at TYPE text USING published_at::text,
                    ALTER COLUMN updated_at TYPE text USING updated_at::text;
                ALTER TABLE public.content_work_items
                    ALTER COLUMN cache_hit DROP DEFAULT,
                    ALTER COLUMN cache_hit TYPE bigint USING cache_hit::int::bigint,
                    ALTER COLUMN cache_hit SET DEFAULT 0,
                    ALTER COLUMN attempt_count TYPE bigint USING attempt_count::bigint;
                INSERT INTO public.repo_releases(release_id, repo_id, html_url, tag_name, name, body, updated_at)
                  VALUES (46, 7, 'https://github.com/acme/demo/releases/tag/v2', 'v2', 'v2', 'Second notes', '2026-11-24T01:00:00Z');
                "#,
            )
            .execute(&pool)
            .await?;
            let admitted_text = admit_release_polish(&pool, &[46], "m1", false).await?;
            assert_eq!(
                admitted_text, 2,
                "admission tolerates the imported bigint cache_hit column for every variant"
            );
            sqlx::query(
                "DELETE FROM public.content_work_items WHERE canonical_resource_id = '46'",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, lease_owner, lease_expires_at, created_at, updated_at) VALUES ('expired-work', 'release', '45', 'polishing', 'smart_public', 'zh-CN', 'expired', $1, 'postgres-default', '{}', 'fingerprint', 'running', 0, DEFAULT, 0, 1, 'not_required', 'dead-worker', (now() - interval '5 minutes')::text, (now() - interval '10 minutes')::text, (now() - interval '10 minutes')::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .execute(&pool)
            .await?;
            let recovered = recover_expired_leases(&pool).await?;
            assert_eq!(recovered, 1, "the expired text-schema lease is recovered");
            let (expired_status, expired_next): (String, Option<String>) =
                sqlx::query_as(
                    "SELECT status, next_retry_at FROM public.content_work_items WHERE id = 'expired-work'",
                )
                .fetch_one(&pool)
                .await?;
            assert_eq!(expired_status, "queued");
            assert!(expired_next.is_some());
            sqlx::query(
                "UPDATE public.content_work_items SET status = 'superseded' WHERE id = 'expired-work'",
            )
            .execute(&pool)
            .await?;

            // A malformed snapshot must end in a recorded content failure, not a
            // permanently running claim that recovery requeues forever.
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('poison-work', 'release', '43', 'polishing', 'smart_public', 'zh-CN', 'poison', $1, 'postgres-default', 'not-json', 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .execute(&pool)
            .await?;
            let poison = claim_next(&pool, "m1")
                .await?
                .expect("poison work is claimable");
            execute(&pool, &http, &ai, &poison).await?;
            let (poison_status, poison_class): (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'poison-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(poison_status, "failed");
            assert_eq!(poison_class.as_deref(), Some("invalid_source_snapshot"));
            let poison_completed: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_events WHERE work_item_id = 'poison-work' AND event_type = 'attempt_completed'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(poison_completed, 1);

            // The length-recovery call must append its own admission instead of
            // colliding with the primary call's ordinal.
            let sd = serde_json::to_string(&json!({
                "source_blocks": [
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "title", "text": "v1"},
                    {"slot": "body_markdown", "text": "Release notes body truncate once"}
                ],
                "target_slots": ["title_zh", "summary_md"]
            }))?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('length-work', 'release', '44', 'polishing', 'smart_public', 'zh-CN', 'length', $1, 'postgres-default', $2, 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&sd)
            .execute(&pool)
            .await?;
            let length_work = claim_next(&pool, "m1")
                .await?
                .expect("length work is claimable");
            execute(&pool, &http, &ai, &length_work).await?;
            let length_status: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE id = 'length-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(length_status, "ready");
            let length_admissions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_provider_admissions WHERE work_item_id = 'length-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                length_admissions, 2,
                "primary and length-recovery requests both need an admission fact"
            );

            let next = claim_next(&pool, "m1").await?;
            assert!(next.is_none(), "a ready work item is not claimable again");

            // A response the request budget cut short carries no content at all.
            // The worker must still spend its single 6,000-token recovery instead
            // of reporting an empty answer, and the failed call keeps the upstream
            // `finish_reason`. The recovery needs its own admission ordinal, so the
            // failed walk's provider call must not be charged twice.
            let empty = serde_json::to_string(&json!({
                "source_blocks": [
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "title", "text": "v1"},
                    {"slot": "body_markdown", "text": "Release notes body empty length stop"}
                ],
                "target_slots": ["title_zh", "summary_md"]
            }))?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('empty-length-work', 'release', '47', 'polishing', 'smart_public', 'zh-CN', 'empty-length', $1, 'postgres-default', $2, 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&empty)
            .execute(&pool)
            .await?;
            let empty_work = claim_next(&pool, "m1")
                .await?
                .expect("empty length work is claimable");
            execute(&pool, &http, &ai, &empty_work).await?;
            let empty_status: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE id = 'empty-length-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                empty_status, "ready",
                "a response the budget cut short is recovered, not reported as empty"
            );
            let empty_admissions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_provider_admissions WHERE work_item_id = 'empty-length-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                empty_admissions, 2,
                "primary and length-recovery requests both need an admission fact"
            );
            let truncated_finish: Option<String> = sqlx::query_scalar(
                "SELECT finish_reason FROM public.llm_calls WHERE failure_class = 'empty_content' ORDER BY created_at DESC LIMIT 1",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                truncated_finish.as_deref(),
                Some("length"),
                "the failed call keeps the upstream finish_reason"
            );
            let empty_links: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_llm_calls call JOIN public.content_attempt_events event ON event.id = call.attempt_event_id WHERE event.work_item_id = 'empty-length-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                empty_links, 1,
                "the recovery call that produced the published output is linked"
            );

            // A model that writes no content at any budget: the single recovery
            // truncates too, so the attempt is `output_truncated` — and the call
            // that spent 6,000 tokens stays in the attempt audit.
            let always = serde_json::to_string(&json!({
                "source_blocks": [
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "title", "text": "v1"},
                    {"slot": "body_markdown", "text": "Release notes body empty budget always"}
                ],
                "target_slots": ["title_zh", "summary_md"]
            }))?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('always-empty-work', 'release', '48', 'polishing', 'smart_public', 'zh-CN', 'always-empty', $1, 'postgres-default', $2, 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&always)
            .execute(&pool)
            .await?;
            let always_work = claim_next(&pool, "m1")
                .await?
                .expect("always-empty work is claimable");
            execute(&pool, &http, &ai, &always_work).await?;
            let always_state: (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'always-empty-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(always_state.0, "queued");
            assert_eq!(always_state.1.as_deref(), Some("output_truncated"));
            let always_admissions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_provider_admissions WHERE work_item_id = 'always-empty-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                always_admissions, 2,
                "the recovery is issued exactly once, even when it truncates too"
            );
            let always_links: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_llm_calls call JOIN public.content_attempt_events event ON event.id = call.attempt_event_id WHERE event.work_item_id = 'always-empty-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                always_links, 0,
                "a call that failed the contract is audited as a failed call, not as a success link"
            );
            let truncated_recoveries: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.llm_calls WHERE source = 'content_processing.global.polishing.stage.content_output.role.length_recovery' AND failure_class = 'empty_content' AND finish_reason = 'length'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                truncated_recoveries, 1,
                "the 6,000-token recovery that truncated too stays in the call audit"
            );
            // A primary response that truncates with content and a recovery that
            // writes nothing: the recovery settles the truncation verdict.
            let truncated_recovery = serde_json::to_string(&json!({
                "source_blocks": [
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "title", "text": "v1"},
                    {"slot": "body_markdown", "text": "Release notes body truncate once empty recovery"}
                ],
                "target_slots": ["title_zh", "summary_md"]
            }))?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('recovery-empty-work', 'release', '49', 'polishing', 'smart_public', 'zh-CN', 'recovery-empty', $1, 'postgres-default', $2, 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&truncated_recovery)
            .execute(&pool)
            .await?;
            let recovery_work = claim_next(&pool, "m1")
                .await?
                .expect("recovery-empty work is claimable");
            execute(&pool, &http, &ai, &recovery_work).await?;
            let recovery_state: (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'recovery-empty-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                recovery_state.1.as_deref(),
                Some("output_truncated"),
                "a recovery that truncates reports truncation, not an empty answer"
            );
            // A success-path recovery that meets a route-exhaustion verdict: the
            // primary already answered the provider, so the block is an output
            // contract failure and the work item keeps its retry ladder instead of
            // parking as `blocked_config`.
            let rejected_recovery = serde_json::to_string(&json!({
                "source_blocks": [
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "title", "text": "v1"},
                    {"slot": "body_markdown", "text": "Release notes body truncate once reject recovery"}
                ],
                "target_slots": ["title_zh", "summary_md"]
            }))?;
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, evidence_status, created_at, updated_at) VALUES ('recovery-reject-work', 'release', '50', 'polishing', 'smart_public', 'zh-CN', 'recovery-reject', $1, 'postgres-default', $2, 'fingerprint', 'queued', 0, DEFAULT, 0, 0, 'not_required', now(), now())",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&rejected_recovery)
            .execute(&pool)
            .await?;
            let reject_work = claim_next(&pool, "m1")
                .await?
                .expect("recovery-reject work is claimable");
            execute(&pool, &http, &ai, &reject_work).await?;
            let reject_state: (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'recovery-reject-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                reject_state.0, "queued",
                "a route-exhaustion verdict after a provider answer is not a configuration block"
            );
            assert_eq!(reject_state.1.as_deref(), Some("output_contract_invalid"));
            let reject_links: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_llm_calls call JOIN public.content_attempt_events event ON event.id = call.attempt_event_id WHERE event.work_item_id = 'recovery-reject-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                reject_links, 1,
                "the primary that answered is linked, so a parked row stays releasable"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;

        server.abort();
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(&admin)
            .await?;
        admin.close().await;
        result
    }

    /// Fixture shared by the admission tests: the content tables plus the
    /// release source an admission resolves an identity from.
    async fn create_admission_schema(pool: &sqlx::PgPool) -> anyhow::Result<()> {
        sqlx::raw_sql(
            r#"
            CREATE TABLE public.repo_releases(release_id bigint PRIMARY KEY, repo_id bigint NOT NULL, html_url text NOT NULL, tag_name text NOT NULL, name text, body text, updated_at text, detected_at text);
            CREATE TABLE public.content_work_items(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, model_profile text NOT NULL, source_snapshot_json text NOT NULL, configuration_fingerprint text NOT NULL, status text NOT NULL, priority integer NOT NULL DEFAULT 0, cache_hit boolean NOT NULL DEFAULT false, token_estimate integer NOT NULL DEFAULT 0, attempt_count integer NOT NULL DEFAULT 0, evidence_status text NOT NULL DEFAULT 'not_required', next_retry_at text, retry_expires_at text, retry_after_at text, failure_class text, lease_owner text, lease_expires_at text, started_at text, finished_at text, cancelled_at text, supersedes_work_item_id text, batch_id text, created_at text NOT NULL, updated_at text NOT NULL, UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile));
            CREATE TABLE public.content_work_identities(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, created_at text NOT NULL, updated_at text NOT NULL, UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version));
            CREATE TABLE public.content_work_identity_members(work_item_id text PRIMARY KEY, identity_id text NOT NULL, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, source_hash text NOT NULL, protocol_version text NOT NULL, linked_at text NOT NULL, UNIQUE (identity_id, work_item_id));
            CREATE TABLE public.content_result_projections(id text PRIMARY KEY, canonical_resource_type text NOT NULL, canonical_resource_id text NOT NULL, pipeline text NOT NULL, variant text NOT NULL, target_lang text NOT NULL, protocol_version text NOT NULL, model_profile text NOT NULL, source_hash text NOT NULL, work_item_id text NOT NULL, active_work_item_id text, payload_json text NOT NULL, published_at text NOT NULL, updated_at text NOT NULL, UNIQUE (canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash));
            CREATE TABLE public.content_current_result_projections(identity_id text PRIMARY KEY, work_item_id text NOT NULL, active_work_item_id text, source_projection_id text, payload_json text NOT NULL, published_at text NOT NULL, updated_at text NOT NULL);
            CREATE TABLE public.content_attempt_events(id text PRIMARY KEY, work_item_id text NOT NULL, attempt_no bigint NOT NULL, trigger text NOT NULL, event_type text NOT NULL, result_status text, error_code text, error_summary text, failure_class text, retry_disposition text, retry_eligible bigint NOT NULL DEFAULT 0, next_retry_at text, duration_ms bigint, token_count bigint, cost_microunits bigint, created_at text NOT NULL, configuration_snapshot_json text, route_snapshot_json text, configuration_fingerprint text, UNIQUE (work_item_id, attempt_no, event_type));
            CREATE TABLE public.content_processing_control(id integer PRIMARY KEY, mode text NOT NULL, switch_token text, updated_at text NOT NULL);
            INSERT INTO public.content_processing_control(id, mode, updated_at) VALUES (1, 'global', now()::text);
            CREATE TABLE public.content_identity_upgrade_control(id bigint PRIMARY KEY, status text NOT NULL, phase text NOT NULL);
            INSERT INTO public.content_identity_upgrade_control(id, status, phase) VALUES (1, 'completed', 'complete');
            CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY, llm_models_json text NOT NULL);
            INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '["m1"]');
            -- The claim gate asks whether a model still has a free slot, and the
            -- worker opens a session before it calls a provider.
            ALTER TABLE public.admin_runtime_settings ADD COLUMN llm_max_concurrency integer NOT NULL DEFAULT 1;
            CREATE TABLE public.llm_sessions(id text PRIMARY KEY, model text NOT NULL, status text NOT NULL, task_id text, work_item_id text, attempt_no bigint, created_at timestamptz NOT NULL, started_at timestamptz, finished_at timestamptz, updated_at timestamptz NOT NULL);
            CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at timestamptz, cooldown_until timestamptz, last_failure_class text, last_failure_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
            CREATE TABLE public.content_attempt_provider_admissions(id text PRIMARY KEY, attempt_event_id text NOT NULL, work_item_id text NOT NULL, attempt_no bigint NOT NULL, call_ordinal bigint NOT NULL, relation_role text NOT NULL, source_hash text NOT NULL, source_revision_json text NOT NULL DEFAULT '{}', admitted_at text NOT NULL, UNIQUE (attempt_event_id, call_ordinal));
            CREATE TABLE public.content_attempt_llm_calls(id text PRIMARY KEY, attempt_event_id text NOT NULL, provider_call_id text NOT NULL, model text NOT NULL, status text NOT NULL, duration_ms bigint, input_tokens bigint, output_tokens bigint, cost_microunits bigint, error_code text, error_summary text, created_at text NOT NULL, UNIQUE (attempt_event_id, provider_call_id));
            INSERT INTO public.repo_releases(release_id, repo_id, html_url, tag_name, name, body, updated_at)
              VALUES (42, 7, 'https://github.com/acme/demo/releases/tag/v1', 'v1', 'v1', 'Release notes body', '2026-11-24T00:00:00Z');
            CREATE TABLE public.user_release_visible_repos(user_id text NOT NULL, repo_id bigint NOT NULL, full_name text, is_private bigint, updated_at text);
            INSERT INTO public.user_release_visible_repos(user_id, repo_id, full_name, is_private, updated_at) VALUES ('user-1', 7, 'acme/demo', 0, now()::text);
            CREATE TABLE public.public_repo_release_usage(repo_id bigint, access_kind text, last_sync_status text);
            CREATE TABLE public.briefs(id text PRIMARY KEY, user_id text NOT NULL);
            CREATE TABLE public.brief_release_memberships(brief_id text NOT NULL, release_id bigint NOT NULL);
            "#,
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn create_admission_database()
    -> anyhow::Result<(sqlx::PgPool, sqlx::PgPool, String, url::Url)> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("content_admission_{}", local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        create_admission_schema(&pool).await?;
        Ok((admin, pool, database, url))
    }

    async fn drop_admission_database(
        admin: &sqlx::PgPool,
        pool: sqlx::PgPool,
        database: &str,
    ) -> anyhow::Result<()> {
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .execute(admin)
            .await?;
        admin.close().await;
        Ok(())
    }

    /// The feed requests a Release's polishing reading one variant at a time.
    /// Admission is scoped by the current source hash, so a repeated poll of the
    /// same text reuses work while an edited body gets a new identity. A failed
    /// identity carries its structured error and an explicit retry requeues it.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_release_smart_admission_is_idempotent_and_variant_scoped()
    -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let variant = translations::RELEASE_READING_PUBLIC_VARIANT;
            // The shared fixture body ("Release notes body") is template text
            // that cannot ground a reading (ADR 0022), so state a real change
            // before asking for an audience variant.
            sqlx::query(
                "UPDATE public.repo_releases SET body = 'Added nested virtualization support.' WHERE release_id = 42",
            )
            .execute(&pool)
            .await?;
            let first_hash = release_smart_source_hash(&pool, 42, variant)
                .await?
                .expect("actionable text has a canonical hash");
            assert_eq!(
                admit_release_smart_request(&pool, 42, variant, "m1")
                    .await?
                    .as_deref(),
                Some(first_hash.as_str())
            );
            assert_eq!(
                admit_release_smart_request(&pool, 42, variant, "m1")
                    .await?
                    .as_deref(),
                Some(first_hash.as_str())
            );
            let overlay = crate::postgres_content_overlay::OverlayState::load(&pool).await;
            let state = crate::postgres_content_overlay::read_polishing_state(
                &pool, overlay, "release", "42", variant, &first_hash,
            )
            .await?
            .expect("admission creates a readable work item");
            assert_eq!(state.status, "queued");

            // An edited body is a new identity; the old ready work must not
            // suppress it.
            sqlx::query(
                "UPDATE public.repo_releases SET body = 'Fixed a startup crash on Windows.' WHERE release_id = 42",
            )
            .execute(&pool)
            .await?;
            let second_hash = release_smart_source_hash(&pool, 42, variant)
                .await?
                .expect("edited text has a canonical hash");
            assert_ne!(first_hash, second_hash);
            assert_eq!(
                admit_release_smart_request(&pool, 42, variant, "m1")
                    .await?
                    .as_deref(),
                Some(second_hash.as_str())
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)::bigint FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '42' AND pipeline = 'polishing' AND variant = $1",
            )
            .bind(variant)
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 2, "each source hash is admitted exactly once");
            let old_status: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '42' AND pipeline = 'polishing' AND variant = $1 AND source_hash = $2",
            )
            .bind(variant)
            .bind(&first_hash)
            .fetch_one(&pool)
            .await?;
            assert_eq!(old_status, "superseded", "the newer source supersedes the old work");
            let second = crate::postgres_content_overlay::read_polishing_state(
                &pool, overlay, "release", "42", variant, &second_hash,
            )
            .await?
            .expect("edited identity is readable");
            assert_eq!(second.status, "queued");

            // A terminal failure is readable with its structured error, and an
            // explicit retry requeues the same identity.
            let work_item_id: String = sqlx::query_scalar(
                "SELECT id FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '42' AND pipeline = 'polishing' AND variant = $1 AND source_hash = $2",
            )
            .bind(variant)
            .bind(&second_hash)
            .fetch_one(&pool)
            .await?;
            sqlx::query(
                "UPDATE public.content_work_items SET status = 'failed', failure_class = 'rate_limited', retry_after_at = now() + interval '5 minutes' WHERE id = $1",
            )
            .bind(&work_item_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, created_at) VALUES ($1, $2, 1, 'initial', 'attempt_completed', 'failed', 'rate_limited', '上游请求被限流', 'rate_limited', 1, now()::text)",
            )
            .bind(local_id::generate_local_id())
            .bind(&work_item_id)
            .execute(&pool)
            .await?;
            let failed = crate::postgres_content_overlay::read_polishing_state(
                &pool, overlay, "release", "42", variant, &second_hash,
            )
            .await?
            .expect("failed identity is readable");
            assert_eq!(failed.status, "failed");
            let failure = failed.failure.expect("failure detail is present");
            assert_eq!(failure.error_code.as_deref(), Some("rate_limited"));
            assert_eq!(failure.error_summary.as_deref(), Some("上游请求被限流"));

            assert!(
                !retry_polishing_work(&pool, "release", "42", variant, &second_hash).await?,
                "an explicit retry inside the cooldown is rejected"
            );
            sqlx::query(
                "UPDATE public.content_work_items SET retry_after_at = now() - interval '1 second' WHERE id = $1",
            )
            .bind(&work_item_id)
            .execute(&pool)
            .await?;
            assert!(
                retry_polishing_work(&pool, "release", "42", variant, &second_hash).await?,
                "the retry is accepted once the cooldown elapses"
            );
            let retried = crate::postgres_content_overlay::read_polishing_state(
                &pool, overlay, "release", "42", variant, &second_hash,
            )
            .await?
            .expect("retried identity is readable");
            assert_eq!(retried.status, "queued");

            // Reverting the body makes the first source current again. Its row
            // was superseded by the edit, so admission must reopen it instead
            // of leaving the card in a terminal superseded state.
            sqlx::query(
                "UPDATE public.repo_releases SET body = 'Added nested virtualization support.' WHERE release_id = 42",
            )
            .execute(&pool)
            .await?;
            let reverted_hash = release_smart_source_hash(&pool, 42, variant)
                .await?
                .expect("reverted text has a canonical hash");
            assert_eq!(reverted_hash, first_hash);
            assert_eq!(
                admit_release_smart_request(&pool, 42, variant, "m1")
                    .await?
                    .as_deref(),
                Some(first_hash.as_str())
            );
            let reopened: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '42' AND pipeline = 'polishing' AND variant = $1 AND source_hash = $2",
            )
            .bind(variant)
            .bind(&first_hash)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                reopened, "queued",
                "the current content reopens its superseded identity"
            );
            let reverted = crate::postgres_content_overlay::read_polishing_state(
                &pool, overlay, "release", "42", variant, &first_hash,
            )
            .await?
            .expect("reopened identity is readable");
            assert_eq!(reverted.status, "queued");
            let retired: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '42' AND pipeline = 'polishing' AND variant = $1 AND source_hash = $2",
            )
            .bind(variant)
            .bind(&second_hash)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                retired, "superseded",
                "the reverted current source retires the edited version"
            );
            Ok(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// Announcement polishing is not a legacy translation target. The feed's
    /// on-demand request must become one global content work item, and a second
    /// poll must reuse it.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_announcement_smart_admission_is_idempotent() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let item = crate::postgres_content_overlay::identity_item(
                "announcement_smart",
                "smart",
                "acme/demo#7",
                crate::content_source_identity::announcement_translation_metadata_text(
                    "acme/demo",
                    Some(7),
                ),
                "Nested virtualization is here".to_owned(),
                Some("- body".to_owned()),
            );
            assert!(admit_announcement_smart_work(&pool, &item, "m1").await?);
            assert!(admit_announcement_smart_work(&pool, &item, "m1").await?);
            let (count, status): (i64, String) = sqlx::query_as(
                "SELECT COUNT(*)::bigint, MIN(status) FROM public.content_work_items WHERE canonical_resource_type = 'announcement' AND canonical_resource_id = 'acme/demo#7' AND pipeline = 'polishing' AND variant = 'smart'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1);
            assert_eq!(status, "queued");
            let source_hash = crate::content_source_identity::source_hash_for_item(&item);
            let overlay = crate::postgres_content_overlay::OverlayState::load(&pool).await;
            let admitted = crate::postgres_content_overlay::read_polishing_state(
                &pool,
                overlay,
                "announcement",
                "acme/demo#7",
                "smart",
                &source_hash,
            )
            .await?
            .expect("admission is readable through the resolve seam");
            assert_eq!(admitted.status, "queued");
            let identity = crate::content_source_identity::ContentWorkIdentity {
                canonical_resource_type: "announcement".to_owned(),
                canonical_resource_id: "acme/demo#7".to_owned(),
                pipeline: "polishing".to_owned(),
                variant: "smart".to_owned(),
                target_lang: "zh-CN".to_owned(),
                source_hash: source_hash.clone(),
                protocol_version: crate::content_processing::GLOBAL_PROTOCOL_VERSION.to_owned(),
            };
            let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
            let work_item_id: String = sqlx::query_scalar(
                "SELECT id FROM public.content_work_items WHERE canonical_resource_type = 'announcement' AND canonical_resource_id = 'acme/demo#7' AND pipeline = 'polishing' AND variant = 'smart' AND source_hash = $1",
            )
            .bind(&source_hash)
            .fetch_one(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_current_result_projections (identity_id, work_item_id, payload_json, published_at, updated_at) VALUES ($1, $2, $3, now()::text, now()::text)",
            )
            .bind(&identity_id)
            .bind(&work_item_id)
            .bind(json!({"title_zh": "Nested virtualization is here", "summary_md": "- body"}).to_string())
            .execute(&pool)
            .await?;
            let ready = crate::postgres_content_overlay::read_polishing_state(
                &pool,
                overlay,
                "announcement",
                "acme/demo#7",
                "smart",
                &source_hash,
            )
            .await?
            .expect("published projection is readable");
            assert_eq!(ready.status, "ready");
            assert_eq!(ready.payload["title_zh"], "Nested virtualization is here");
            Ok(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// The actual handler body must return one item per request item and never
    /// the retired `{resolved,status}` envelope. A malformed id degrades that
    /// one item instead of failing its chunk.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_resolve_items_keeps_one_result_per_request() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let overlay = crate::postgres_content_overlay::OverlayState::load(&pool).await;
            let item = translations::TranslationRequestItemInput {
                producer_ref: "feed.smart:announcement:bad".to_owned(),
                kind: "announcement_smart".to_owned(),
                variant: "feed_card".to_owned(),
                entity_id: "not-a-discussion-key".to_owned(),
                target_lang: "zh-CN".to_owned(),
                max_wait_ms: 500,
                source_blocks: Vec::new(),
                target_slots: Vec::new(),
            };
            sqlx::query(
                "UPDATE public.repo_releases SET body = 'Added nested virtualization support.' WHERE release_id = 42",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.repo_releases (release_id, repo_id, html_url, tag_name, name, body, updated_at) VALUES (43, 7, 'https://github.com/acme/demo/releases/tag/v43', 'v43', 'v43', 'Fixed a startup crash on Windows.', '2026-11-24T00:00:00Z')",
            )
            .execute(&pool)
            .await?;
            let release_item_42 = translations::TranslationRequestItemInput {
                producer_ref: "feed.smart:release:42".to_owned(),
                kind: "release_smart".to_owned(),
                variant: "feed_card".to_owned(),
                entity_id: "42".to_owned(),
                target_lang: "zh-CN".to_owned(),
                max_wait_ms: 500,
                source_blocks: Vec::new(),
                target_slots: vec!["title_zh".to_owned(), "body_md".to_owned()],
            };
            let release_item_43 = translations::TranslationRequestItemInput {
                producer_ref: "feed.smart:release:43".to_owned(),
                kind: "release_smart".to_owned(),
                variant: "feed_card".to_owned(),
                entity_id: "43".to_owned(),
                target_lang: "zh-CN".to_owned(),
                max_wait_ms: 500,
                source_blocks: Vec::new(),
                target_slots: vec!["title_zh".to_owned(), "body_md".to_owned()],
            };
            let request_items = vec![item, release_item_42.clone(), release_item_43.clone()];
            let request_ids = std::collections::HashMap::new();
            let announcement_sources = std::collections::HashMap::new();
            let batch = crate::postgres_server::ResolveBatch {
                user_id: "user-1",
                overlay,
                request_ids: &request_ids,
                announcement_sources: &announcement_sources,
                retry_on_error: false,
                fallback_model: "m1",
            };
            let body = crate::postgres_server::resolve_translation_items(
                &pool,
                &request_items,
                &batch,
            )
            .await?;
            assert!(body.get("resolved").is_none());
            let items = body["items"].as_array().expect("items array");
            assert_eq!(items.len(), 3, "one request item must produce one result");
            assert_eq!(
                items[0]["status"], "missing",
                "an absent announcement source keeps the original text"
            );
            let release_result = items
                .iter()
                .find(|item| item["producer_ref"] == "feed.smart:release:42")
                .expect("the release item is resolved");
            assert_eq!(release_result["status"], "queued");
            assert_eq!(release_result["kind"], "release_smart");
            let release_43 = items
                .iter()
                .find(|item| item["producer_ref"] == "feed.smart:release:43")
                .expect("the second release item is resolved");
            assert_eq!(release_43["status"], "queued");

            // Fail both release works. The batched retry must requeue both,
            // proving the multi-item state read hits every requested identity.
            for release_id in ["42", "43"] {
                let work_item_id: String = sqlx::query_scalar(
                    "SELECT id FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND variant = 'smart_public'",
                )
                .bind(release_id)
                .fetch_one(&pool)
                .await?;
                sqlx::query(
                    "UPDATE public.content_work_items SET status = 'failed', failure_class = 'rate_limited' WHERE id = $1",
                )
                .bind(&work_item_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, created_at) VALUES ($1, $2, 1, 'initial', 'attempt_completed', 'failed', 'rate_limited', '上游请求被限流', 'rate_limited', 1, now()::text)",
                )
                .bind(local_id::generate_local_id())
                .bind(&work_item_id)
                .execute(&pool)
                .await?;
            }
            let retried = crate::postgres_server::resolve_translation_items(
                &pool,
                &[release_item_42, release_item_43],
                &crate::postgres_server::ResolveBatch {
                    user_id: "user-1",
                    overlay,
                    request_ids: &request_ids,
                    announcement_sources: &announcement_sources,
                    retry_on_error: true,
                    fallback_model: "m1",
                },
            )
            .await?;
            let retried_items = retried["items"].as_array().expect("items array");
            assert_eq!(retried_items.len(), 2);
            for result in retried_items {
                assert_eq!(result["status"], "queued");
            }
            let work_items: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)::bigint FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id IN ('42', '43') AND pipeline = 'polishing' AND variant = 'smart_public'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(work_items, 2, "batched polling must not admit duplicates");
            Ok(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// Puts every routed model into its backoff, the state a provider outage
    /// leaves behind: `route_candidates` excludes all of them while the
    /// persisted route is untouched.
    async fn back_off_every_model(pool: &sqlx::PgPool, models: &[&str]) -> anyhow::Result<()> {
        for model in models {
            sqlx::query(
                "INSERT INTO public.llm_model_health (model, relevant_failure_count, cooldown_until, last_failure_class, created_at, updated_at) VALUES ($1, 1, now() + interval '10 seconds', 'configuration', now(), now()) ON CONFLICT (model) DO UPDATE SET relevant_failure_count = excluded.relevant_failure_count, cooldown_until = excluded.cooldown_until, last_failure_class = excluded.last_failure_class, updated_at = now()",
            )
            .bind(model)
            .execute(pool)
            .await?;
        }
        Ok(())
    }

    /// An operator saving the runtime configuration clears every model backoff.
    async fn clear_model_backoffs(pool: &sqlx::PgPool) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE public.llm_model_health SET relevant_failure_count = 0, cooldown_until = NULL, updated_at = now()",
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn insert_queued_work(
        pool: &sqlx::PgPool,
        id: &str,
        fingerprint: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, created_at, updated_at) VALUES ($1, 'release', '42', 'polishing', 'smart_public', 'zh-CN', 'source', $2, 'postgres-default', '{}', $3, 'queued', 0, now()::text, now()::text)",
        )
        .bind(id)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(fingerprint)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// (b) A claim must not spend an attempt on a route that cannot be called.
    /// While every routed model is backing off the item stays queued with its
    /// attempt count untouched; once a model is callable it is claimable.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn claim_waits_while_every_routed_model_is_backing_off() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            insert_queued_work(&pool, "claim-work", "fingerprint").await?;

            back_off_every_model(&pool, &["m1"]).await?;
            assert!(
                claim_next(&pool, "m1").await?.is_none(),
                "a fully backed-off route must not be claimed"
            );
            let untouched: (String, i32) = sqlx::query_as(
                "SELECT status, attempt_count FROM public.content_work_items WHERE id = 'claim-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                untouched,
                ("queued".to_owned(), 0),
                "a skipped claim spends no attempt and records no start"
            );
            let events: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_attempt_events WHERE work_item_id = 'claim-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(events, 0, "no attempt events may be written");

            clear_model_backoffs(&pool).await?;
            let claim = claim_next(&pool, "m1")
                .await?
                .expect("a callable route claims the queued work");
            assert_eq!(claim.work.id, "claim-work");
            assert_eq!(claim.work.attempt_count, 1);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// (d) Recovery must key on whether a model can be called now, not on
    /// whether the persisted route changed. A backoff changes no persisted
    /// route, so this is the exact case the fingerprint comparison missed.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn recovery_requeues_once_a_model_became_callable_again() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let live_route_fingerprint = configuration_fingerprint(&["m1".to_owned()]);
            // Production shape: the stored fingerprint already equals the live
            // route, so the old `<>` predicate matched nothing.
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, failure_class, created_at, updated_at) VALUES ('blocked-work', 'release', '42', 'polishing', 'smart_public', 'zh-CN', 'source', $1, 'postgres-default', '{}', $2, 'blocked_config', 1, 'configuration', now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&live_route_fingerprint)
            .execute(&pool)
            .await?;

            // Still backing off: nothing may be requeued.
            back_off_every_model(&pool, &["m1"]).await?;
            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                0,
                "a backed-off route must not requeue work it cannot serve"
            );
            let still_blocked: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE id = 'blocked-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(still_blocked, "blocked_config");

            // Health cleared, route text unchanged: the fingerprint still
            // equals the live route, and the row must now be released.
            clear_model_backoffs(&pool).await?;
            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                1,
                "a callable route resumes work that was blocked waiting for one"
            );
            let resumed: (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'blocked-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(resumed.0, "queued");
            assert_eq!(resumed.1, None, "the block reason is cleared on resume");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// (d), loop bound: an attempt the provider actually rejected must wait for a
    /// route edit. Only a 401/403 backs a model off, so a 400-class rejection
    /// leaves the route callable; without the admission check the sweep would
    /// retry it every tick.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn recovery_does_not_retry_a_model_rejected_attempt() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let live_route_fingerprint = configuration_fingerprint(&["m1".to_owned()]);
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, failure_class, created_at, updated_at) VALUES ('rejected-work', 'release', '42', 'polishing', 'smart_public', 'zh-CN', 'source', $1, 'postgres-default', '{}', $2, 'blocked_config', 1, 'configuration', now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&live_route_fingerprint)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_provider_admissions (id, attempt_event_id, work_item_id, attempt_no, call_ordinal, relation_role, source_hash, admitted_at) VALUES ('admission-1', 'event-1', 'rejected-work', 1, 0, 'primary', 'source', now()::text)",
            )
            .execute(&pool)
            .await?;

            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                0,
                "an upstream verdict is not recovered by the sweep timer"
            );

            // A genuine route edit still re-probes it.
            sqlx::query(
                "UPDATE public.admin_runtime_settings SET llm_models_json = '[\"m1\",\"m2\"]' WHERE id = 1",
            )
            .execute(&pool)
            .await?;
            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                1,
                "a route edit re-probes work the previous route rejected"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// A blocking attempt that already recorded a successful provider call still
    /// waits for an operator when it ended on a credential verdict: the release
    /// arm keys on the provider answer, the disposition keeps the row parked.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn recovery_keeps_a_credential_block_that_had_a_provider_answer() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let live_route_fingerprint = configuration_fingerprint(&["m1".to_owned()]);
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, failure_class, created_at, updated_at) VALUES ('credential-work', 'release', '42', 'polishing', 'smart_public', 'zh-CN', 'source', $1, 'postgres-default', '{}', $2, 'blocked_config', 1, 'configuration', now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&live_route_fingerprint)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, failure_class, retry_disposition, created_at) VALUES ('credential-start', 'credential-work', 1, 'initial', 'attempt_started', NULL, NULL, NULL, now()::text), ('credential-completed', 'credential-work', 1, 'initial', 'attempt_completed', 'failed', 'configuration', 'credential', now()::text)",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_provider_admissions (id, attempt_event_id, work_item_id, attempt_no, call_ordinal, relation_role, source_hash, admitted_at) VALUES ('credential-admission', 'credential-start', 'credential-work', 1, 0, 'primary', 'source', now()::text)",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, created_at) VALUES ('credential-call', 'credential-start', 'provider-answered', 'm1', 'succeeded', now()::text)",
            )
            .execute(&pool)
            .await?;

            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                0,
                "a credential verdict keeps the item for an operator"
            );
            let status: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE id = 'credential-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(status, "blocked_config");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// An attempt that already received a provider answer is not waiting for an
    /// operator, so a callable route releases it even with an unchanged
    /// fingerprint.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn recovery_releases_a_block_that_reached_a_provider() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let live_route_fingerprint = configuration_fingerprint(&["m1".to_owned()]);
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, failure_class, created_at, updated_at) VALUES ('answered-work', 'release', '42', 'polishing', 'smart_public', 'zh-CN', 'source', $1, 'postgres-default', '{}', $2, 'blocked_config', 1, 'configuration', now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&live_route_fingerprint)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, created_at) VALUES ('answered-start', 'answered-work', 1, 'initial', 'attempt_started', now()::text)",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_provider_admissions (id, attempt_event_id, work_item_id, attempt_no, call_ordinal, relation_role, source_hash, admitted_at) VALUES ('answered-admission', 'answered-start', 'answered-work', 1, 0, 'primary', 'source', now()::text)",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, created_at) VALUES ('answered-call', 'answered-start', 'provider-answered', 'm1', 'succeeded', now()::text)",
            )
            .execute(&pool)
            .await?;

            assert_eq!(
                unblock_reconfigured_work(&pool, "m1").await?,
                1,
                "a block recorded after a provider answer waits for no operator"
            );
            let resumed: (String, Option<String>) = sqlx::query_as(
                "SELECT status, failure_class FROM public.content_work_items WHERE id = 'answered-work'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(resumed.0, "queued");
            assert_eq!(resumed.1, None);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// Insert a Release whose published text states a change, so admission
    /// offers it the full `smart` + both reading variants.
    async fn insert_changed_release(
        pool: &sqlx::PgPool,
        release_id: i64,
        tag: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO public.repo_releases (release_id, repo_id, html_url, tag_name, name, body, updated_at) VALUES ($1, 7, $2, $3, $4, $5, '2026-11-24T00:00:00Z')",
        )
        .bind(release_id)
        .bind(format!("https://github.com/acme/demo/releases/tag/{tag}"))
        .bind(tag)
        .bind(tag)
        .bind("- 每轮最多处理 10 批，此前为 5 批")
        .execute(pool)
        .await?;
        Ok(())
    }

    async fn polished_variants(
        pool: &sqlx::PgPool,
        release_id: i64,
    ) -> anyhow::Result<Vec<String>> {
        let mut variants: Vec<String> = sqlx::query_scalar(
            "SELECT variant FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = $1 AND pipeline = 'polishing' AND status NOT IN ('cancelled', 'superseded') ORDER BY variant",
        )
        .bind(release_id.to_string())
        .fetch_all(pool)
        .await?;
        variants.sort();
        Ok(variants)
    }

    /// The cap bounds Releases, not inserted variant rows. With more Releases
    /// than the cap, every considered Release must carry its complete variant
    /// set and the drop must happen at a Release boundary.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn polish_cap_counts_releases_and_keeps_each_variant_set_whole() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let total = POLISH_ADMISSION_CAP + 5;
            let ids: Vec<i64> = (0..total).map(|index| 9_000 + index as i64).collect();
            for (index, id) in ids.iter().enumerate() {
                insert_changed_release(&pool, *id, &format!("v{index}")).await?;
            }

            let admitted = admit_release_polish(&pool, &ids, "m1", false).await?;
            assert_eq!(
                admitted,
                POLISH_ADMISSION_CAP * 2,
                "the cap bounds Releases, so the full considered batch inserts both reading variants each"
            );

            // Considered Releases each have both variants; the rest have
            // nothing. A variant-counting cap would leave the last considered
            // Release with a partial set instead.
            for id in ids.iter().take(POLISH_ADMISSION_CAP) {
                let variants = polished_variants(&pool, *id).await?;
                assert_eq!(
                    variants,
                    vec!["smart_authorized", "smart_public"],
                    "considered Release {id} must keep its whole variant set"
                );
            }
            for id in &ids[POLISH_ADMISSION_CAP..] {
                assert!(
                    polished_variants(&pool, *id).await?.is_empty(),
                    "Release {id} past the cap is dropped whole, not partially admitted"
                );
            }

            // The dropped count is Releases, not rows: the gap is
            // `total - POLISH_ADMISSION_CAP` Releases, not 2 * that many variants.
            let admitted_releases: i64 = sqlx::query_scalar(
                "SELECT COUNT(DISTINCT canonical_resource_id) FROM public.content_work_items WHERE pipeline = 'polishing'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(admitted_releases, POLISH_ADMISSION_CAP as i64);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// An outstanding legacy summary must not block the reading variants, and
    /// the retirement must leave it superseded rather than extend it.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn polish_retires_legacy_summary_and_admits_reading_variants() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            insert_changed_release(&pool, 9_100, "v1").await?;

            // Admit only `smart`, the shape a cap-truncated Release is left in.
            let base = {
                let row = sqlx::query(
                    "SELECT repo_id, html_url, tag_name, name, body, updated_at, detected_at FROM public.repo_releases WHERE release_id = 9_100",
                )
                .fetch_one(&pool)
                .await?;
                let repo_id: i64 = row.try_get("repo_id")?;
                let html_url: String = row.try_get("html_url")?;
                let tag_name: String = row.try_get("tag_name")?;
                let name: Option<String> = row.try_get("name")?;
                let body: Option<String> = row.try_get("body")?;
                let observed_at: Option<String> = row.try_get("updated_at")?;
                let repo_identity =
                    crate::postgres_content_overlay::release_repo_identity(&html_url, repo_id);
                release_polish_source_blocks(
                    &repo_identity,
                    &tag_name,
                    name.as_deref().unwrap_or(&tag_name),
                    body.as_deref().unwrap_or_default(),
                    observed_at.as_deref(),
                    "tiebreak",
                )
            };
            let item = release_polish_item(9_100, "smart", &base);
            let fingerprint = configuration_fingerprint(&["m1".to_owned()]);
            let inserted = admit_polish_variant(
                &pool,
                9_100,
                "smart",
                &item,
                ReleaseAdmission {
                    revision: ReleaseRevision {
                        observed_at: None,
                        tiebreak: "tiebreak",
                    },
                    fingerprint: &fingerprint,
                    token_estimate: 16,
                    active_scope: ActiveScope::Variant,
                },
            )
            .await?;
            assert_eq!(inserted, 1, "the truncated Release starts with smart only");
            assert_eq!(polished_variants(&pool, 9_100).await?, vec!["smart"]);

            // The retirement is not scoped to admission: a row left queued by an
            // earlier deployment is not claimable, while a live reading variant
            // is. The control row is newer, so ordering alone would not explain
            // which row the claim takes.
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, created_at, updated_at) VALUES ('control-work', 'release', '9101', 'polishing', 'smart_public', 'zh-CN', 'control', $1, 'postgres-default', '{}', 'fingerprint', 'queued', 0, now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .execute(&pool)
            .await?;
            let claimed = claim_next(&pool, "m1")
                .await?
                .expect("a live reading variant stays claimable");
            assert_eq!(claimed.work.id, "control-work");
            let untouched: (String, i32) = sqlx::query_as(
                "SELECT status, attempt_count FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '9100' AND pipeline = 'polishing' AND variant = 'smart'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                untouched,
                ("queued".to_owned(), 0),
                "the retired summary is never claimed"
            );

            // The sweep is global rather than batch-scoped, and an announcement
            // keeps its own single-summary variant.
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, created_at, updated_at) VALUES ('announcement-summary', 'announcement', 'acme/demo#7', 'polishing', 'smart', 'zh-CN', 'announcement', $1, 'postgres-default', '{}', 'fingerprint', 'queued', 0, now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .execute(&pool)
            .await?;
            // A published summary and a failed one are the audit facts the
            // retirement keeps: only a state that could still run is ended.
            sqlx::query(
                "INSERT INTO public.content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, failure_class, finished_at, created_at, updated_at) VALUES ('ready-summary', 'release', '9102', 'polishing', 'smart', 'zh-CN', 'ready', $1, 'postgres-default', '{}', 'fingerprint', 'ready', 1, NULL, now()::text, now()::text, now()::text), ('failed-summary', 'release', '9103', 'polishing', 'smart', 'zh-CN', 'failed', $1, 'postgres-default', '{}', 'fingerprint', 'failed', 1, 'provider', now()::text, now()::text, now()::text)",
            )
            .bind(GLOBAL_PROTOCOL_VERSION)
            .execute(&pool)
            .await?;
            assert_eq!(
                retire_legacy_release_smart_work(&pool).await?,
                1,
                "only the retired Release summary is superseded"
            );
            assert_eq!(
                retire_legacy_release_smart_work(&pool).await?,
                0,
                "the sweep is idempotent"
            );
            let terminal: Vec<(String, String, Option<String>, bool)> = sqlx::query_as(
                "SELECT id, status, failure_class, finished_at IS NOT NULL FROM public.content_work_items WHERE id IN ('failed-summary', 'ready-summary') ORDER BY id",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                terminal,
                vec![
                    (
                        "failed-summary".to_owned(),
                        "failed".to_owned(),
                        Some("provider".to_owned()),
                        true,
                    ),
                    ("ready-summary".to_owned(), "ready".to_owned(), None, true),
                ],
                "terminal summaries stay untouched audit facts"
            );
            let announcement_status: String = sqlx::query_scalar(
                "SELECT status FROM public.content_work_items WHERE id = 'announcement-summary'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                announcement_status, "queued",
                "an announcement summary is not retired"
            );

            // The next sync admits the reading variants for the same Release.
            let admitted = admit_release_polish(&pool, &[9_100], "m1", false).await?;
            assert_eq!(admitted, 2, "both reading variants are admitted");
            assert_eq!(
                polished_variants(&pool, 9_100).await?,
                vec!["smart_authorized", "smart_public"],
                "the reading variants replace the retired summary"
            );
            let retired: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_work_items WHERE canonical_resource_type = 'release' AND canonical_resource_id = '9100' AND pipeline = 'polishing' AND variant = 'smart' AND status = 'superseded'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(retired, 1, "the outstanding summary is retired, not extended");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }

    /// The brief document hash is the identity the worker and the reader both
    /// derive: identical input must hash identically and any edit, or a different
    /// brief, must move it.
    #[test]
    fn brief_polish_source_hash_is_stable_and_content_scoped() {
        let document = "# 今日简报\n\n- 新增了内容润色流水线\n";
        assert_eq!(
            brief_polish_source_hash("brief-1", document),
            brief_polish_source_hash("brief-1", document)
        );
        assert_ne!(
            brief_polish_source_hash("brief-1", document),
            brief_polish_source_hash("brief-1", "# 今日简报\n")
        );
        assert_ne!(
            brief_polish_source_hash("brief-1", document),
            brief_polish_source_hash("brief-2", document),
            "the brief id is part of the polishing identity"
        );
    }

    /// A brief is admitted once per source hash and never reopens a terminal
    /// row; until the worker publishes, the reader reports no document.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_brief_polish_admission_is_idempotent() -> anyhow::Result<()> {
        let (admin, pool, database, _) = create_admission_database().await?;
        let result = async {
            let document = "# 今日简报\n\n- 新增了内容润色流水线\n";
            let hash = admit_brief_polish_request(&pool, "brief-1", document, "m1")
                .await?
                .expect("a configured route admits the brief");
            assert_eq!(
                admit_brief_polish_request(&pool, "brief-1", document, "m1")
                    .await?
                    .as_deref(),
                Some(hash.as_str())
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)::bigint FROM public.content_work_items WHERE canonical_resource_type = 'brief' AND canonical_resource_id = 'brief-1' AND pipeline = 'brief_polishing'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1, "the same source hash is admitted once");

            // Queued work and a hash that was never admitted both have no
            // document to read.
            assert!(
                read_brief_polish_document(&pool, "brief-1", &hash)
                    .await?
                    .is_none()
            );
            assert!(
                read_brief_polish_document(&pool, "brief-1", "unadmitted")
                    .await?
                    .is_none()
            );

            // A published projection is readable through the exact identity, and
            // the admission then stops inserting work for it.
            let work_item_id: String = sqlx::query_scalar(
                "SELECT id FROM public.content_work_items WHERE canonical_resource_id = 'brief-1' AND pipeline = 'brief_polishing'",
            )
            .fetch_one(&pool)
            .await?;
            let identity = ContentWorkIdentity {
                canonical_resource_type: "brief".to_owned(),
                canonical_resource_id: "brief-1".to_owned(),
                pipeline: BRIEF_POLISH_PIPELINE.to_owned(),
                variant: BRIEF_POLISH_VARIANT.to_owned(),
                target_lang: TARGET_LANG.to_owned(),
                source_hash: hash.clone(),
                protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
            };
            let identity_id = crate::content_source_identity::identity_id_for(&identity)?;
            sqlx::query(
                "INSERT INTO public.content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ($1, $2, $2, NULL, $3, now()::text, now()::text)",
            )
            .bind(&identity_id)
            .bind(&work_item_id)
            .bind(json!({ "document_markdown": "# 今日简报（润色后）\n" }).to_string())
            .execute(&pool)
            .await?;
            assert_eq!(
                read_brief_polish_document(&pool, "brief-1", &hash).await?,
                Some("# 今日简报（润色后）\n".to_owned())
            );

            // The short-circuit the comment above promises: with the projection
            // current, admitting the same document resolves the identity and
            // inserts nothing.
            assert_eq!(
                admit_brief_polish_request(&pool, "brief-1", document, "m1")
                    .await?
                    .as_deref(),
                Some(hash.as_str()),
                "an admitted identity still resolves to its source hash"
            );
            let after_projection: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.content_work_items WHERE canonical_resource_id = 'brief-1' AND pipeline = 'brief_polishing'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                after_projection, 1,
                "a published projection stops admitting new work"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        drop_admission_database(&admin, pool, &database).await?;
        result
    }
}
