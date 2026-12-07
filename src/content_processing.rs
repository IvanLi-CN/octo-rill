use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Error as SqlxError, QueryBuilder, Row, Sqlite, SqlitePool, Transaction};
use tokio::{task::JoinSet, time::sleep};
use tracing::{debug, warn};

use crate::{
    ai, api, content_identity_upgrade,
    error::ApiError,
    local_id,
    sqlite_write::{
        is_sqlite_background_admission_error, is_sqlite_database_error,
        is_sqlite_write_deadline_error,
    },
    state::AppState,
    translations,
    worker_backoff::{ClaimAdmission, ClaimAdmissionResult, WorkerBackoff},
};
use tower_sessions::Session;

static CONTENT_CLAIM_ADMISSION: ClaimAdmission = ClaimAdmission::new();

/// Wake the global content scheduler after an asynchronous evidence snapshot
/// becomes publishable. The evidence worker only updates durable state; this
/// notification is an in-process optimization and is safe to lose on restart.
pub fn wake_global_scheduler() {
    CONTENT_CLAIM_ADMISSION.wake();
}
#[cfg(test)]
static CONTENT_CLAIM_TEST_SERIALIZER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentProcessingMode {
    Legacy,
    RollbackFreeze,
    Global,
}

pub const CONTENT_PROCESSING_MIGRATION_VERSION: i64 = 78;

#[derive(Debug, Clone, Copy)]
pub struct ContentProcessingTransitionError {
    pub mode: ContentProcessingMode,
}

impl std::fmt::Display for ContentProcessingTransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "content processing is temporarily frozen in {} mode",
            self.mode.as_str()
        )
    }
}

impl std::error::Error for ContentProcessingTransitionError {}

pub fn transition_error(mode: ContentProcessingMode) -> anyhow::Error {
    anyhow::Error::new(ContentProcessingTransitionError { mode })
}

pub fn api_error_from_anyhow(error: anyhow::Error) -> ApiError {
    if let Some(transition) = error.downcast_ref::<ContentProcessingTransitionError>() {
        return ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "content_processing_transition",
            "content processing is temporarily frozen; poll the request status before retrying",
        )
        .with_details(json!({
            "mode": transition.mode.as_str(),
            "request_id": Value::Null,
            "work_item_id": Value::Null,
            "poll_url": Value::Null,
        }));
    }
    ApiError::internal(error)
}

impl ContentProcessingMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::RollbackFreeze => "rollback_freeze",
            Self::Global => "global",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "legacy" => Ok(Self::Legacy),
            "rollback_freeze" => Ok(Self::RollbackFreeze),
            "global" => Ok(Self::Global),
            other => anyhow::bail!("invalid content processing mode: {other}"),
        }
    }
}

pub async fn current_mode(pool: &SqlitePool) -> Result<ContentProcessingMode> {
    let mode = match sqlx::query_scalar::<_, String>(
        "SELECT mode FROM content_processing_control WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    {
        Ok(mode) => mode,
        Err(SqlxError::Database(error)) if error.message().contains("no such table") => {
            let migration_table_exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
            )
            .fetch_one(pool)
            .await?
                > 0;
            let migration_applied = migration_table_exists
                && sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?",
                )
                .bind(CONTENT_PROCESSING_MIGRATION_VERSION)
                .fetch_optional(pool)
                .await?
                .unwrap_or(0)
                    > 0;
            if migration_applied {
                anyhow::bail!("content processing control table is missing after migration 0078");
            }
            return Ok(ContentProcessingMode::Legacy);
        }
        Err(error) => return Err(error).context("failed to load content processing mode"),
    };
    mode.as_deref()
        .map(ContentProcessingMode::parse)
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("content processing control row is missing"))
}

pub async fn ensure_legacy_writer(pool: &SqlitePool) -> Result<(), ApiError> {
    let mode = current_mode(pool).await.map_err(ApiError::internal)?;
    if mode == ContentProcessingMode::Legacy {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "content_processing_transition",
        format!(
            "content processing is controlled by mode {}; poll the request status before retrying",
            mode.as_str()
        ),
    )
    .with_details(json!({
        "mode": mode.as_str(),
        "request_id": Value::Null,
        "work_item_id": Value::Null,
        "poll_url": Value::Null,
    })))
}

pub(crate) async fn legacy_writer_route(
    state: &AppState,
) -> Result<Option<tokio::sync::OwnedRwLockReadGuard<()>>, ApiError> {
    let guard = state.sqlite_writer.acquire_content_mode_read().await;
    match current_mode(&state.pool)
        .await
        .map_err(ApiError::internal)?
    {
        ContentProcessingMode::Legacy => Ok(Some(guard)),
        ContentProcessingMode::RollbackFreeze | ContentProcessingMode::Global => Ok(None),
    }
}

pub(crate) async fn acquire_content_mode_transition_guard(
    state: &AppState,
) -> tokio::sync::OwnedRwLockWriteGuard<()> {
    state.sqlite_writer.acquire_content_mode_write().await
}

pub async fn ensure_legacy_writer_runtime(pool: &SqlitePool) -> Result<bool> {
    Ok(current_mode(pool).await? == ContentProcessingMode::Legacy)
}

/// Re-check the writer mode after a serialized write transaction has started.
/// The migration is additive, so a pre-0078 database is treated as legacy.
pub async fn legacy_mode_in_transaction(tx: &mut Transaction<'_, Sqlite>) -> Result<bool> {
    let mode = match sqlx::query_scalar::<_, String>(
        "SELECT mode FROM content_processing_control WHERE id = 1",
    )
    .fetch_optional(&mut **tx)
    .await
    {
        Ok(mode) => mode,
        Err(SqlxError::Database(error)) if error.message().contains("no such table") => {
            let migration_table_exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
            )
            .fetch_one(&mut **tx)
            .await?
                > 0;
            let migration_applied = migration_table_exists
                && sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?",
                )
                .bind(CONTENT_PROCESSING_MIGRATION_VERSION)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0)
                    > 0;
            if migration_applied {
                anyhow::bail!("content processing control table is missing after migration 0078");
            }
            return Ok(true);
        }
        Err(error) => return Err(error.into()),
    };
    if mode.is_none() {
        let migration_table_exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_one(&mut **tx)
        .await?
            > 0;
        let migration_applied = migration_table_exists
            && sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM _sqlx_migrations WHERE version = ?",
            )
            .bind(CONTENT_PROCESSING_MIGRATION_VERSION)
            .fetch_optional(&mut **tx)
            .await?
            .unwrap_or(0)
                > 0;
        if migration_applied {
            anyhow::bail!("content processing control row is missing after migration 0078");
        }
    }
    Ok(mode
        .as_deref()
        .map(ContentProcessingMode::parse)
        .transpose()?
        .is_none_or(|mode| mode == ContentProcessingMode::Legacy))
}

async fn ensure_global_mode_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
) -> Result<(), ApiError> {
    let repaired = sqlx::query(
        "UPDATE content_processing_control SET mode = 'global', switch_token = 'online-admission-repair', updated_at = CURRENT_TIMESTAMP WHERE id = 1 AND mode IN ('legacy', 'rollback_freeze')",
    )
    .execute(&mut **tx)
    .await
    .map_err(ApiError::internal)?
    .rows_affected();
    if repaired == 1 {
        return Ok(());
    }
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut **tx)
            .await
            .map_err(ApiError::internal)?;
    if mode.as_deref() == Some(ContentProcessingMode::Global.as_str()) {
        return Ok(());
    }
    Err(ApiError::internal(anyhow!(
        "content processing mode cannot be admitted as global: {mode:?}"
    )))
}

#[allow(dead_code)]
pub async fn transition_to_global(pool: &SqlitePool, switch_token: &str) -> Result<bool> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin content mode transition")?;
    let changed = transition_to_global_in_transaction(&mut tx, switch_token).await?;
    tx.commit()
        .await
        .context("failed to commit content mode transition")?;
    Ok(changed)
}

pub async fn transition_to_global_state(state: &AppState, switch_token: &str) -> Result<bool> {
    let _content_mode_guard = acquire_content_mode_transition_guard(state).await;
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_cutover")
        .await
        .context("failed to begin serialized content mode transition")?;
    let changed =
        transition_to_global_in_transaction(tx.as_transaction_mut(), switch_token).await?;
    tx.commit()
        .await
        .context("failed to commit content mode transition")?;
    Ok(changed)
}

pub async fn transition_to_rollback_freeze_state(
    state: &AppState,
    switch_token: &str,
) -> Result<bool> {
    let _content_mode_guard = acquire_content_mode_transition_guard(state).await;
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_freeze")
        .await
        .context("failed to begin serialized content freeze")?;
    let changed =
        transition_to_rollback_freeze_in_transaction(tx.as_transaction_mut(), switch_token).await?;
    tx.commit()
        .await
        .context("failed to commit content freeze")?;
    Ok(changed)
}

async fn transition_to_rollback_freeze_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    switch_token: &str,
) -> Result<bool> {
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut **tx)
            .await?;
    if mode.as_deref() != Some(ContentProcessingMode::Legacy.as_str()) {
        return Ok(false);
    }
    for table in ["translation_batches", "translation_work_items"] {
        let table_exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(&mut **tx)
        .await?
            > 0;
        if table_exists {
            let active = sqlx::query_scalar::<_, i64>(&format!(
                "SELECT COUNT(*) FROM {table} WHERE status NOT IN ('completed', 'failed')"
            ))
            .fetch_one(&mut **tx)
            .await?;
            if active > 0 {
                return Ok(false);
            }
        }
    }
    let changed = sqlx::query(
        "UPDATE content_processing_control SET mode = 'rollback_freeze', switch_token = ?, updated_at = CURRENT_TIMESTAMP WHERE id = 1 AND mode = 'legacy'",
    )
    .bind(switch_token)
    .execute(&mut **tx)
    .await
    .context("failed to transition content processing into freeze")?
    .rows_affected()
        == 1;
    Ok(changed)
}

async fn transition_to_global_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    switch_token: &str,
) -> Result<bool> {
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut **tx)
            .await?;
    if mode.as_deref() != Some(ContentProcessingMode::RollbackFreeze.as_str()) {
        return Ok(false);
    }
    for table in ["translation_batches", "translation_work_items"] {
        let table_exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(&mut **tx)
        .await?
            > 0;
        if table_exists {
            let active = sqlx::query_scalar::<_, i64>(&format!(
                "SELECT COUNT(*) FROM {table} WHERE status NOT IN ('completed', 'failed')"
            ))
            .fetch_one(&mut **tx)
            .await?;
            if active > 0 {
                return Ok(false);
            }
        }
    }
    record_legacy_observations(tx).await?;
    let changed = sqlx::query(
        "UPDATE content_processing_control SET mode = 'global', switch_token = ?, updated_at = CURRENT_TIMESTAMP WHERE id = 1 AND mode = 'rollback_freeze'",
    )
    .bind(switch_token)
    .execute(&mut **tx)
    .await
        .context("failed to transition content processing mode")?
        .rows_affected()
        == 1;
    Ok(changed)
}

async fn record_legacy_observations(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    crate::online_migrations::ensure_legacy_observation_identity_schema(tx).await?;
    let has_ai_translations = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ai_translations'",
    )
    .fetch_one(&mut **tx)
    .await?
        > 0;
    if has_ai_translations {
        sqlx::query(
            "INSERT OR IGNORE INTO content_legacy_observations (id, legacy_table, legacy_primary_key, legacy_source_hash, canonical_resource_type, canonical_resource_id, pipeline, classification, observation_basis_json, observed_at) SELECT 'legacy-cache-' || id || '-' || source_hash, 'ai_translations', id, source_hash, CASE WHEN entity_type LIKE 'release%' THEN 'release' WHEN entity_type LIKE 'announcement%' THEN 'announcement' WHEN entity_type IN ('notification', 'notification_smart') THEN 'notification' ELSE NULL END, entity_id, CASE WHEN entity_type LIKE '%smart' THEN 'polishing' ELSE 'translation' END, CASE WHEN status = 'ready' AND (NULLIF(trim(title), '') IS NOT NULL OR NULLIF(trim(summary), '') IS NOT NULL) THEN 'legacy_cached' ELSE 'legacy_conflict' END, '{\"source\":\"ai_translations\",\"status\":\"' || replace(status, '\"', '') || '\",\"source_hash\":\"' || replace(source_hash, '\"', '') || '\"}' , CURRENT_TIMESTAMP FROM ai_translations",
        )
        .execute(&mut **tx)
        .await?;
    }

    let has_translation_work_items = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'translation_work_items'",
    )
    .fetch_one(&mut **tx)
    .await?
        > 0;
    if has_translation_work_items {
        let query = if has_ai_translations {
            "INSERT OR IGNORE INTO content_legacy_observations (id, legacy_table, legacy_primary_key, legacy_source_hash, canonical_resource_type, canonical_resource_id, pipeline, classification, observation_basis_json, observed_at) SELECT 'legacy-work-' || w.id || '-' || w.source_hash, 'translation_work_items', w.id, w.source_hash, CASE WHEN w.kind LIKE 'release%' THEN 'release' WHEN w.kind LIKE 'announcement%' THEN 'announcement' WHEN w.kind IN ('notification', 'notification_smart') THEN 'notification' ELSE NULL END, w.entity_id, CASE WHEN w.kind LIKE '%smart' THEN 'polishing' ELSE 'translation' END, CASE WHEN w.status = 'completed' AND COALESCE(w.result_status, '') = 'ready' AND EXISTS (SELECT 1 FROM ai_translations c WHERE c.user_id = w.scope_user_id AND c.entity_id = w.entity_id AND c.lang = w.target_lang AND c.source_hash = w.source_hash AND c.status = 'ready' AND (NULLIF(trim(c.title), '') IS NOT NULL OR NULLIF(trim(c.summary), '') IS NOT NULL)) THEN 'legacy_cached' ELSE 'legacy_conflict' END, '{\"source\":\"translation_work_items\",\"status\":\"' || replace(COALESCE(w.status, ''), '\"', '') || '\",\"source_hash\":\"' || replace(COALESCE(w.source_hash, ''), '\"', '') || '\"}' , CURRENT_TIMESTAMP FROM translation_work_items w"
        } else {
            "INSERT OR IGNORE INTO content_legacy_observations (id, legacy_table, legacy_primary_key, legacy_source_hash, canonical_resource_type, canonical_resource_id, pipeline, classification, observation_basis_json, observed_at) SELECT 'legacy-work-' || w.id || '-' || w.source_hash, 'translation_work_items', w.id, w.source_hash, CASE WHEN w.kind LIKE 'release%' THEN 'release' WHEN w.kind LIKE 'announcement%' THEN 'announcement' WHEN w.kind IN ('notification', 'notification_smart') THEN 'notification' ELSE NULL END, w.entity_id, CASE WHEN w.kind LIKE '%smart' THEN 'polishing' ELSE 'translation' END, 'legacy_conflict', '{\"source\":\"translation_work_items\",\"status\":\"' || replace(COALESCE(w.status, ''), '\"', '') || '\",\"source_hash\":\"' || replace(COALESCE(w.source_hash, ''), '\"', '') || '\"}' , CURRENT_TIMESTAMP FROM translation_work_items w"
        };
        sqlx::query(query).execute(&mut **tx).await?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct CutoverRequest {
    pub switch_token: String,
}

pub async fn admin_cutover(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(request): Json<CutoverRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let _ = api::require_admin_user_id(state.as_ref(), &session).await?;
    let switch_token = request.switch_token.trim();
    if switch_token.is_empty() {
        return Err(ApiError::bad_request("switch_token is required"));
    }
    if transition_to_global_state(state.as_ref(), switch_token)
        .await
        .map_err(ApiError::internal)?
    {
        return Ok((StatusCode::OK, Json(json!({"mode": "global"}))));
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "content_processing_cutover_not_ready",
        "content processing must be in rollback_freeze before cutover",
    ))
}

pub async fn admin_freeze(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(request): Json<CutoverRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let _ = api::require_admin_user_id(state.as_ref(), &session).await?;
    let switch_token = request.switch_token.trim();
    if switch_token.is_empty() {
        return Err(ApiError::bad_request("switch_token is required"));
    }
    if transition_to_rollback_freeze_state(state.as_ref(), switch_token)
        .await
        .map_err(ApiError::internal)?
    {
        return Ok((StatusCode::OK, Json(json!({"mode": "rollback_freeze"}))));
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "content_processing_freeze_not_ready",
        "content processing must be in legacy mode with no active legacy batches before freeze",
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct GlobalSubmissionResponse {
    pub request_id: String,
    pub work_item_id: String,
    pub status: String,
    pub poll_url: String,
    pub result: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SourceSnapshot {
    #[serde(default)]
    pub(crate) source_blocks: Vec<translations::TranslationSourceBlock>,
    #[serde(default)]
    pub(crate) target_slots: Vec<String>,
}

fn evidence_snapshot_marker(
    item: &translations::TranslationRequestItemInput,
) -> (Option<String>, &'static str) {
    let Some(block) = item.source_blocks.iter().find(|block| {
        matches!(
            block.slot.as_str(),
            "release_evidence_snapshot" | "reading_evidence_snapshot" | "evidence_snapshot"
        )
    }) else {
        return (None, "not_required");
    };
    let value = serde_json::from_str::<Value>(&block.text).unwrap_or_else(|_| {
        json!({
            "snapshot_id": block.text.trim(),
            "status": "pending",
        })
    });
    let snapshot_id = value
        .get("snapshot_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let status = match value.get("status").and_then(Value::as_str) {
        Some("ready") => "ready",
        Some("failed") | Some("unavailable") => "failed",
        _ => "pending",
    };
    (snapshot_id, status)
}

#[allow(dead_code)]
#[derive(Debug, Clone, sqlx::FromRow)]
struct WorkRow {
    id: String,
    canonical_resource_type: String,
    canonical_resource_id: String,
    pipeline: String,
    variant: String,
    target_lang: String,
    source_hash: String,
    protocol_version: String,
    model_profile: String,
    source_snapshot_json: String,
    configuration_fingerprint: String,
    status: String,
    priority: i64,
    cache_hit: i64,
    token_estimate: i64,
    batch_id: Option<String>,
    attempt_count: i64,
    next_retry_at: Option<String>,
    retry_expires_at: Option<String>,
    retry_after_at: Option<String>,
    created_at: String,
    #[sqlx(default)]
    evidence_snapshot_id: Option<String>,
    #[sqlx(default)]
    evidence_status: String,
    #[sqlx(default)]
    lease_owner: Option<String>,
    #[sqlx(default)]
    lease_expires_at: Option<String>,
    #[sqlx(default)]
    attempt_configuration_snapshot_json: Option<String>,
    #[sqlx(default)]
    attempt_route_snapshot_json: Option<String>,
    #[sqlx(default)]
    attempt_configuration_fingerprint: Option<String>,
}

#[derive(Debug, Clone)]
struct AttemptRouteSnapshot {
    configuration_snapshot_json: String,
    route_snapshot_json: String,
    configuration_fingerprint: String,
    route_models: Vec<String>,
}

pub(crate) const GLOBAL_PROTOCOL_VERSION: &str = "content-processing.v1";
const GLOBAL_WORK_LEASE_SECS: i64 = 5 * 60;
const GLOBAL_RECOVERY_CADENCE: Duration = Duration::from_secs(1);
const GLOBAL_RECOVERY_BATCH_SIZE: usize = 100;
const GLOBAL_SUPERSESSION_CADENCE: Duration = Duration::from_secs(60);
const GLOBAL_SUPERSESSION_LANE: &str = "content_processing_supersession";
const GLOBAL_SUPERSESSION_BATCH_SIZE: usize = 100;
const GLOBAL_SUPERSESSION_READ_PAGE_SIZE: usize = 256;
pub(crate) const GLOBAL_MAX_TOKENS: u32 = 3_000;
const GLOBAL_LENGTH_RECOVERY_MAX_TOKENS: u32 = 6_000;
const RETRY_COOLDOWN_SECS: i64 = 5 * 60;
pub(crate) const OUTPUT_CONTRACT_MAX_ATTEMPTS: i64 = 2;
const GLOBAL_CONTRACT_FALLBACK_MODELS: usize = 2;
pub(crate) const RETRY_DELAYS_SECS: [i64; 5] = [60, 300, 900, 3600, 14_400];
const PROVIDER_DEFER_SECS: i64 = 10 * 60;

async fn provider_breaker_open(state: &AppState) -> bool {
    let routing = state
        .llm_scheduler
        .routing_status(state.config.ai.as_ref().map(|config| config.model.as_str()))
        .await;
    !routing.model_statuses.is_empty()
        && routing
            .model_statuses
            .iter()
            .all(|model| model.status == "cooldown")
}

fn canonical_identity(
    item: &translations::TranslationRequestItemInput,
) -> (&'static str, &'static str) {
    let resource_type = if item.kind.starts_with("release") {
        "release"
    } else if item.kind.starts_with("announcement") {
        "announcement"
    } else {
        "notification"
    };
    let pipeline = if item.kind.ends_with("_smart") {
        "polishing"
    } else {
        "translation"
    };
    (resource_type, pipeline)
}

fn source_hash(item: &translations::TranslationRequestItemInput) -> Result<String> {
    let source_blocks = item
        .source_blocks
        .iter()
        .filter(|block| {
            block.slot != "source_observed_at" && block.slot != "source_revision_tiebreak"
        })
        .collect::<Vec<_>>();
    let source = serde_json::to_string(&json!({
        "kind": item.kind,
        "variant": item.variant,
        "entity_id": item.entity_id,
        "target_lang": item.target_lang,
        "source_blocks": source_blocks,
        "target_slots": item.target_slots,
    }))?;
    Ok(crate::content_source_identity::sha256_hex(&format!(
        "{GLOBAL_PROTOCOL_VERSION}\n{source}"
    )))
}

async fn runtime_configuration_fingerprint(state: &AppState, model_profile: &str) -> String {
    let Some(snapshot) = current_attempt_route_snapshot(state).await else {
        return crate::content_source_identity::sha256_hex(&format!(
            "{GLOBAL_PROTOCOL_VERSION}\nmodel={model_profile}\nai-disabled"
        ));
    };
    crate::content_source_identity::sha256_hex(&format!(
        "{GLOBAL_PROTOCOL_VERSION}\nmodel={model_profile}\n{}",
        snapshot.configuration_fingerprint
    ))
}

async fn current_attempt_route_snapshot(state: &AppState) -> Option<AttemptRouteSnapshot> {
    let config = state.config.ai.as_ref()?;
    if config.api_key.trim().is_empty() || config.base_url.as_str().trim().is_empty() {
        return None;
    }
    let routing = state
        .llm_scheduler
        .routing_status(Some(config.model.as_str()))
        .await;
    if routing.llm_models.is_empty() {
        return None;
    }
    let configuration_snapshot_json = json!({
        "base_url_origin": config.base_url.origin().ascii_serialization(),
        "base_url_sha256": crate::content_source_identity::sha256_hex(config.base_url.as_str()),
        "api_key_sha256": crate::content_source_identity::sha256_hex(&config.api_key),
    })
    .to_string();
    let route_snapshot_json = serde_json::to_string(&routing.llm_models).ok()?;
    let configuration_fingerprint = crate::content_source_identity::sha256_hex(&format!(
        "{GLOBAL_PROTOCOL_VERSION}\n{configuration_snapshot_json}\n{route_snapshot_json}"
    ));
    Some(AttemptRouteSnapshot {
        configuration_snapshot_json,
        route_snapshot_json,
        configuration_fingerprint,
        route_models: routing.llm_models,
    })
}

async fn has_valid_runtime_configuration(state: &AppState) -> bool {
    current_attempt_route_snapshot(state).await.is_some()
}

async fn refresh_model_routes_in_transaction(
    state: &AppState,
    tx: &mut Transaction<'_, Sqlite>,
) -> Result<()> {
    let persisted_models =
        crate::admin_runtime::load_llm_models_in_transaction(tx, &state.config).await?;
    state
        .llm_scheduler
        .set_model_routing(persisted_models)
        .await;
    Ok(())
}

async fn has_valid_runtime_configuration_in_transaction(
    state: &AppState,
    tx: &mut Transaction<'_, Sqlite>,
) -> Result<bool> {
    refresh_model_routes_in_transaction(state, tx).await?;
    Ok(has_valid_runtime_configuration(state).await)
}

pub async fn on_runtime_configuration_reload(state: &AppState) -> Result<()> {
    if current_mode(&state.pool).await? == ContentProcessingMode::Global
        && content_identity_upgrade::is_complete(&state.pool).await?
    {
        run_supersession_batch(state).await?;
    }
    let mut requeued = 0_i64;
    loop {
        let (_permit, mut tx) = state
            .sqlite_writer
            .begin_immediate(&state.pool, "content_identity_config_recovery")
            .await?;
        if !has_valid_runtime_configuration_in_transaction(state, tx.as_transaction_mut()).await? {
            tx.rollback().await?;
            break;
        }
        let now = Utc::now().to_rfc3339();
        let (batch_requeued, has_more) =
            content_identity_upgrade::requeue_blocked_config_batch(tx.as_transaction_mut(), &now)
                .await?;
        tx.commit().await?;
        requeued = requeued.saturating_add(batch_requeued);
        if batch_requeued > 0 {
            CONTENT_CLAIM_ADMISSION.wake();
        }
        if !has_more {
            break;
        }
    }
    if requeued > 0 {
        tracing::info!(
            requeued,
            "requeued blocked content work after configuration reload"
        );
    }
    Ok(())
}

async fn current_model_profile(state: &AppState) -> String {
    let selected = ai::model_for_new_calls(state).await;
    if selected.trim().is_empty() {
        "ai-disabled".to_owned()
    } else {
        selected
    }
}

fn request_result(work: &WorkRow, projection: Option<Value>) -> Value {
    let mut result = projection
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut reading_incompatible = false;
    if let Some(raw_reading) = result.get("reading").cloned() {
        let normalized = serde_json::from_value::<crate::translation_types::ReleaseReadingResult>(
            raw_reading.clone(),
        )
        .ok()
        .and_then(|mut reading| {
            reading.normalize_references().ok()?;
            reading.validate().ok()?;
            reading.evidence.clear();
            serde_json::to_value(reading).ok()
        });
        if let Some(normalized) = normalized {
            result["reading"] = normalized;
        } else {
            reading_incompatible = true;
            // Do not expose malformed or legacy machine material through the
            // request API. The incompatible status remains visible so callers
            // can request a controlled regeneration.
            result["reading"] = Value::Null;
        }
    }
    // Control metadata is server-owned. A persisted/model-provided field must
    // never be allowed to change the work identity or lifecycle state.
    result["status"] = Value::String(work.status.clone());
    result["work_item_id"] = Value::String(work.id.clone());
    result["batch_id"] = work
        .batch_id
        .clone()
        .map(Value::String)
        .unwrap_or(Value::Null);
    result["entity_id"] = Value::String(work.canonical_resource_id.clone());
    result["kind"] = Value::String(kind_for_work(work));
    result["variant"] = Value::String(work.variant.clone());
    if reading_incompatible {
        result["status"] = Value::String("incompatible".to_owned());
        result["error_code"] = Value::String("reading_incompatible".to_owned());
        result["error_summary"] =
            Value::String("Release reading result is incompatible".to_owned());
    }
    result
}

fn release_request_variant_is_current(
    work: &WorkRow,
    canonical_item: &translations::TranslationRequestItemInput,
) -> bool {
    if work.canonical_resource_type != "release"
        || work.pipeline != "polishing"
        || !matches!(
            work.variant.as_str(),
            translations::RELEASE_READING_AUTHORIZED_VARIANT
                | translations::RELEASE_READING_PUBLIC_VARIANT
        )
    {
        return true;
    }
    work.variant == canonical_item.variant
}

fn kind_for_work(work: &WorkRow) -> String {
    if work.canonical_resource_type == "notification" {
        return if work.variant == "smart" {
            "notification_smart".to_owned()
        } else {
            "notification".to_owned()
        };
    }
    match work.variant.as_str() {
        "detail" => format!("{}_detail", work.canonical_resource_type),
        "smart" | "smart_public" | "smart_authorized" => {
            format!("{}_smart", work.canonical_resource_type)
        }
        _ => format!("{}_summary", work.canonical_resource_type),
    }
}

fn public_response(work: &WorkRow, request_id: &str, projection: Option<Value>) -> Value {
    json!({
        "request_id": request_id,
        "work_item_id": work.id,
        "status": work.status,
        "poll_url": format!("/api/translate/requests/{request_id}"),
        "result": request_result(work, projection),
    })
}

fn request_status_for_projection(result: &Value, visible_status: &str) -> String {
    if result.get("status").and_then(Value::as_str) == Some("incompatible") {
        "incompatible".to_owned()
    } else {
        visible_status.to_owned()
    }
}

fn submission_status_for_result(result: &Value, work_status: &str) -> String {
    request_status_for_projection(result, work_status)
}

fn active_response(work: &WorkRow, request_id: &str, projection: Option<Value>) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": "content_processing_active",
            "message": "content processing is already queued or running",
            "failure_class": null,
        },
        "request_id": request_id,
        "work_item_id": work.id,
        "status": work.status,
        "last_attempt_status": work.status,
        "poll_url": format!("/api/translate/requests/{request_id}"),
        "result": request_result(work, projection),
    })
}

async fn load_projection(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<Option<Value>> {
    if content_identity_upgrade::is_complete_in_transaction(tx).await? {
        let key = identity_from_work(work);
        let identity_id = crate::content_source_identity::identity_id_for(&key)?;
        let exact = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM content_current_result_projections WHERE identity_id = ?",
        )
        .bind(&identity_id)
        .fetch_optional(&mut **tx)
        .await?;
        let payload = if exact.is_some() {
            exact
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT p.payload_json FROM content_current_result_projections p JOIN content_work_identities i ON i.id = p.identity_id WHERE p.active_work_item_id = ? AND i.canonical_resource_type = ? AND i.canonical_resource_id = ? AND i.pipeline = ? AND i.variant = ? AND i.target_lang = ? AND i.protocol_version = ? AND i.source_hash <> ? ORDER BY julianday(p.published_at) DESC, p.published_at DESC, i.source_hash DESC LIMIT 1",
            )
            .bind(&work.id)
            .bind(&work.canonical_resource_type)
            .bind(&work.canonical_resource_id)
            .bind(&work.pipeline)
            .bind(&work.variant)
            .bind(&work.target_lang)
            .bind(&work.protocol_version)
            .bind(&work.source_hash)
            .fetch_optional(&mut **tx)
            .await?
        };
        return payload
            .map(|raw| serde_json::from_str(&raw).context("invalid current result projection"))
            .transpose();
    }
    let payload = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM content_result_projections WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND model_profile = ? AND source_hash = ? LIMIT 1",
    )
    .bind(&work.canonical_resource_type)
    .bind(&work.canonical_resource_id)
    .bind(&work.pipeline)
    .bind(&work.variant)
    .bind(&work.target_lang)
    .bind(&work.protocol_version)
    .bind(&work.model_profile)
    .bind(&work.source_hash)
    .fetch_optional(&mut **tx)
    .await?;
    payload
        .map(|raw| serde_json::from_str(&raw).context("invalid global result projection"))
        .transpose()
}

fn identity_from_work(work: &WorkRow) -> crate::content_source_identity::ContentWorkIdentity {
    crate::content_source_identity::ContentWorkIdentity {
        canonical_resource_type: work.canonical_resource_type.clone(),
        canonical_resource_id: work.canonical_resource_id.clone(),
        pipeline: work.pipeline.clone(),
        variant: work.variant.clone(),
        target_lang: work.target_lang.clone(),
        source_hash: work.source_hash.clone(),
        protocol_version: work.protocol_version.clone(),
    }
}

async fn insert_request_link(
    tx: &mut Transaction<'_, Sqlite>,
    request_id: &str,
    work_item_id: &str,
    user_id: &str,
    mode: &str,
    producer_ref: &str,
) -> Result<()> {
    let authorization = json!({"user_id": user_id, "captured_at": Utc::now().to_rfc3339()});
    sqlx::query(
        "INSERT INTO content_request_links (id, request_id, work_item_id, requester_type, requester_id, authorization_snapshot_json, producer_ref, request_source, delivery_mode, response_status, created_at, updated_at) VALUES (?, ?, ?, 'user', ?, ?, ?, 'api', ?, NULL, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    )
    .bind(local_id::generate_local_id().to_string())
    .bind(request_id)
    .bind(work_item_id)
    .bind(user_id)
    .bind(authorization.to_string())
    .bind(producer_ref)
    .bind(mode)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn load_work_by_id(tx: &mut Transaction<'_, Sqlite>, work_item_id: &str) -> Result<WorkRow> {
    sqlx::query_as::<_, WorkRow>(
        "SELECT id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, batch_id, attempt_count, next_retry_at, retry_expires_at, retry_after_at, created_at FROM content_work_items WHERE id = ?",
    )
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

async fn load_work_by_id_from_pool(
    pool: &SqlitePool,
    work_item_id: &str,
) -> Result<WorkRow, ApiError> {
    sqlx::query_as::<_, WorkRow>(
        "SELECT id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, batch_id, attempt_count, next_retry_at, retry_expires_at, retry_after_at, created_at FROM content_work_items WHERE id = ?",
    )
    .bind(work_item_id)
    .fetch_one(pool)
    .await
    .map_err(ApiError::internal)
}

async fn work_for_identity(
    pool: &SqlitePool,
    key: &crate::content_source_identity::ContentWorkIdentity,
) -> Result<Option<WorkRow>, ApiError> {
    let identity_id =
        crate::content_source_identity::identity_id_for(key).map_err(ApiError::internal)?;
    let projected_work_item_id = sqlx::query_scalar::<_, String>(
        "SELECT work_item_id FROM content_current_result_projections WHERE identity_id = ?",
    )
    .bind(&identity_id)
    .fetch_optional(pool)
    .await
    .map_err(ApiError::internal)?;
    if let Some(work_item_id) = projected_work_item_id {
        return load_work_by_id_from_pool(pool, &work_item_id)
            .await
            .map(Some);
    }
    let work_item_id = sqlx::query_scalar::<_, String>(
        "SELECT w.id FROM content_work_identity_members m JOIN content_work_items w ON w.id = m.work_item_id WHERE m.identity_id = ? ORDER BY CASE w.status WHEN 'queued' THEN 0 WHEN 'running' THEN 1 WHEN 'deferred_provider' THEN 2 WHEN 'blocked_config' THEN 3 WHEN 'failed' THEN 4 WHEN 'ready' THEN 5 ELSE 6 END, w.attempt_count DESC, julianday(w.updated_at) DESC, w.updated_at DESC, w.id DESC LIMIT 1",
    )
    .bind(&identity_id)
    .fetch_optional(pool)
    .await
    .map_err(ApiError::internal)?;
    match work_item_id {
        Some(work_item_id) => load_work_by_id_from_pool(pool, &work_item_id)
            .await
            .map(Some),
        None => Ok(None),
    }
}

async fn work_for_identity_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    key: &crate::content_source_identity::ContentWorkIdentity,
) -> Result<Option<WorkRow>> {
    let identity_id = crate::content_source_identity::identity_id_for(key)?;
    let projected_work_item_id = sqlx::query_scalar::<_, String>(
        "SELECT work_item_id FROM content_current_result_projections WHERE identity_id = ?",
    )
    .bind(&identity_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(work_item_id) = projected_work_item_id {
        return load_work_by_id(tx, &work_item_id).await.map(Some);
    }
    let work_item_id = sqlx::query_scalar::<_, String>(
        "SELECT w.id FROM content_work_identity_members m JOIN content_work_items w ON w.id = m.work_item_id WHERE m.identity_id = ? ORDER BY CASE w.status WHEN 'queued' THEN 0 WHEN 'running' THEN 1 WHEN 'deferred_provider' THEN 2 WHEN 'blocked_config' THEN 3 WHEN 'failed' THEN 4 WHEN 'ready' THEN 5 ELSE 6 END, w.attempt_count DESC, julianday(w.updated_at) DESC, w.updated_at DESC, w.id DESC LIMIT 1",
    )
    .bind(&identity_id)
    .fetch_optional(&mut **tx)
    .await?;
    match work_item_id {
        Some(work_item_id) => load_work_by_id(tx, &work_item_id).await.map(Some),
        None => Ok(None),
    }
}

async fn newer_work_for_resource_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<Option<WorkRow>> {
    newer_work_for_source_in_transaction(
        tx,
        WorkResourceKey {
            canonical_resource_type: &work.canonical_resource_type,
            canonical_resource_id: &work.canonical_resource_id,
            pipeline: &work.pipeline,
            variant: &work.variant,
            target_lang: &work.target_lang,
            protocol_version: &work.protocol_version,
        },
        WorkSourceKey {
            snapshot_json: &work.source_snapshot_json,
            work_item_id: &work.id,
        },
    )
    .await
}

struct WorkResourceKey<'a> {
    canonical_resource_type: &'a str,
    canonical_resource_id: &'a str,
    pipeline: &'a str,
    variant: &'a str,
    target_lang: &'a str,
    protocol_version: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct OwnedWorkResourceKey {
    canonical_resource_type: String,
    canonical_resource_id: String,
    pipeline: String,
    variant: String,
    target_lang: String,
    protocol_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SupersessionCursor {
    created_at: String,
    id: String,
}

#[derive(Debug, Clone)]
struct SupersessionChange {
    work_item_id: String,
    replacement_work_item_id: String,
    replacement_source_snapshot_json: String,
    source_hash: String,
    source_snapshot_json: String,
}

#[derive(Debug, Default)]
struct SupersessionBatch {
    selected: usize,
    read_rows: usize,
    read_pages: usize,
    largest_read_page: usize,
    next_cursor: Option<SupersessionCursor>,
    changes: Vec<SupersessionChange>,
}

impl From<&WorkRow> for OwnedWorkResourceKey {
    fn from(work: &WorkRow) -> Self {
        Self {
            canonical_resource_type: work.canonical_resource_type.clone(),
            canonical_resource_id: work.canonical_resource_id.clone(),
            pipeline: work.pipeline.clone(),
            variant: work.variant.clone(),
            target_lang: work.target_lang.clone(),
            protocol_version: work.protocol_version.clone(),
        }
    }
}

struct WorkSourceKey<'a> {
    snapshot_json: &'a str,
    work_item_id: &'a str,
}

async fn newer_work_for_source_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    resource: WorkResourceKey<'_>,
    source: WorkSourceKey<'_>,
) -> Result<Option<WorkRow>> {
    let candidates = sqlx::query_as::<_, WorkRow>(
        "SELECT id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, batch_id, attempt_count, next_retry_at, retry_expires_at, retry_after_at, created_at FROM content_work_items WHERE id <> ? AND canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND status NOT IN ('cancelled', 'superseded') ORDER BY datetime(created_at) DESC, id DESC",
    )
    .bind(source.work_item_id)
    .bind(resource.canonical_resource_type)
    .bind(resource.canonical_resource_id)
    .bind(resource.pipeline)
    .bind(resource.variant)
    .bind(resource.target_lang)
    .bind(resource.protocol_version)
    .fetch_all(&mut **tx)
    .await?;
    Ok(candidates
        .into_iter()
        .filter(|candidate| {
            source_version_is_newer(&candidate.source_snapshot_json, source.snapshot_json)
        })
        .reduce(|current, candidate| {
            if source_version_is_newer(
                &candidate.source_snapshot_json,
                &current.source_snapshot_json,
            ) {
                candidate
            } else {
                current
            }
        }))
}

pub async fn submit_item(
    state: &AppState,
    user_id: &str,
    mode: &str,
    item: &translations::TranslationRequestItemInput,
) -> Result<(StatusCode, GlobalSubmissionResponse), ApiError> {
    submit_item_with_admission(state, user_id, mode, item, &CONTENT_CLAIM_ADMISSION).await
}

async fn submit_item_with_admission(
    state: &AppState,
    user_id: &str,
    mode: &str,
    item: &translations::TranslationRequestItemInput,
    claim_admission: &ClaimAdmission,
) -> Result<(StatusCode, GlobalSubmissionResponse), ApiError> {
    // This is the scheduler admission transaction. API adapters only provide
    // an already-authorized immutable request; provider calls, attempts and
    // terminal projections remain scheduler-worker responsibilities.
    let (resource_type, pipeline) = canonical_identity(item);
    let hash = source_hash(item).map_err(ApiError::internal)?;
    let (evidence_snapshot_id, evidence_status) = evidence_snapshot_marker(item);
    let snapshot = serde_json::to_string(&json!({
        "source_blocks": item.source_blocks,
        "target_slots": item.target_slots,
        "source_revision": source_revision_json(item),
        "evidence_snapshot_id": evidence_snapshot_id.clone(),
        "evidence_status": evidence_status,
    }))
    .map_err(ApiError::internal)?;
    let now = Utc::now().to_rfc3339();
    let request_id = local_id::generate_local_id().to_string();
    let work_id = local_id::generate_local_id().to_string();
    let _content_mode_guard = state.sqlite_writer.acquire_content_mode_write().await;
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "content_processing_submit",
            crate::sqlite_write::SqliteWritePriority::Foreground,
        )
        .await
        .map_err(ApiError::internal)?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut()).await?;
    let configuration_valid =
        has_valid_runtime_configuration_in_transaction(state, tx.as_transaction_mut())
            .await
            .map_err(ApiError::internal)?;
    let model_profile = current_model_profile(state).await;
    let identity = crate::content_source_identity::ContentWorkIdentity {
        canonical_resource_type: resource_type.to_owned(),
        canonical_resource_id: item.entity_id.clone(),
        pipeline: pipeline.to_owned(),
        variant: item.variant.clone(),
        target_lang: item.target_lang.clone(),
        source_hash: hash.clone(),
        protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
    };
    let identity_id = content_identity_upgrade::ensure_identity_registered(
        tx.as_transaction_mut(),
        &identity,
        &now,
    )
    .await
    .map_err(ApiError::internal)?;
    content_identity_upgrade::ensure_all_identity_members(
        tx.as_transaction_mut(),
        &identity,
        &identity_id,
        &now,
    )
    .await
    .map_err(ApiError::internal)?;
    let current_projection = content_identity_upgrade::ensure_current_projection_for_key(
        tx.as_transaction_mut(),
        &identity_id,
        &now,
    )
    .await
    .map_err(ApiError::internal)?;
    // The registry is authoritative for identity; model_profile only records
    // the provenance of retained model-specific work rows.
    let existing = if let Some(projection) = current_projection.as_ref() {
        Some(
            load_work_by_id(tx.as_transaction_mut(), &projection.work_item_id)
                .await
                .map_err(ApiError::internal)?,
        )
    } else {
        sqlx::query_as::<_, WorkRow>(
            "SELECT w.id, w.canonical_resource_type, w.canonical_resource_id, w.pipeline, w.variant, w.target_lang, w.source_hash, w.protocol_version, w.model_profile, w.source_snapshot_json, w.configuration_fingerprint, w.status, w.priority, w.cache_hit, w.token_estimate, w.batch_id, w.attempt_count, w.next_retry_at, w.retry_expires_at, w.retry_after_at, w.created_at FROM content_work_identity_members m JOIN content_work_items w ON w.id = m.work_item_id WHERE m.identity_id = ? ORDER BY CASE w.status WHEN 'queued' THEN 0 WHEN 'running' THEN 1 WHEN 'deferred_provider' THEN 2 WHEN 'blocked_config' THEN 3 WHEN 'failed' THEN 4 WHEN 'ready' THEN 5 ELSE 6 END, w.attempt_count DESC, julianday(w.updated_at) DESC, w.updated_at DESC, w.id DESC LIMIT 1",
        )
        .bind(&identity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(ApiError::internal)?
    };
    let existing_work = existing.is_some();
    if let Some(existing) = existing.as_ref()
        && let Some(current) =
            newer_work_for_resource_in_transaction(tx.as_transaction_mut(), existing)
                .await
                .map_err(ApiError::internal)?
    {
        record_work_admission_event(
            tx.as_transaction_mut(),
            WorkAdmissionEvent {
                work_item_id: &existing.id,
                event_type: "admission_rejected_superseded",
                replaced_by_work_item_id: Some(&current.id),
                source_hash: &existing.source_hash,
                source_snapshot_json: &existing.source_snapshot_json,
                producer_ref: &item.producer_ref,
                requester_id: Some(user_id),
                reason_code: "older_source_projection_redirected",
            },
        )
        .await
        .map_err(ApiError::internal)?;
        let current_projection = load_projection(tx.as_transaction_mut(), &current)
            .await
            .map_err(ApiError::internal)?;
        insert_request_link(
            tx.as_transaction_mut(),
            &request_id,
            &current.id,
            user_id,
            mode,
            &item.producer_ref,
        )
        .await
        .map_err(ApiError::internal)?;
        tx.commit().await.map_err(ApiError::internal)?;
        let mut result = request_result(&current, current_projection);
        result["producer_ref"] = Value::String(item.producer_ref.clone());
        result["kind"] = Value::String(item.kind.clone());
        result["variant"] = Value::String(item.variant.clone());
        let response_status = submission_status_for_result(&result, &current.status);
        return Ok((
            StatusCode::CONFLICT,
            GlobalSubmissionResponse {
                request_id: request_id.clone(),
                work_item_id: current.id.clone(),
                status: response_status,
                poll_url: format!("/api/translate/requests/{request_id}"),
                result,
                error: Some(json!({
                    "code": "content_processing_superseded",
                    "message": "the submitted source version was superseded; polling the current source version",
                    "superseded_work_item_id": existing.id.clone(),
                    "current_work_item_id": current.id,
                })),
            },
        ));
    }
    let work = if let Some(existing) = existing {
        existing
    } else {
        let newer_source = newer_work_for_source_in_transaction(
            tx.as_transaction_mut(),
            WorkResourceKey {
                canonical_resource_type: resource_type,
                canonical_resource_id: &item.entity_id,
                pipeline,
                variant: &item.variant,
                target_lang: &item.target_lang,
                protocol_version: GLOBAL_PROTOCOL_VERSION,
            },
            WorkSourceKey {
                snapshot_json: &snapshot,
                work_item_id: &work_id,
            },
        )
        .await
        .map_err(ApiError::internal)?;
        let supersedes_work_item_id = if let Some(newer_source) = newer_source.as_ref() {
            Some(newer_source.id.clone())
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM content_work_items WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND source_hash <> ? AND status NOT IN ('cancelled', 'superseded') ORDER BY datetime(updated_at) DESC, id DESC LIMIT 1",
            )
            .bind(resource_type)
            .bind(&item.entity_id)
            .bind(pipeline)
            .bind(&item.variant)
            .bind(&item.target_lang)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&hash)
            .fetch_optional(&mut *tx)
            .await
            .map_err(ApiError::internal)?
        };
        let status = if newer_source.is_some() {
            "superseded"
        } else if configuration_valid {
            "queued"
        } else {
            "blocked_config"
        };
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, batch_id, supersedes_work_item_id, attempt_count, evidence_snapshot_id, evidence_status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, NULL, ?, 0, ?, ?, ?, ?)",
        )
        .bind(&work_id)
        .bind(resource_type)
        .bind(&item.entity_id)
        .bind(pipeline)
        .bind(&item.variant)
        .bind(&item.target_lang)
        .bind(&hash)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(&model_profile)
        .bind(&snapshot)
        .bind(runtime_configuration_fingerprint(state, &model_profile).await)
        .bind(status)
        .bind(0_i64)
        .bind(i64::try_from(item.source_blocks.iter().map(|block| block.text.len()).sum::<usize>()).unwrap_or(i64::MAX))
        .bind(&supersedes_work_item_id)
        .bind(&evidence_snapshot_id)
        .bind(evidence_status)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::internal)?;
        content_identity_upgrade::ensure_all_identity_members(
            tx.as_transaction_mut(),
            &identity,
            &identity_id,
            &now,
        )
        .await
        .map_err(ApiError::internal)?;
        load_work_by_id(tx.as_transaction_mut(), &work_id)
            .await
            .map_err(ApiError::internal)?
    };
    if !existing_work {
        supersede_older_work_in_transaction(tx.as_transaction_mut(), &work)
            .await
            .map_err(ApiError::internal)?;
    }
    let supersedes_work_item_id = sqlx::query_scalar::<_, Option<String>>(
        "SELECT supersedes_work_item_id FROM content_work_items WHERE id = ?",
    )
    .bind(&work.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::internal)?;
    if supersedes_work_item_id.is_some() && work.status != "superseded" {
        // Advance every retained projection for this resource. This keeps the
        // pointer transitive when a second refresh arrives before the first
        // replacement has published.
        sqlx::query("UPDATE content_result_projections SET active_work_item_id = ?, updated_at = ? WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND source_hash <> ? AND (active_work_item_id IS NULL OR active_work_item_id <> ?)")
            .bind(&work.id)
            .bind(&now)
            .bind(resource_type)
            .bind(&item.entity_id)
            .bind(pipeline)
            .bind(&item.variant)
            .bind(&item.target_lang)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&hash)
            .bind(&work.id)
            .execute(&mut *tx)
            .await
            .map_err(ApiError::internal)?;
        sqlx::query("UPDATE content_current_result_projections SET active_work_item_id = ?, updated_at = ? WHERE identity_id IN (SELECT id FROM content_work_identities WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND source_hash <> ?) AND (active_work_item_id IS NULL OR active_work_item_id <> ?)")
            .bind(&work.id)
            .bind(&now)
            .bind(resource_type)
            .bind(&item.entity_id)
            .bind(pipeline)
            .bind(&item.variant)
            .bind(&item.target_lang)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(&hash)
            .bind(&work.id)
            .execute(&mut *tx)
            .await
            .map_err(ApiError::internal)?;
    }
    let projection = if let Some(projection) = current_projection {
        serde_json::from_str(&projection.payload_json).ok()
    } else {
        load_projection(tx.as_transaction_mut(), &work)
            .await
            .map_err(ApiError::internal)?
    };
    let superseded_replacement_id = if work.status == "superseded" {
        match supersedes_work_item_id.clone() {
            Some(work_item_id) => Some(work_item_id),
            None => newer_work_for_resource_in_transaction(tx.as_transaction_mut(), &work)
                .await
                .map_err(ApiError::internal)?
                .map(|current| current.id),
        }
    } else {
        None
    };

    let admission_event = if work.status == "superseded" {
        "admission_rejected_superseded"
    } else if existing_work {
        "admission_noop"
    } else {
        "admission_accepted"
    };
    record_work_admission_event(
        tx.as_transaction_mut(),
        WorkAdmissionEvent {
            work_item_id: &work.id,
            event_type: admission_event,
            replaced_by_work_item_id: superseded_replacement_id.as_deref(),
            source_hash: &work.source_hash,
            source_snapshot_json: &work.source_snapshot_json,
            producer_ref: &item.producer_ref,
            requester_id: Some(user_id),
            reason_code: if work.status == "superseded" {
                "older_source_rejected_at_admission"
            } else {
                "source_current"
            },
        },
    )
    .await
    .map_err(ApiError::internal)?;

    if let Some(current_work_item_id) = superseded_replacement_id.as_deref() {
        let current = load_work_by_id(tx.as_transaction_mut(), current_work_item_id)
            .await
            .map_err(ApiError::internal)?;
        let current_projection = load_projection(tx.as_transaction_mut(), &current)
            .await
            .map_err(ApiError::internal)?;
        insert_request_link(
            tx.as_transaction_mut(),
            &request_id,
            &current.id,
            user_id,
            mode,
            &item.producer_ref,
        )
        .await
        .map_err(ApiError::internal)?;
        tx.commit().await.map_err(ApiError::internal)?;
        let mut result = request_result(&current, current_projection);
        result["producer_ref"] = Value::String(item.producer_ref.clone());
        result["kind"] = Value::String(item.kind.clone());
        result["variant"] = Value::String(item.variant.clone());
        let response_status = submission_status_for_result(&result, &current.status);
        return Ok((
            StatusCode::CONFLICT,
            GlobalSubmissionResponse {
                request_id: request_id.clone(),
                work_item_id: current.id,
                status: response_status,
                poll_url: format!("/api/translate/requests/{request_id}"),
                result,
                error: Some(json!({
                    "code": "content_processing_superseded",
                    "message": "the submitted source version was superseded; polling the current source version",
                    "superseded_work_item_id": work.id,
                    "current_work_item_id": current_work_item_id,
                })),
            },
        ));
    }

    if let Some(existing_request_id) = sqlx::query_scalar::<_, String>(
        "SELECT request_id FROM content_request_links WHERE work_item_id = ? AND requester_id = ? AND producer_ref = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&work.id)
    .bind(user_id)
    .bind(&item.producer_ref)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::internal)?
    {
        tx.commit().await.map_err(ApiError::internal)?;
        let mut result = request_result(&work, projection);
        result["producer_ref"] = Value::String(item.producer_ref.clone());
        result["kind"] = Value::String(item.kind.clone());
        result["variant"] = Value::String(item.variant.clone());
        let response_status = submission_status_for_result(&result, &work.status);
        let poll_url = format!("/api/translate/requests/{existing_request_id}");
        return Ok((
            StatusCode::ACCEPTED,
            GlobalSubmissionResponse {
                request_id: existing_request_id,
                work_item_id: work.id.clone(),
                status: response_status,
                poll_url,
                result,
                error: None,
            },
        ));
    }
    insert_request_link(
        tx.as_transaction_mut(),
        &request_id,
        &work.id,
        user_id,
        mode,
        &item.producer_ref,
    )
    .await
    .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    if work.status == "queued" {
        claim_admission.wake();
    }
    let mut status_code = if existing_work && matches!(work.status.as_str(), "queued" | "running") {
        StatusCode::CONFLICT
    } else {
        StatusCode::ACCEPTED
    };
    let mut result = request_result(&work, projection);
    result["producer_ref"] = Value::String(item.producer_ref.clone());
    result["kind"] = Value::String(item.kind.clone());
    result["variant"] = Value::String(item.variant.clone());
    let response_status = submission_status_for_result(&result, &work.status);
    let mut body = GlobalSubmissionResponse {
        request_id: request_id.clone(),
        work_item_id: work.id.clone(),
        status: response_status,
        poll_url: format!("/api/translate/requests/{request_id}"),
        result,
        error: None,
    };
    if status_code == StatusCode::CONFLICT {
        body.error = Some(json!({
            "code": "content_processing_active",
            "message": "content processing is already queued or running",
        }));
    }
    if mode == "wait" {
        let deadline = std::time::Instant::now()
            + Duration::from_millis(
                u64::try_from(item.max_wait_ms.max(0))
                    .unwrap_or(0)
                    .min(60_000),
            );
        loop {
            if let Some(response) = get_request(state, user_id, &body.request_id).await? {
                if let Some(result) = response.get("result") {
                    body.result = result.clone();
                }
                if let Some(status) = response.get("status").and_then(Value::as_str) {
                    body.status = status.to_owned();
                }
                if !matches!(
                    body.status.as_str(),
                    "queued" | "running" | "deferred_provider" | "blocked_config"
                ) {
                    status_code = StatusCode::OK;
                    break;
                }
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
    Ok((status_code, body))
}

pub async fn get_request(
    state: &AppState,
    user_id: &str,
    request_id: &str,
) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(
        "SELECT l.request_id, l.requester_id, l.producer_ref, w.id, w.canonical_resource_type, w.canonical_resource_id, w.pipeline, w.variant, w.target_lang, w.source_hash, w.protocol_version, w.model_profile, w.source_snapshot_json, w.configuration_fingerprint, w.status, w.priority, w.cache_hit, w.token_estimate, w.batch_id, w.attempt_count, w.next_retry_at, w.retry_expires_at, w.retry_after_at, w.created_at FROM content_request_links l JOIN content_work_items w ON w.id = l.work_item_id WHERE l.request_id = ? AND l.requester_id = ? LIMIT 1",
    )
    .bind(request_id)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let work = WorkRow {
        id: row.get("id"),
        canonical_resource_type: row.get("canonical_resource_type"),
        canonical_resource_id: row.get("canonical_resource_id"),
        pipeline: row.get("pipeline"),
        variant: row.get("variant"),
        target_lang: row.get("target_lang"),
        source_hash: row.get("source_hash"),
        protocol_version: row.get("protocol_version"),
        model_profile: row.get("model_profile"),
        source_snapshot_json: row.get("source_snapshot_json"),
        configuration_fingerprint: row.get("configuration_fingerprint"),
        status: row.get("status"),
        priority: row.get("priority"),
        cache_hit: row.get("cache_hit"),
        token_estimate: row.get("token_estimate"),
        batch_id: row.get("batch_id"),
        attempt_count: row.get("attempt_count"),
        next_retry_at: row.get("next_retry_at"),
        retry_expires_at: row.get("retry_expires_at"),
        retry_after_at: row.get("retry_after_at"),
        created_at: row.get("created_at"),
        evidence_snapshot_id: row.try_get("evidence_snapshot_id").ok(),
        evidence_status: row
            .try_get("evidence_status")
            .unwrap_or_else(|_| "not_required".to_owned()),
        lease_owner: row.try_get("lease_owner").ok(),
        lease_expires_at: row.try_get("lease_expires_at").ok(),
        attempt_configuration_snapshot_json: None,
        attempt_route_snapshot_json: None,
        attempt_configuration_fingerprint: None,
    };
    let authorization_probe = translations::TranslationRequestItemInput {
        producer_ref: row.get("producer_ref"),
        kind: kind_for_work(&work),
        variant: work.variant.clone(),
        entity_id: work.canonical_resource_id.clone(),
        target_lang: work.target_lang.clone(),
        max_wait_ms: 0,
        source_blocks: Vec::new(),
        target_slots: Vec::new(),
    };
    let canonical_item =
        api::canonical_global_translation_item(state, user_id, &authorization_probe).await?;
    if !release_request_variant_is_current(&work, &canonical_item) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "translation request is no longer available for this audience",
        ));
    }
    let identity_upgrade_complete = content_identity_upgrade::is_complete(&state.pool)
        .await
        .map_err(ApiError::internal)?;
    let response_work = if identity_upgrade_complete {
        work_for_identity(&state.pool, &identity_from_work(&work))
            .await?
            .unwrap_or_else(|| work.clone())
    } else {
        work.clone()
    };
    let (visible_status, projection) = if identity_upgrade_complete {
        read_global_resource(
            state,
            &work.canonical_resource_type,
            &work.canonical_resource_id,
            &work.pipeline,
            &work.variant,
            &work.source_hash,
        )
        .await?
        .unwrap_or_else(|| (response_work.status.clone(), json!({})))
    } else {
        let projection = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM content_result_projections WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND model_profile = ? AND source_hash = ? ORDER BY datetime(updated_at) DESC, id DESC LIMIT 1",
        )
        .bind(&work.canonical_resource_type)
        .bind(&work.canonical_resource_id)
        .bind(&work.pipeline)
        .bind(&work.variant)
        .bind(&work.target_lang)
        .bind(&work.protocol_version)
        .bind(&work.model_profile)
        .bind(&work.source_hash)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?
        .and_then(|raw| serde_json::from_str(&raw).ok());
        (work.status.clone(), projection.unwrap_or_else(|| json!({})))
    };
    let mut response = public_response(&response_work, request_id, Some(projection));
    let response_status = request_status_for_projection(&response["result"], &visible_status);
    response["status"] = Value::String(response_status.clone());
    response["result"]["status"] = Value::String(response_status);
    response["result"]["producer_ref"] = authorization_probe.producer_ref.into();
    response["result"]["kind"] = Value::String(kind_for_work(&response_work));
    Ok(Some(response))
}

pub async fn read_global_resource(
    state: &AppState,
    resource_type: &str,
    resource_id: &str,
    pipeline: &str,
    variant: &str,
    expected_source_hash: &str,
) -> Result<Option<(String, Value)>, ApiError> {
    if content_identity_upgrade::is_complete(&state.pool)
        .await
        .map_err(ApiError::internal)?
    {
        let key = crate::content_source_identity::ContentWorkIdentity {
            canonical_resource_type: resource_type.to_owned(),
            canonical_resource_id: resource_id.to_owned(),
            pipeline: pipeline.to_owned(),
            variant: variant.to_owned(),
            target_lang: "zh-CN".to_owned(),
            source_hash: expected_source_hash.to_owned(),
            protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
        };
        let identity_id =
            crate::content_source_identity::identity_id_for(&key).map_err(ApiError::internal)?;
        let exact_payload = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM content_current_result_projections WHERE identity_id = ?",
        )
        .bind(&identity_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?;
        if let Some(raw) = exact_payload {
            let payload = serde_json::from_str(&raw).map_err(ApiError::internal)?;
            return Ok(Some(("ready".to_owned(), payload)));
        }
        let Some(current_work) = work_for_identity(&state.pool, &key).await? else {
            return Ok(None);
        };
        let retained_payload: Option<Value> = sqlx::query_scalar::<_, String>(
            "SELECT p.payload_json FROM content_current_result_projections p JOIN content_work_identities i ON i.id = p.identity_id WHERE p.active_work_item_id = ? AND i.canonical_resource_type = ? AND i.canonical_resource_id = ? AND i.pipeline = ? AND i.variant = ? AND i.target_lang = ? AND i.protocol_version = ? AND i.source_hash <> ? ORDER BY julianday(p.published_at) DESC, p.published_at DESC, i.source_hash DESC LIMIT 1",
        )
        .bind(&current_work.id)
        .bind(resource_type)
        .bind(resource_id)
        .bind(pipeline)
        .bind(variant)
        .bind("zh-CN")
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(expected_source_hash)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?
        .and_then(|raw| serde_json::from_str(&raw).ok());
        if current_work.status == "failed"
            && retained_payload
                .as_ref()
                .is_some_and(|payload| payload.is_object())
        {
            return Ok(Some((
                "ready".to_owned(),
                retained_payload.unwrap_or_else(|| json!({})),
            )));
        }
        return Ok(Some((
            current_work.status,
            retained_payload.unwrap_or_else(|| json!({})),
        )));
    }
    let model_profile = current_model_profile(state).await;
    let current = sqlx::query_as::<_, (String, String, Option<String>, String)>(
        "SELECT id, status, supersedes_work_item_id, model_profile FROM content_work_items WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND source_hash = ? AND protocol_version = ? AND model_profile = ? ORDER BY datetime(updated_at) DESC, id DESC LIMIT 1",
    )
    .bind(resource_type)
    .bind(resource_id)
    .bind(pipeline)
    .bind(variant)
    .bind(expected_source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&model_profile)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)?;
    let current = if current.is_some() {
        current
    } else {
        sqlx::query_as::<_, (String, String, Option<String>, String)>(
            "SELECT id, status, supersedes_work_item_id, model_profile FROM content_work_items WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND source_hash = ? AND protocol_version = ? ORDER BY CASE status WHEN 'ready' THEN 0 WHEN 'queued' THEN 1 WHEN 'running' THEN 2 WHEN 'deferred_provider' THEN 3 WHEN 'blocked_config' THEN 4 ELSE 5 END, datetime(updated_at) DESC, id DESC LIMIT 1",
        )
        .bind(resource_type)
        .bind(resource_id)
        .bind(pipeline)
        .bind(variant)
        .bind(expected_source_hash)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?
    };
    let status = if let Some((_, status, _, _)) = &current {
        status.clone()
    } else {
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM content_work_items WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND source_hash = ? AND protocol_version = ? ORDER BY datetime(updated_at) DESC, id DESC LIMIT 1",
        )
        .bind(resource_type)
        .bind(resource_id)
        .bind(pipeline)
        .bind(variant)
        .bind(expected_source_hash)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?
        .unwrap_or_else(|| "ready".to_owned())
    };
    let exact_projection = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM content_result_projections WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND protocol_version = ? AND source_hash = ? ORDER BY CASE WHEN model_profile = ? THEN 0 ELSE 1 END, datetime(updated_at) DESC, id DESC LIMIT 1",
    )
    .bind(resource_type)
    .bind(resource_id)
    .bind(pipeline)
    .bind(variant)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(expected_source_hash)
    .bind(&model_profile)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)?;
    let retained_projection = if exact_projection.is_none() {
        if let Some((current_id, _, _, _)) = &current {
            let active_projection = sqlx::query_scalar::<_, String>(
                "SELECT p.payload_json FROM content_result_projections p JOIN content_work_items w ON w.id = p.work_item_id WHERE p.canonical_resource_type = ? AND p.canonical_resource_id = ? AND p.pipeline = ? AND p.variant = ? AND p.target_lang = 'zh-CN' AND p.protocol_version = ? AND p.active_work_item_id = ? ORDER BY datetime(p.updated_at) DESC, p.id DESC LIMIT 1",
            )
            .bind(resource_type)
            .bind(resource_id)
            .bind(pipeline)
            .bind(variant)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(current_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(ApiError::internal)?;
            if active_projection.is_some() {
                active_projection
            } else {
                sqlx::query_scalar::<_, String>(
                    "SELECT p.payload_json FROM content_result_projections p JOIN content_work_items w ON w.id = p.work_item_id WHERE p.canonical_resource_type = ? AND p.canonical_resource_id = ? AND p.pipeline = ? AND p.variant = ? AND p.target_lang = 'zh-CN' AND p.protocol_version = ? AND p.source_hash <> ? AND w.status = 'ready' ORDER BY datetime(p.updated_at) DESC, p.id DESC LIMIT 1",
                )
                .bind(resource_type)
                .bind(resource_id)
                .bind(pipeline)
                .bind(variant)
                .bind(GLOBAL_PROTOCOL_VERSION)
                .bind(expected_source_hash)
                .fetch_optional(&state.pool)
                .await
                .map_err(ApiError::internal)?
            }
        } else {
            None
        }
    } else {
        None
    };
    let payload_json = exact_projection.or(retained_projection);
    if current.is_none() && payload_json.is_none() {
        return Ok(None);
    }
    let status = if payload_json.is_some()
        && matches!(
            status.as_str(),
            "failed" | "cancelled" | "superseded" | "not_applicable" | "blocked_config"
        ) {
        "ready".to_owned()
    } else {
        status
    };
    let payload = payload_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| json!({}));
    Ok(Some((status, payload)))
}

/// Read a projection for a public source identity without falling back to a
/// retained projection from another source hash. Public Release pages must
/// never inherit content derived from a private compare snapshot.
pub async fn read_global_resource_exact(
    state: &AppState,
    resource_type: &str,
    resource_id: &str,
    pipeline: &str,
    variant: &str,
    expected_source_hash: &str,
) -> Result<Option<(String, Value)>, ApiError> {
    if content_identity_upgrade::is_complete(&state.pool)
        .await
        .map_err(ApiError::internal)?
    {
        let key = crate::content_source_identity::ContentWorkIdentity {
            canonical_resource_type: resource_type.to_owned(),
            canonical_resource_id: resource_id.to_owned(),
            pipeline: pipeline.to_owned(),
            variant: variant.to_owned(),
            target_lang: "zh-CN".to_owned(),
            source_hash: expected_source_hash.to_owned(),
            protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
        };
        let identity_id =
            crate::content_source_identity::identity_id_for(&key).map_err(ApiError::internal)?;
        let payload = sqlx::query_scalar::<_, String>(
            "SELECT payload_json FROM content_current_result_projections WHERE identity_id = ?",
        )
        .bind(&identity_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(ApiError::internal)?
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let status = work_for_identity(&state.pool, &key)
            .await?
            .map(|work| work.status);
        if payload.is_none() && status.is_none() {
            return Ok(None);
        }
        return Ok(Some((
            if payload.is_some() {
                "ready".to_owned()
            } else {
                status.unwrap_or_else(|| "ready".to_owned())
            },
            payload.unwrap_or_else(|| json!({})),
        )));
    }

    let model_profile = current_model_profile(state).await;
    let current = sqlx::query_as::<_, (String, String)>(
        "SELECT id, status FROM content_work_items WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND source_hash = ? AND protocol_version = ? AND model_profile = ? ORDER BY datetime(updated_at) DESC, id DESC LIMIT 1",
    )
    .bind(resource_type)
    .bind(resource_id)
    .bind(pipeline)
    .bind(variant)
    .bind(expected_source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(&model_profile)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)?;
    let payload = sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM content_result_projections WHERE canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = 'zh-CN' AND protocol_version = ? AND source_hash = ? ORDER BY CASE WHEN model_profile = ? THEN 0 ELSE 1 END, datetime(updated_at) DESC, id DESC LIMIT 1",
    )
    .bind(resource_type)
    .bind(resource_id)
    .bind(pipeline)
    .bind(variant)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .bind(expected_source_hash)
    .bind(&model_profile)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)?
    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    if payload.is_none() && current.is_none() {
        return Ok(None);
    }
    Ok(Some((
        if payload.is_some() {
            "ready".to_owned()
        } else {
            current
                .map(|(_, status)| status)
                .unwrap_or_else(|| "ready".to_owned())
        },
        payload.unwrap_or_else(|| json!({})),
    )))
}

#[allow(clippy::too_many_arguments)]
pub async fn latest_request_id_for_resource(
    state: &AppState,
    requester_id: &str,
    resource_type: &str,
    resource_id: &str,
    pipeline: &str,
    variant: &str,
    target_lang: &str,
    source_hash: &str,
) -> Result<Option<String>, ApiError> {
    sqlx::query_scalar::<_, String>(
        "SELECT l.request_id FROM content_request_links l JOIN content_work_items w ON w.id = l.work_item_id WHERE l.requester_id = ? AND w.canonical_resource_type = ? AND w.canonical_resource_id = ? AND w.pipeline = ? AND w.variant = ? AND w.target_lang = ? AND w.source_hash = ? AND w.protocol_version = ? ORDER BY datetime(l.created_at) DESC, l.request_id DESC LIMIT 1",
    )
    .bind(requester_id)
    .bind(resource_type)
    .bind(resource_id)
    .bind(pipeline)
    .bind(variant)
    .bind(target_lang)
    .bind(source_hash)
    .bind(GLOBAL_PROTOCOL_VERSION)
    .fetch_optional(&state.pool)
    .await
    .map_err(ApiError::internal)
}

pub async fn retry_request(
    state: &AppState,
    user_id: &str,
    request_id: &str,
) -> Result<(StatusCode, Value), ApiError> {
    retry_request_inner(state, user_id, request_id, false).await
}

pub(crate) async fn retry_incompatible_request(
    state: &AppState,
    user_id: &str,
    request_id: &str,
) -> Result<(StatusCode, Value), ApiError> {
    retry_request_inner(state, user_id, request_id, true).await
}

pub(crate) fn release_reading_projection_is_incompatible(projection: &Value) -> bool {
    let Some(raw_reading) = projection.get("reading") else {
        return false;
    };
    let Ok(mut reading) = serde_json::from_value::<crate::translation_types::ReleaseReadingResult>(
        raw_reading.clone(),
    ) else {
        return true;
    };
    reading.normalize_references().is_err() || reading.validate().is_err()
}

async fn retry_request_inner(
    state: &AppState,
    user_id: &str,
    request_id: &str,
    allow_incompatible_ready: bool,
) -> Result<(StatusCode, Value), ApiError> {
    // Manual retry is a scheduler command, serialized through the same writer
    // boundary as claims. The API layer delegates authorization and shaping.
    let breaker_open = provider_breaker_open(state).await;
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate_with_priority(
            &state.pool,
            "content_processing_retry",
            crate::sqlite_write::SqliteWritePriority::Foreground,
        )
        .await
        .map_err(ApiError::internal)?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut()).await?;
    let configuration_valid =
        has_valid_runtime_configuration_in_transaction(state, tx.as_transaction_mut())
            .await
            .map_err(ApiError::internal)?;
    let mut row = sqlx::query_as::<_, WorkRow>(
        "SELECT w.id, w.canonical_resource_type, w.canonical_resource_id, w.pipeline, w.variant, w.target_lang, w.source_hash, w.protocol_version, w.model_profile, w.source_snapshot_json, w.configuration_fingerprint, w.status, w.priority, w.cache_hit, w.token_estimate, w.batch_id, w.attempt_count, w.next_retry_at, w.retry_expires_at, w.retry_after_at, w.created_at FROM content_request_links l JOIN content_work_items w ON w.id = l.work_item_id WHERE l.request_id = ? AND l.requester_id = ? LIMIT 1",
    )
    .bind(request_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "translation request not found"))?;
    let requested_row = row.clone();
    let key = identity_from_work(&row);
    let now = Utc::now().to_rfc3339();
    let identity_id =
        content_identity_upgrade::ensure_identity_registered(tx.as_transaction_mut(), &key, &now)
            .await
            .map_err(ApiError::internal)?;
    content_identity_upgrade::ensure_all_identity_members(
        tx.as_transaction_mut(),
        &key,
        &identity_id,
        &now,
    )
    .await
    .map_err(ApiError::internal)?;
    content_identity_upgrade::ensure_current_projection_for_key(
        tx.as_transaction_mut(),
        &identity_id,
        &now,
    )
    .await
    .map_err(ApiError::internal)?;
    let producer_ref = sqlx::query_scalar::<_, String>(
        "SELECT producer_ref FROM content_request_links WHERE request_id = ? LIMIT 1",
    )
    .bind(request_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::internal)?;
    if let Some(current) =
        newer_work_for_resource_in_transaction(tx.as_transaction_mut(), &requested_row)
            .await
            .map_err(ApiError::internal)?
    {
        if requested_row.status != "superseded" {
            supersede_work_in_transaction(
                tx.as_transaction_mut(),
                &requested_row,
                Some(&current.id),
                "newer_source_detected_before_manual_retry",
            )
            .await
            .map_err(ApiError::internal)?;
        }
        let new_request_id = local_id::generate_local_id().to_string();
        insert_request_link(
            tx.as_transaction_mut(),
            &new_request_id,
            &current.id,
            user_id,
            "async",
            &producer_ref,
        )
        .await
        .map_err(ApiError::internal)?;
        record_work_admission_event(
            tx.as_transaction_mut(),
            WorkAdmissionEvent {
                work_item_id: &requested_row.id,
                event_type: "admission_rejected_superseded",
                replaced_by_work_item_id: Some(&current.id),
                source_hash: &requested_row.source_hash,
                source_snapshot_json: &requested_row.source_snapshot_json,
                producer_ref: &producer_ref,
                requester_id: Some(user_id),
                reason_code: "manual_retry_redirected_to_current_source",
            },
        )
        .await
        .map_err(ApiError::internal)?;
        let current_projection = load_projection(tx.as_transaction_mut(), &current)
            .await
            .map_err(ApiError::internal)?;
        tx.commit().await.map_err(ApiError::internal)?;
        let mut body = public_response(&current, &new_request_id, current_projection);
        body["status"] = Value::String(current.status.clone());
        body["result"]["status"] = Value::String(current.status.clone());
        body["error"] = json!({
            "code": "content_processing_superseded",
            "message": "the requested source version was superseded; polling the current source version",
            "superseded_work_item_id": requested_row.id,
            "current_work_item_id": current.id,
        });
        return Ok((StatusCode::CONFLICT, body));
    }
    if let Some(current) = work_for_identity_in_transaction(tx.as_transaction_mut(), &key)
        .await
        .map_err(ApiError::internal)?
    {
        row = current;
    }
    let projection = load_projection(tx.as_transaction_mut(), &row)
        .await
        .map_err(ApiError::internal)?;
    if matches!(
        row.status.as_str(),
        "queued" | "running" | "deferred_provider"
    ) {
        let new_request_id = local_id::generate_local_id().to_string();
        insert_request_link(
            tx.as_transaction_mut(),
            &new_request_id,
            &row.id,
            user_id,
            "async",
            &producer_ref,
        )
        .await
        .map_err(ApiError::internal)?;
        tx.commit().await.map_err(ApiError::internal)?;
        let mut body = active_response(&row, &new_request_id, projection);
        body["result"]["producer_ref"] = Value::String(producer_ref.clone());
        return Ok((StatusCode::CONFLICT, body));
    }
    if allow_incompatible_ready
        && row.status == "ready"
        && matches!(
            row.variant.as_str(),
            translations::RELEASE_READING_AUTHORIZED_VARIANT
                | translations::RELEASE_READING_PUBLIC_VARIANT
        )
        && projection
            .as_ref()
            .is_some_and(release_reading_projection_is_incompatible)
    {
        sqlx::query(
            "UPDATE content_work_items SET status = 'failed', failure_class = 'output_contract_invalid', retry_after_at = NULL, finished_at = NULL, updated_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'ready'",
        )
        .bind(&row.id)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::internal)?;
        row.status = "failed".to_owned();
        row.retry_after_at = None;
    }
    if row.status != "failed" {
        tx.commit().await.map_err(ApiError::internal)?;
        return Ok((
            StatusCode::CONFLICT,
            public_response(&row, request_id, projection),
        ));
    }
    if let Some(retry_after) = row.retry_after_at.as_deref()
        && retry_after > Utc::now().to_rfc3339().as_str()
    {
        let new_request_id = local_id::generate_local_id().to_string();
        insert_request_link(
            tx.as_transaction_mut(),
            &new_request_id,
            &row.id,
            user_id,
            "async",
            &producer_ref,
        )
        .await
        .map_err(ApiError::internal)?;
        tx.commit().await.map_err(ApiError::internal)?;
        let mut body = active_response(&row, &new_request_id, projection);
        body["result"]["producer_ref"] = Value::String(producer_ref.clone());
        body["error"]["code"] = Value::String("content_processing_retry_cooldown".to_owned());
        return Ok((StatusCode::TOO_MANY_REQUESTS, body));
    }
    let request_id = local_id::generate_local_id().to_string();
    let retry_status = if !configuration_valid {
        "blocked_config"
    } else if breaker_open {
        "deferred_provider"
    } else {
        "queued"
    };
    let next_retry_at = (configuration_valid && breaker_open)
        .then(|| (Utc::now() + chrono::Duration::seconds(PROVIDER_DEFER_SECS)).to_rfc3339());
    let retry_expires_at = (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
    let previous_attempt_no = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(attempt_no) FROM content_attempt_events WHERE work_item_id = ?",
    )
    .bind(&row.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(ApiError::internal)?
    .unwrap_or(row.attempt_count)
    .max(row.attempt_count)
    .max(0);
    let next_attempt_no = previous_attempt_no.saturating_add(1);
    sqlx::query("UPDATE content_work_items SET status = ?, priority = 3, failure_class = CASE WHEN ? = 'blocked_config' THEN 'configuration' ELSE NULL END, next_retry_at = ?, retry_expires_at = CASE WHEN ? = 'blocked_config' THEN retry_expires_at WHEN retry_expires_at IS NULL OR julianday(retry_expires_at) <= julianday('now') THEN ? ELSE retry_expires_at END, retry_after_at = NULL, finished_at = NULL, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(retry_status)
        .bind(retry_status)
        .bind(&next_retry_at)
        .bind(retry_status)
        .bind(&retry_expires_at)
        .bind(&row.id)
        .execute(&mut *tx)
        .await
        .map_err(ApiError::internal)?;
    insert_request_link(
        tx.as_transaction_mut(),
        &request_id,
        &row.id,
        user_id,
        "async",
        &producer_ref,
    )
    .await
    .map_err(ApiError::internal)?;
    if retry_status != "blocked_config" {
        sqlx::query("INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, next_retry_at, created_at) VALUES (?, ?, ?, 'manual_retry', 'attempt_queued', ?, 1, ?, CURRENT_TIMESTAMP)")
            .bind(local_id::generate_local_id().to_string())
            .bind(&row.id)
            .bind(next_attempt_no)
            .bind(retry_status)
            .bind(&next_retry_at)
            .execute(&mut *tx)
            .await
            .map_err(ApiError::internal)?;
    }
    tx.commit().await.map_err(ApiError::internal)?;
    if retry_status == "queued" {
        CONTENT_CLAIM_ADMISSION.wake();
    }
    let mut body = public_response(&row, &request_id, projection);
    body["status"] = Value::String(retry_status.to_owned());
    body["result"]["status"] = Value::String(retry_status.to_owned());
    body["result"]["producer_ref"] = Value::String(producer_ref);
    Ok((StatusCode::ACCEPTED, body))
}

#[cfg(test)]
async fn claim_next(state: &AppState, manual_limit: i64) -> Result<Option<WorkRow>> {
    #[cfg(test)]
    {
        let _test_claim_guard = CONTENT_CLAIM_TEST_SERIALIZER.lock().await;
        let test_admission = ClaimAdmission::new();
        return claim_next_with_admission(state, manual_limit, &test_admission).await;
    }
    #[cfg(not(test))]
    claim_next_with_admission(state, manual_limit, &CONTENT_CLAIM_ADMISSION).await
}

async fn claim_next_with_admission(
    state: &AppState,
    manual_limit: i64,
    claim_admission: &ClaimAdmission,
) -> Result<Option<WorkRow>> {
    let mut admission = match claim_admission.try_admit() {
        ClaimAdmissionResult::Admitted(guard) => guard,
        ClaimAdmissionResult::Coalesced => {
            tracing::debug!(event = "claim_coalesced", lane = "content_processing_claim");
            return Ok(None);
        }
        ClaimAdmissionResult::CoolingDown => {
            tracing::debug!(
                event = "background_admission_denied",
                lane = "content_processing_claim"
            );
            return Ok(None);
        }
    };
    tracing::debug!(event = "claim_admitted", lane = "content_processing_claim");
    let has_queued = match has_queued_content_work_item(state, manual_limit).await {
        Ok(has_queued) => has_queued,
        Err(error) => {
            admission.fail();
            return Err(error);
        }
    };
    if !has_queued {
        admission.empty();
        tracing::debug!(
            event = "claim_probe_empty",
            lane = "content_processing_claim"
        );
        return Ok(None);
    }
    let result = claim_next_admitted(state, manual_limit).await;
    match result.as_ref() {
        Ok(Some(_)) => admission.success(),
        Ok(None) => {
            tracing::debug!(
                event = "claim_progressed_without_work",
                lane = "content_processing_claim",
                "claim precheck found work, but the admitted transaction did not return a work item"
            );
            admission.success();
        }
        Err(error) if is_sqlite_write_deadline_error(error.as_ref()) => {
            admission.fail();
            tracing::warn!(event = "writer_deadline", lane = "content_processing_claim");
        }
        Err(error) if is_sqlite_background_admission_error(error.as_ref()) => {
            admission.fail();
            tracing::debug!(
                event = "background_admission_denied",
                lane = "content_processing_claim"
            );
        }
        Err(_) => admission.fail(),
    }
    result
}

async fn has_queued_content_work_item(state: &AppState, manual_limit: i64) -> Result<bool> {
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM content_work_items WHERE status = 'queued' AND evidence_status IN ('not_required', 'ready') AND (next_retry_at IS NULL OR datetime(next_retry_at) <= datetime('now')) AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime('now')) AND ((priority < 3 AND datetime(created_at) <= datetime('now', '-60 seconds')) OR (priority >= 3 AND EXISTS (SELECT 1 FROM content_attempt_events pending WHERE pending.work_item_id = content_work_items.id AND pending.event_type = 'attempt_queued' AND pending.trigger = 'manual_retry' AND NOT EXISTS (SELECT 1 FROM content_attempt_events started WHERE started.work_item_id = pending.work_item_id AND started.attempt_no = pending.attempt_no AND started.event_type = 'attempt_started')) AND (SELECT COUNT(*) FROM content_batches WHERE status = 'running' AND trigger_reason = 'manual_retry') < ?)) LIMIT 1)",
    )
    .bind(manual_limit)
    .fetch_one(&state.pool)
    .await
    .context("probe queued content work item")?;
    Ok(exists != 0)
}

async fn claim_next_admitted(state: &AppState, manual_limit: i64) -> Result<Option<WorkRow>> {
    claim_next_admitted_inner(state, manual_limit, || {}).await
}

#[cfg(test)]
async fn claim_next_admitted_with_hook<F>(
    state: &AppState,
    manual_limit: i64,
    before_settings_lock: F,
) -> Result<Option<WorkRow>>
where
    F: FnOnce() + Send,
{
    claim_next_admitted_inner(state, manual_limit, before_settings_lock).await
}

async fn claim_next_admitted_inner<F>(
    state: &AppState,
    manual_limit: i64,
    before_settings_lock: F,
) -> Result<Option<WorkRow>>
where
    F: FnOnce() + Send,
{
    // Maintenance and route discovery happen before the short claim transaction.
    if current_mode(&state.pool).await? != ContentProcessingMode::Global {
        return Ok(None);
    }
    before_settings_lock();
    let _runtime_settings_guard = crate::admin_runtime::runtime_settings_update_lock()
        .lock()
        .await;
    let mut route_tx = state.pool.begin().await?;
    let persisted_models =
        crate::admin_runtime::load_llm_models_in_transaction(&mut route_tx, &state.config).await?;
    route_tx.commit().await?;
    state
        .llm_scheduler
        .set_model_routing(persisted_models)
        .await;
    let attempt_snapshot = current_attempt_route_snapshot(state).await;

    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_claim")
        .await?;
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut *tx)
            .await?;
    if mode
        .as_deref()
        .map(ContentProcessingMode::parse)
        .transpose()?
        != Some(ContentProcessingMode::Global)
    {
        tx.rollback().await?;
        return Ok(None);
    }
    let Some(row) = sqlx::query_as::<_, WorkRow>(
        "SELECT id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, batch_id, attempt_count, next_retry_at, retry_expires_at, retry_after_at, created_at FROM content_work_items WHERE status = 'queued' AND evidence_status IN ('not_required', 'ready') AND (next_retry_at IS NULL OR datetime(next_retry_at) <= datetime('now')) AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime('now')) AND ((priority < 3 AND datetime(created_at) <= datetime('now', '-60 seconds')) OR (priority >= 3 AND EXISTS (SELECT 1 FROM content_attempt_events pending WHERE pending.work_item_id = content_work_items.id AND pending.event_type = 'attempt_queued' AND pending.trigger = 'manual_retry' AND NOT EXISTS (SELECT 1 FROM content_attempt_events started WHERE started.work_item_id = pending.work_item_id AND started.attempt_no = pending.attempt_no AND started.event_type = 'attempt_started')) AND (SELECT COUNT(*) FROM content_batches WHERE status = 'running' AND trigger_reason = 'manual_retry') < ?)) ORDER BY priority DESC, datetime(created_at) ASC, id ASC LIMIT 1",
    )
    .bind(manual_limit)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(None);
    };
    if let Some(current) =
        newer_work_for_resource_in_transaction(tx.as_transaction_mut(), &row).await?
    {
        sqlx::query("UPDATE content_work_items SET status = 'superseded', next_retry_at = NULL, retry_after_at = NULL, finished_at = COALESCE(finished_at, CURRENT_TIMESTAMP), updated_at = CURRENT_TIMESTAMP WHERE id = ? AND status = 'queued'")
            .bind(&row.id)
            .execute(&mut *tx)
            .await?;
        record_work_admission_event(
            tx.as_transaction_mut(),
            WorkAdmissionEvent {
                work_item_id: &row.id,
                event_type: "reconciliation_superseded",
                replaced_by_work_item_id: Some(&current.id),
                source_hash: &row.source_hash,
                source_snapshot_json: &row.source_snapshot_json,
                producer_ref: "",
                requester_id: None,
                reason_code: "newer_source_exists_at_claim",
            },
        )
        .await?;
        tx.commit().await?;
        return Ok(None);
    }
    let Some(attempt_snapshot) = attempt_snapshot else {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE content_work_items SET status = 'blocked_config', failure_class = 'configuration', next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .bind(&now)
        .bind(&row.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(None);
    };
    let batch_id = local_id::generate_local_id().to_string();
    let attempt_id = local_id::generate_local_id().to_string();
    let pending_attempt = sqlx::query_as::<_, (i64, String)>(
        "SELECT e.attempt_no, e.trigger FROM content_attempt_events e WHERE e.work_item_id = ? AND e.event_type = 'attempt_queued' AND NOT EXISTS (SELECT 1 FROM content_attempt_events started WHERE started.work_item_id = e.work_item_id AND started.attempt_no = e.attempt_no AND started.event_type = 'attempt_started') ORDER BY e.attempt_no DESC LIMIT 1",
    )
    .bind(&row.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (next_attempt_no, trigger_reason) = pending_attempt
        .map(|(attempt_no, trigger)| (attempt_no.max(1), trigger))
        .unwrap_or_else(|| {
            (
                row.attempt_count.max(0).saturating_add(1),
                if row.priority >= 3 {
                    "manual_retry".to_owned()
                } else {
                    "initial".to_owned()
                },
            )
        });
    let now = Utc::now().to_rfc3339();
    let lease_expires_at =
        (Utc::now() + chrono::Duration::seconds(GLOBAL_WORK_LEASE_SECS)).to_rfc3339();
    let attempt_profile = attempt_snapshot
        .route_models
        .first()
        .cloned()
        .ok_or_else(|| anyhow!("valid attempt route snapshot has no models"))?;
    sqlx::query("INSERT INTO content_batches (id, partition_key, target_lang, protocol_version, model_profile, trigger_reason, worker_id, worker_kind, request_count, item_count, estimated_input_tokens, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'content-general-1', 'general', (SELECT COUNT(*) FROM content_request_links WHERE work_item_id = ?), 1, ?, 'running', ?, ?)")
        .bind(&batch_id)
        .bind(format!("{}:{}", row.target_lang, attempt_profile))
        .bind(&row.target_lang)
    .bind(&row.protocol_version)
    .bind(&attempt_profile)
    .bind(trigger_reason.as_str())
        .bind(&row.id)
        .bind(row.token_estimate)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO content_batch_items (id, batch_id, work_item_id, item_index, request_count, token_estimate, created_at, updated_at) VALUES (?, ?, ?, 0, (SELECT COUNT(*) FROM content_request_links WHERE work_item_id = ?), ?, ?, ?)")
        .bind(local_id::generate_local_id().to_string())
        .bind(&batch_id)
        .bind(&row.id)
        .bind(&row.id)
        .bind(row.token_estimate)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE content_work_items SET status = 'running', batch_id = ?, attempt_count = ?, started_at = ?, lease_owner = 'content-general-1', lease_expires_at = ?, updated_at = ? WHERE id = ?")
        .bind(&batch_id)
        .bind(next_attempt_no)
        .bind(&now)
        .bind(&lease_expires_at)
        .bind(&now)
        .bind(&row.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, configuration_snapshot_json, route_snapshot_json, configuration_fingerprint, created_at) VALUES (?, ?, ?, ?, 'attempt_started', ?, ?, ?, ?)")
        .bind(&attempt_id)
        .bind(&row.id)
        .bind(next_attempt_no)
        .bind(trigger_reason)
        .bind(&attempt_snapshot.configuration_snapshot_json)
        .bind(&attempt_snapshot.route_snapshot_json)
        .bind(&attempt_snapshot.configuration_fingerprint)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(WorkRow {
        status: "running".to_owned(),
        batch_id: Some(batch_id),
        attempt_count: next_attempt_no,
        attempt_configuration_snapshot_json: Some(attempt_snapshot.configuration_snapshot_json),
        attempt_route_snapshot_json: Some(attempt_snapshot.route_snapshot_json),
        attempt_configuration_fingerprint: Some(attempt_snapshot.configuration_fingerprint),
        ..row
    }))
}

async fn renew_global_work_lease(state: &AppState, work: &WorkRow) -> Result<bool> {
    let now = Utc::now();
    let now_text = now.to_rfc3339();
    let lease_expires_at = (now + chrono::Duration::seconds(GLOBAL_WORK_LEASE_SECS)).to_rfc3339();
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_lease_heartbeat")
        .await?;
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut *tx)
            .await?;
    if mode.as_deref() != Some(ContentProcessingMode::Global.as_str()) {
        tx.rollback().await?;
        return Ok(false);
    }
    let updated = sqlx::query("UPDATE content_work_items SET lease_expires_at = ?, updated_at = ? WHERE id = ? AND status = 'running' AND attempt_count = ? AND lease_owner = 'content-general-1' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) > julianday(?)")
        .bind(&lease_expires_at)
        .bind(&now_text)
        .bind(&work.id)
        .bind(work.attempt_count)
        .bind(&now_text)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(updated.rows_affected() == 1)
}

#[derive(Debug, Default)]
struct RecoveryBatch {
    retryable_ids: Vec<String>,
    provider_expired_ids: Vec<String>,
    running_expired_ids: Vec<String>,
}

impl RecoveryBatch {
    fn is_empty(&self) -> bool {
        self.retryable_ids.is_empty()
            && self.provider_expired_ids.is_empty()
            && self.running_expired_ids.is_empty()
    }

    fn wakes_claim_worker(&self) -> bool {
        !self.retryable_ids.is_empty() || !self.running_expired_ids.is_empty()
    }
}

fn push_recovery_ids(query: &mut QueryBuilder<'_, Sqlite>, ids: &[String]) {
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            query.push(", ");
        }
        query.push_bind(id.clone());
    }
}

async fn load_recovery_batch(state: &AppState, now: &str) -> Result<RecoveryBatch> {
    let rows = sqlx::query(
        "SELECT id, recovery_kind FROM (SELECT id, 0 AS recovery_kind FROM content_work_items WHERE status IN ('failed', 'deferred_provider') AND next_retry_at IS NOT NULL AND datetime(next_retry_at) <= datetime(?) AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime(?)) UNION ALL SELECT id, 1 AS recovery_kind FROM content_work_items WHERE status = 'deferred_provider' AND retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(?) UNION ALL SELECT id, 2 AS recovery_kind FROM content_work_items WHERE status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday(?)) ORDER BY recovery_kind, id LIMIT ?",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(GLOBAL_RECOVERY_BATCH_SIZE as i64)
    .fetch_all(&state.pool)
    .await
    .context("load bounded content recovery batch")?;

    let mut batch = RecoveryBatch::default();
    for row in rows {
        let id: String = row.try_get("id")?;
        match row.try_get::<i64, _>("recovery_kind")? {
            0 => batch.retryable_ids.push(id),
            1 => batch.provider_expired_ids.push(id),
            2 => batch.running_expired_ids.push(id),
            kind => anyhow::bail!("unknown content recovery kind {kind}"),
        }
    }
    Ok(batch)
}

#[cfg(test)]
async fn recover_due(state: &AppState) -> Result<()> {
    recover_due_with_admission(state, &CONTENT_CLAIM_ADMISSION).await
}

async fn recover_due_with_admission(
    state: &AppState,
    claim_admission: &ClaimAdmission,
) -> Result<()> {
    let Some(_recovery_guard) = state
        .sqlite_writer
        .try_admit_background_lane("content_processing_recover", GLOBAL_RECOVERY_CADENCE)
    else {
        return Ok(());
    };

    let supersession_admitted = state
        .sqlite_writer
        .admit_background_lane(GLOBAL_SUPERSESSION_LANE, GLOBAL_SUPERSESSION_CADENCE);

    let now = Utc::now().to_rfc3339();
    let batch = load_recovery_batch(state, &now).await?;
    if batch.is_empty() {
        if supersession_admitted {
            run_supersession_batch(state).await?;
        }
        return Ok(());
    }

    tracing::debug!(
        event = "content_recovery_batch",
        lane = "content_processing_recover",
        batch_size = batch.retryable_ids.len()
            + batch.provider_expired_ids.len()
            + batch.running_expired_ids.len(),
        retryable = batch.retryable_ids.len(),
        provider_expired = batch.provider_expired_ids.len(),
        running_expired = batch.running_expired_ids.len(),
        "content recovery batch admitted"
    );

    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_recover")
        .await?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut()).await?;
    recover_due_batch(tx.as_transaction_mut(), &batch, &now).await?;
    tx.commit().await?;
    drop(_lock);
    if batch.wakes_claim_worker() {
        claim_admission.wake();
    }
    if supersession_admitted {
        run_supersession_batch(state).await?;
    }
    Ok(())
}

async fn recover_due_batch(
    tx: &mut Transaction<'_, Sqlite>,
    batch: &RecoveryBatch,
    now: &str,
) -> Result<()> {
    if !batch.retryable_ids.is_empty() {
        let mut insert_events = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, created_at) SELECT lower(hex(randomblob(16))), id, CASE WHEN attempt_count < 1 THEN 1 ELSE attempt_count + 1 END, 'automatic_recovery', 'attempt_queued', 'queued', 1, ",
        );
        insert_events
            .push_bind(now)
            .push(" FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut insert_events, &batch.retryable_ids);
        insert_events.push(") AND status IN ('failed', 'deferred_provider') AND next_retry_at IS NOT NULL AND datetime(next_retry_at) <= datetime(").push_bind(now).push(") AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime(").push_bind(now).push("))");
        insert_events.build().execute(&mut **tx).await?;

        let mut update_items = QueryBuilder::<Sqlite>::new(
            "UPDATE content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 SET status = 'queued', priority = 0, next_retry_at = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = ",
        );
        update_items.push_bind(now).push(" WHERE id IN (");
        push_recovery_ids(&mut update_items, &batch.retryable_ids);
        update_items.push(") AND status IN ('failed', 'deferred_provider') AND next_retry_at IS NOT NULL AND datetime(next_retry_at) <= datetime(").push_bind(now).push(") AND (retry_expires_at IS NULL OR datetime(retry_expires_at) > datetime(").push_bind(now).push("))");
        update_items.build().execute(&mut **tx).await?;
    }

    if !batch.provider_expired_ids.is_empty() {
        let mut update_provider = QueryBuilder::<Sqlite>::new(
            "UPDATE content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 SET status = 'failed', failure_class = 'provider_unavailable', next_retry_at = NULL, retry_expires_at = NULL, retry_after_at = NULL, updated_at = ",
        );
        update_provider.push_bind(now).push(" WHERE id IN (");
        push_recovery_ids(&mut update_provider, &batch.provider_expired_ids);
        update_provider.push(") AND status = 'deferred_provider' AND retry_expires_at IS NOT NULL AND datetime(retry_expires_at) <= datetime(").push_bind(now).push(")");
        update_provider.build().execute(&mut **tx).await?;

        let mut update_events = QueryBuilder::<Sqlite>::new(
            "UPDATE content_attempt_events SET result_status = 'failed', error_code = 'provider_unavailable', error_summary = 'provider cooldown expired', failure_class = 'provider_unavailable', retry_eligible = 0, next_retry_at = NULL WHERE event_type = 'attempt_completed' AND result_status = 'deferred_provider' AND work_item_id IN (",
        );
        push_recovery_ids(&mut update_events, &batch.provider_expired_ids);
        update_events.push(") AND EXISTS (SELECT 1 FROM content_work_items w INDEXED BY sqlite_autoindex_content_work_items_1 WHERE w.id = content_attempt_events.work_item_id AND w.status = 'failed' AND w.failure_class = 'provider_unavailable' AND w.next_retry_at IS NULL AND w.retry_expires_at IS NULL)");
        update_events.build().execute(&mut **tx).await?;

        let mut insert_completed = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, failure_class, retry_eligible, created_at) SELECT lower(hex(randomblob(16))), w.id, COALESCE((SELECT MAX(pending.attempt_no) FROM content_attempt_events pending WHERE pending.work_item_id = w.id AND pending.event_type = 'attempt_queued'), (SELECT MAX(started.attempt_no) FROM content_attempt_events started WHERE started.work_item_id = w.id AND started.event_type = 'attempt_started'), CASE WHEN w.attempt_count < 1 THEN 1 ELSE w.attempt_count END), 'automatic_recovery', 'attempt_completed', 'failed', 'provider_unavailable', 'provider_unavailable', 0, ",
        );
        insert_completed
            .push_bind(now)
            .push(" FROM content_work_items w INDEXED BY sqlite_autoindex_content_work_items_1 WHERE w.id IN (");
        push_recovery_ids(&mut insert_completed, &batch.provider_expired_ids);
        insert_completed.push(") AND w.status = 'failed' AND w.failure_class = 'provider_unavailable' AND w.next_retry_at IS NULL AND w.retry_expires_at IS NULL AND NOT EXISTS (SELECT 1 FROM content_attempt_events completed WHERE completed.work_item_id = w.id AND completed.event_type = 'attempt_completed')");
        insert_completed.build().execute(&mut **tx).await?;

        let mut update_batch_items = QueryBuilder::<Sqlite>::new(
            "UPDATE content_batch_items SET result_status = 'failed', error_code = 'provider_unavailable', error_summary = 'provider cooldown expired', updated_at = ",
        );
        update_batch_items
            .push_bind(now)
            .push(" WHERE result_status = 'deferred_provider' AND (batch_id, work_item_id) IN (SELECT batch_id, id FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut update_batch_items, &batch.provider_expired_ids);
        update_batch_items.push(") AND status = 'failed' AND failure_class = 'provider_unavailable' AND next_retry_at IS NULL AND retry_expires_at IS NULL)");
        update_batch_items.build().execute(&mut **tx).await?;
    }

    if !batch.running_expired_ids.is_empty() {
        let mut update_batch_items = QueryBuilder::<Sqlite>::new(
            "UPDATE content_batch_items SET result_status = 'failed', error_code = 'runtime_lease_expired', updated_at = ",
        );
        update_batch_items
            .push_bind(now)
            .push(" WHERE (batch_id, work_item_id) IN (SELECT batch_id, id FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut update_batch_items, &batch.running_expired_ids);
        update_batch_items.push(") AND status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday(").push_bind(now).push("))");
        update_batch_items.build().execute(&mut **tx).await?;

        let mut update_batches = QueryBuilder::<Sqlite>::new(
            "UPDATE content_batches SET status = 'failed', error_code = 'runtime_lease_expired', error_summary = 'worker lease expired', finished_at = ",
        );
        update_batches
            .push_bind(now)
            .push(", updated_at = ")
            .push_bind(now)
            .push(" WHERE id IN (SELECT batch_id FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut update_batches, &batch.running_expired_ids);
        update_batches.push(") AND status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday(").push_bind(now).push(") AND batch_id IS NOT NULL) AND status = 'running'");
        update_batches.build().execute(&mut **tx).await?;

        let mut insert_completed = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, created_at) SELECT lower(hex(randomblob(16))), id, attempt_count, 'automatic_recovery', 'attempt_completed', 'failed', 'runtime_lease_expired', 'worker lease expired', 'runtime_lease_expired', 1, ",
        );
        insert_completed
            .push_bind(now)
            .push(" FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut insert_completed, &batch.running_expired_ids);
        insert_completed.push(") AND status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday(").push_bind(now).push(")");
        insert_completed.build().execute(&mut **tx).await?;

        let recovery_retry_at = (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
        let recovery_expires_at = (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
        let mut update_items = QueryBuilder::<Sqlite>::new(
            "UPDATE content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 SET status = 'queued', priority = 0, lease_owner = NULL, lease_expires_at = NULL, next_retry_at = ",
        );
        update_items
            .push_bind(&recovery_retry_at)
            .push(", retry_expires_at = COALESCE(retry_expires_at, ")
            .push_bind(&recovery_expires_at)
            .push("), retry_after_at = ")
            .push_bind(&recovery_retry_at)
            .push(", updated_at = ")
            .push_bind(now)
            .push(" WHERE id IN (");
        push_recovery_ids(&mut update_items, &batch.running_expired_ids);
        update_items.push(") AND status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday(").push_bind(now).push(")");
        update_items.build().execute(&mut **tx).await?;

        let mut insert_queued = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, retry_eligible, next_retry_at, created_at) SELECT lower(hex(randomblob(16))), id, attempt_count + 1, 'automatic_recovery', 'attempt_queued', 1, ",
        );
        insert_queued
            .push_bind(&recovery_retry_at)
            .push(", ")
            .push_bind(now)
            .push(" FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN (");
        push_recovery_ids(&mut insert_queued, &batch.running_expired_ids);
        insert_queued
            .push(") AND status = 'queued' AND next_retry_at = ")
            .push_bind(&recovery_retry_at);
        insert_queued.build().execute(&mut **tx).await?;
    }

    Ok(())
}

async fn load_supersession_batch(
    pool: &SqlitePool,
    cursor: Option<&SupersessionCursor>,
) -> Result<SupersessionBatch> {
    let cursor_predicate = if cursor.is_some() {
        " AND (candidate.created_at, candidate.id) > (?, ?)"
    } else {
        ""
    };
    let candidate_sql = format!(
        "SELECT candidate.id, candidate.canonical_resource_type, candidate.canonical_resource_id, candidate.pipeline, candidate.variant, candidate.target_lang, candidate.source_hash, candidate.protocol_version, candidate.model_profile, candidate.source_snapshot_json, candidate.configuration_fingerprint, candidate.status, candidate.priority, candidate.cache_hit, candidate.token_estimate, candidate.batch_id, candidate.attempt_count, candidate.next_retry_at, candidate.retry_expires_at, candidate.retry_after_at, candidate.created_at FROM content_work_items AS candidate INDEXED BY idx_content_work_items_supersession_cursor WHERE candidate.status IN ('queued', 'failed', 'deferred_provider', 'blocked_config', 'ready') AND EXISTS (SELECT 1 FROM content_work_items AS active INDEXED BY idx_content_work_items_supersession_history WHERE active.id <> candidate.id AND active.status NOT IN ('cancelled', 'superseded') AND active.canonical_resource_type = candidate.canonical_resource_type AND active.canonical_resource_id = candidate.canonical_resource_id AND active.pipeline = candidate.pipeline AND active.variant = candidate.variant AND active.target_lang = candidate.target_lang AND active.protocol_version = candidate.protocol_version){cursor_predicate} ORDER BY candidate.created_at ASC, candidate.id ASC LIMIT ?"
    );
    let mut candidate_query = sqlx::query_as::<_, WorkRow>(&candidate_sql);
    if let Some(cursor) = cursor {
        candidate_query = candidate_query.bind(&cursor.created_at).bind(&cursor.id);
    }
    let candidates = candidate_query
        .bind(GLOBAL_SUPERSESSION_BATCH_SIZE as i64)
        .fetch_all(pool)
        .await?;

    let selected = candidates.len();
    let next_cursor = candidates.last().map(|candidate| SupersessionCursor {
        created_at: candidate.created_at.clone(),
        id: candidate.id.clone(),
    });
    if candidates.is_empty() {
        return Ok(SupersessionBatch::default());
    }

    let mut resource_candidates = HashMap::<OwnedWorkResourceKey, Vec<usize>>::new();
    for (index, candidate) in candidates.iter().enumerate() {
        resource_candidates
            .entry(OwnedWorkResourceKey::from(candidate))
            .or_default()
            .push(index);
    }
    let mut replacements: Vec<Option<WorkRow>> = (0..candidates.len()).map(|_| None).collect();
    let mut read_rows = 0;
    let mut read_pages = 0;
    let mut largest_read_page = 0;
    for (key, candidate_indexes) in resource_candidates {
        let mut resource_cursor: Option<SupersessionCursor> = None;
        loop {
            // Use a separate bounded reader request for each page. No writer permit or
            // long-lived read transaction spans pages, including unusually large histories.
            let cursor_predicate = if resource_cursor.is_some() {
                " AND (work.created_at, work.id) > (?, ?)"
            } else {
                ""
            };
            let sql = format!(
                "SELECT work.id, work.canonical_resource_type, work.canonical_resource_id, work.pipeline, work.variant, work.target_lang, work.source_hash, work.protocol_version, work.model_profile, work.source_snapshot_json, work.configuration_fingerprint, work.status, work.priority, work.cache_hit, work.token_estimate, work.batch_id, work.attempt_count, work.next_retry_at, work.retry_expires_at, work.retry_after_at, work.created_at FROM content_work_items AS work INDEXED BY idx_content_work_items_supersession_history WHERE work.status NOT IN ('cancelled', 'superseded') AND work.canonical_resource_type = ? AND work.canonical_resource_id = ? AND work.pipeline = ? AND work.variant = ? AND work.target_lang = ? AND work.protocol_version = ?{cursor_predicate} ORDER BY work.created_at ASC, work.id ASC LIMIT ?"
            );
            let mut query = sqlx::query_as::<_, WorkRow>(&sql)
                .bind(&key.canonical_resource_type)
                .bind(&key.canonical_resource_id)
                .bind(&key.pipeline)
                .bind(&key.variant)
                .bind(&key.target_lang)
                .bind(&key.protocol_version);
            if let Some(cursor) = &resource_cursor {
                query = query.bind(&cursor.created_at).bind(&cursor.id);
            }
            let rows = query
                .bind(GLOBAL_SUPERSESSION_READ_PAGE_SIZE as i64)
                .fetch_all(pool)
                .await?;
            read_pages += 1;
            read_rows += rows.len();
            largest_read_page = largest_read_page.max(rows.len());
            let page_complete = rows.len() < GLOBAL_SUPERSESSION_READ_PAGE_SIZE;
            resource_cursor = rows.last().map(|row| SupersessionCursor {
                created_at: row.created_at.clone(),
                id: row.id.clone(),
            });
            for current in rows {
                for &index in &candidate_indexes {
                    let candidate = &candidates[index];
                    if current.id == candidate.id
                        || !source_version_is_newer(
                            &current.source_snapshot_json,
                            &candidate.source_snapshot_json,
                        )
                    {
                        continue;
                    }
                    let replace = replacements[index].as_ref().is_none_or(|replacement| {
                        source_version_is_newer(
                            &current.source_snapshot_json,
                            &replacement.source_snapshot_json,
                        )
                    });
                    if replace {
                        replacements[index] = Some(current.clone());
                    }
                }
            }
            if page_complete {
                break;
            }
            tokio::task::yield_now().await;
        }
    }

    let changes = candidates
        .iter()
        .zip(replacements)
        .filter_map(|(work, replacement)| {
            replacement.map(|current| SupersessionChange {
                work_item_id: work.id.clone(),
                replacement_work_item_id: current.id,
                replacement_source_snapshot_json: current.source_snapshot_json,
                source_hash: work.source_hash.clone(),
                source_snapshot_json: work.source_snapshot_json.clone(),
            })
        })
        .collect();

    Ok(SupersessionBatch {
        selected,
        read_rows,
        read_pages,
        largest_read_page,
        next_cursor,
        changes,
    })
}

async fn apply_supersession_batch(state: &AppState, changes: &[SupersessionChange]) -> Result<u64> {
    if changes.is_empty() {
        return Ok(0);
    }
    let (_permit, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, GLOBAL_SUPERSESSION_LANE)
        .await?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut()).await?;
    let now = Utc::now().to_rfc3339();
    let mut changed = 0;
    for change in changes {
        let updated = sqlx::query(
            "UPDATE content_work_items SET status = 'superseded', next_retry_at = NULL, retry_after_at = NULL, finished_at = COALESCE(finished_at, ?), updated_at = ? WHERE id = ? AND source_hash = ? AND source_snapshot_json = ? AND status IN ('queued', 'failed', 'deferred_provider', 'blocked_config', 'ready') AND EXISTS (SELECT 1 FROM content_work_items AS replacement WHERE replacement.id = ? AND replacement.source_snapshot_json = ? AND replacement.status NOT IN ('cancelled', 'superseded'))",
        )
        .bind(&now)
        .bind(&now)
        .bind(&change.work_item_id)
        .bind(&change.source_hash)
        .bind(&change.source_snapshot_json)
        .bind(&change.replacement_work_item_id)
        .bind(&change.replacement_source_snapshot_json)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            continue;
        }
        record_work_admission_event(
            tx.as_transaction_mut(),
            WorkAdmissionEvent {
                work_item_id: &change.work_item_id,
                event_type: "reconciliation_superseded",
                replaced_by_work_item_id: Some(&change.replacement_work_item_id),
                source_hash: &change.source_hash,
                source_snapshot_json: &change.source_snapshot_json,
                producer_ref: "",
                requester_id: None,
                reason_code: "newer_source_exists",
            },
        )
        .await?;
        changed += 1;
    }
    tx.commit().await?;
    Ok(changed)
}

async fn run_supersession_batch(state: &AppState) -> Result<u64> {
    let Some(_lane_guard) = state
        .sqlite_writer
        .try_begin_background_lane(GLOBAL_SUPERSESSION_LANE)
    else {
        return Ok(0);
    };
    let stored_cursor = state
        .sqlite_writer
        .background_lane_cursor(GLOBAL_SUPERSESSION_LANE)
        .map(|(created_at, id)| SupersessionCursor { created_at, id });
    let batch = load_supersession_batch(&state.pool, stored_cursor.as_ref()).await?;
    let changed = apply_supersession_batch(state, &batch.changes).await?;
    let next_cursor = if batch.selected == 0 {
        None
    } else {
        batch
            .next_cursor
            .map(|cursor| (cursor.created_at, cursor.id))
    };
    state
        .sqlite_writer
        .set_background_lane_cursor(GLOBAL_SUPERSESSION_LANE, next_cursor);
    debug!(
        event = "content.supersession",
        selected = batch.selected,
        read_rows = batch.read_rows,
        read_pages = batch.read_pages,
        largest_read_page = batch.largest_read_page,
        reader_page_size = GLOBAL_SUPERSESSION_READ_PAGE_SIZE,
        changed,
        writer_batch_size = GLOBAL_SUPERSESSION_BATCH_SIZE,
        "bounded supersession batch completed"
    );
    Ok(changed)
}

async fn defer_queued_for_provider(state: &AppState) -> Result<()> {
    let routing = state
        .llm_scheduler
        .routing_status(state.config.ai.as_ref().map(|config| config.model.as_str()))
        .await;
    let retry_at = routing
        .model_statuses
        .iter()
        .filter_map(|model| model.cooldown_until.as_deref())
        .min()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            (Utc::now() + chrono::Duration::seconds(PROVIDER_DEFER_SECS)).to_rfc3339()
        });
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_defer_provider")
        .await?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut()).await?;
    sqlx::query("UPDATE content_work_items SET status = 'deferred_provider', priority = 0, next_retry_at = ?, retry_expires_at = COALESCE(retry_expires_at, ?), updated_at = CURRENT_TIMESTAMP WHERE status = 'queued'")
        .bind(&retry_at)
        .bind((Utc::now() + chrono::Duration::hours(24)).to_rfc3339())
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, next_retry_at, created_at) SELECT lower(hex(randomblob(16))), id, CASE WHEN attempt_count < 1 THEN 1 ELSE attempt_count + 1 END, 'system_requeue', 'attempt_queued', 'deferred_provider', 1, ?, CURRENT_TIMESTAMP FROM content_work_items WHERE status = 'deferred_provider' AND next_retry_at = ?")
        .bind(&retry_at)
        .bind(&retry_at)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) fn build_prompt(snapshot: &SourceSnapshot, pipeline: &str) -> (String, String) {
    if pipeline == crate::postgres_content::BRIEF_POLISH_PIPELINE {
        return build_brief_polish_prompt_pair(snapshot);
    }
    let is_release_reading =
        pipeline == "polishing" && snapshot.target_slots.iter().any(|slot| slot == "reading");
    let system = if is_release_reading {
        "你是严谨的 Release 阅读内容整理助手。只输出一个 JSON 对象，不要解释。顶层必须直接包含 target_slots 列出的字段，不要使用 output、result 或 data 包装，不要输出 Markdown 代码围栏。reading.version 必须对应 metadata 中的 Release tag（可省略仓库前缀、npm scope 与开头的 v），不得写成其他 Release 的版本。reading.changes 只放人类需要直接阅读的真实变化、限制、兼容性影响和必要操作；reading.machine_materials 与 reading.evidence 由服务端从冻结证据派生，模型输出的这两个字段会被忽略；禁止把功能、修复、迁移或操作建议放进 machine_materials。"
    } else if pipeline == "polishing" {
        "你是严谨的技术内容润色助手。只输出一个 JSON 对象，不要解释。JSON 顶层必须直接包含 target_slots 列出的字段；不要使用 output、result 或 data 包装，也不要输出 Markdown 代码围栏。保留事实、链接、代码和 Markdown 结构。"
    } else {
        "你是严谨的技术文档翻译助手。只输出一个 JSON 对象，不要解释。JSON 顶层必须直接包含 target_slots 列出的字段；不要使用 output、result 或 data 包装，也不要输出 Markdown 代码围栏。保留事实、链接、代码和 Markdown 结构。"
    };
    let user = json!({
        "source_blocks": snapshot
            .source_blocks
            .iter()
            .filter(|block| {
                block.slot != "source_observed_at" && block.slot != "source_revision_tiebreak"
            })
            .collect::<Vec<_>>(),
        "target_slots": snapshot.target_slots,
        "response_contract": if is_release_reading {
            "Return one JSON object with title_zh, summary_md, and reading directly at the top level. reading must be {version:string,outcome:'changes'|'insufficient',title:string|null,changes:[{text:string,versions:string[],references:[{label:string|null,url:string}]}],machine_materials:[{label:string,value:string}],evidence:[]}. reading.version must name the same Release as the metadata tag; a repository prefix, npm scope, or a leading v may be omitted. references may contain only necessary GitHub pull request, migration, security, or operational links; PR links are rendered as PR#number and other links require a concise label. Do not put links in prose. Return outcome='insufficient' only after the supplied release body and compare evidence have both been checked and no useful human-readable change remains. title_zh and summary_md are compatibility projections derived from the same reading facts; do not add author attribution, version-only repetition, or source sections."
        } else {
            "Return one JSON object with every declared target slot directly at the top level. Do not wrap it in output, result, or data. Do not use a Markdown code fence. Only declared target slots are persisted; extra scalar metadata is ignored."
        }
    })
        .to_string();
    (system.to_owned(), user)
}

/// Prompt for the whole-document daily-brief polish.
///
/// The editorial rules are the shared brief content contract
/// ([`crate::brief_content::build_brief_polish_prompt`]); this wrapper only adds
/// the JSON envelope the global worker persists as a projection.
fn build_brief_polish_prompt_pair(snapshot: &SourceSnapshot) -> (String, String) {
    let source_markdown = snapshot
        .source_blocks
        .iter()
        .find(|block| block.slot == "body_markdown")
        .map(|block| block.text.as_str())
        .unwrap_or_default();
    let system = "你是发布日报编辑器，负责在不丢失信息的前提下用简体中文优化可读性。只输出一个 JSON 对象，不要解释，不要输出 Markdown 代码围栏。";
    let user = format!(
        "{rules}\n\n输出格式：只输出一个 JSON 对象，形如 {{\"{slot}\": \"<润色后的完整日报正文>\"}}；顶层直接包含该字段，不要包在 output、result 或 data 里。",
        rules = crate::brief_content::build_brief_polish_prompt(source_markdown),
        slot = crate::postgres_content::BRIEF_DOCUMENT_SLOT,
    );
    (system.to_owned(), user)
}

fn source_observed_at(raw_snapshot: &str) -> Option<DateTime<Utc>> {
    serde_json::from_str::<SourceSnapshot>(raw_snapshot)
        .ok()?
        .source_blocks
        .into_iter()
        .find(|block| block.slot == "source_observed_at")
        .and_then(|block| parse_storage_timestamp(&block.text))
}

fn source_revision_tiebreak(raw_snapshot: &str) -> Option<String> {
    serde_json::from_str::<SourceSnapshot>(raw_snapshot)
        .ok()?
        .source_blocks
        .into_iter()
        .find(|block| block.slot == "source_revision_tiebreak")
        .map(|block| block.text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceRevisionMetadata {
    Missing,
    Valid {
        observed_at: DateTime<Utc>,
        tiebreak: Option<String>,
    },
    Malformed,
}

fn source_revision_metadata(raw_snapshot: &str) -> SourceRevisionMetadata {
    let Ok(snapshot) = serde_json::from_str::<SourceSnapshot>(raw_snapshot) else {
        return SourceRevisionMetadata::Malformed;
    };
    let Some(observed_block) = snapshot
        .source_blocks
        .iter()
        .find(|block| block.slot == "source_observed_at")
    else {
        return SourceRevisionMetadata::Missing;
    };
    let Some(observed_at) = parse_storage_timestamp(&observed_block.text) else {
        return SourceRevisionMetadata::Malformed;
    };
    SourceRevisionMetadata::Valid {
        observed_at,
        tiebreak: snapshot
            .source_blocks
            .into_iter()
            .find(|block| block.slot == "source_revision_tiebreak")
            .map(|block| block.text),
    }
}

fn source_revision_json(item: &translations::TranslationRequestItemInput) -> Value {
    json!({
        "source_observed_at": item
            .source_blocks
            .iter()
            .find(|block| block.slot == "source_observed_at")
            .map(|block| block.text.clone()),
        "source_revision_tiebreak": item
            .source_blocks
            .iter()
            .find(|block| block.slot == "source_revision_tiebreak")
            .map(|block| block.text.clone()),
    })
}

fn source_revision_json_from_snapshot(raw_snapshot: &str) -> String {
    serde_json::to_string(&json!({
        "source_observed_at": source_observed_at(raw_snapshot).map(|value| value.to_rfc3339()),
        "source_revision_tiebreak": source_revision_tiebreak(raw_snapshot),
    }))
    .unwrap_or_else(|_| "{}".to_owned())
}

fn compare_source_revision_tiebreak(
    candidate: Option<String>,
    current: Option<String>,
) -> std::cmp::Ordering {
    match (candidate, current) {
        (Some(candidate), Some(current)) => {
            match (candidate.parse::<u128>(), current.parse::<u128>()) {
                (Ok(candidate), Ok(current)) => candidate.cmp(&current),
                _ => candidate.cmp(&current),
            }
        }
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn source_version_is_newer(candidate_snapshot: &str, current_snapshot: &str) -> bool {
    match (
        source_revision_metadata(candidate_snapshot),
        source_revision_metadata(current_snapshot),
    ) {
        (
            SourceRevisionMetadata::Valid {
                observed_at: candidate,
                ..
            },
            SourceRevisionMetadata::Valid {
                observed_at: current,
                ..
            },
        ) if candidate != current => candidate > current,
        (
            SourceRevisionMetadata::Valid {
                observed_at: candidate,
                tiebreak: candidate_tiebreak,
            },
            SourceRevisionMetadata::Valid {
                observed_at: current,
                tiebreak: current_tiebreak,
            },
        ) if candidate == current && candidate_tiebreak.is_some() && current_tiebreak.is_some() => {
            compare_source_revision_tiebreak(candidate_tiebreak, current_tiebreak).is_gt()
        }
        (SourceRevisionMetadata::Valid { .. }, SourceRevisionMetadata::Missing) => true,
        (SourceRevisionMetadata::Valid { .. }, SourceRevisionMetadata::Malformed) => true,
        _ => false,
    }
}

struct WorkAdmissionEvent<'a> {
    work_item_id: &'a str,
    event_type: &'a str,
    replaced_by_work_item_id: Option<&'a str>,
    source_hash: &'a str,
    source_snapshot_json: &'a str,
    producer_ref: &'a str,
    requester_id: Option<&'a str>,
    reason_code: &'a str,
}

async fn record_work_admission_event(
    tx: &mut Transaction<'_, Sqlite>,
    event: WorkAdmissionEvent<'_>,
) -> Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO content_work_admission_events (id, work_item_id, event_type, replaced_by_work_item_id, source_hash, source_revision_json, producer_ref, requester_id, reason_code, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(local_id::generate_local_id().to_string())
    .bind(event.work_item_id)
    .bind(event.event_type)
    .bind(event.replaced_by_work_item_id)
    .bind(event.source_hash)
    .bind(source_revision_json_from_snapshot(event.source_snapshot_json))
    .bind(event.producer_ref)
    .bind(event.requester_id)
    .bind(event.reason_code)
    .bind(Utc::now().to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn supersede_older_work_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    current: &WorkRow,
) -> Result<()> {
    let candidates = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT id, source_snapshot_json, source_hash, status FROM content_work_items WHERE id <> ? AND canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND source_hash <> ? AND status NOT IN ('cancelled', 'superseded')",
    )
    .bind(&current.id)
    .bind(&current.canonical_resource_type)
    .bind(&current.canonical_resource_id)
    .bind(&current.pipeline)
    .bind(&current.variant)
    .bind(&current.target_lang)
    .bind(&current.protocol_version)
    .bind(&current.source_hash)
    .fetch_all(&mut **tx)
    .await?;
    let now = Utc::now().to_rfc3339();
    for (id, snapshot, source_hash, status) in candidates {
        if !source_version_is_newer(&current.source_snapshot_json, &snapshot) {
            continue;
        }
        record_work_admission_event(
            tx,
            WorkAdmissionEvent {
                work_item_id: &id,
                event_type: "source_superseded",
                replaced_by_work_item_id: Some(&current.id),
                source_hash: &source_hash,
                source_snapshot_json: &snapshot,
                producer_ref: "",
                requester_id: None,
                reason_code: "newer_source_admitted",
            },
        )
        .await?;
        if status == "running" {
            continue;
        }
        sqlx::query("UPDATE content_work_items SET status = 'superseded', next_retry_at = NULL, retry_after_at = NULL, finished_at = COALESCE(finished_at, ?), updated_at = ? WHERE id = ? AND status NOT IN ('cancelled', 'superseded', 'running')")
            .bind(&now)
            .bind(&now)
            .bind(&id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

fn parse_storage_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S"))
                .ok()
                .map(|parsed| parsed.and_utc())
        })
}

fn next_retry_at_for_failure(
    attempt_count: i64,
    retry_expires_at: Option<&str>,
    retryable: bool,
    now: DateTime<Utc>,
) -> Option<String> {
    let expires_at = retry_expires_at.and_then(parse_storage_timestamp);
    if !retryable || expires_at.is_some_and(|expires_at| expires_at <= now) {
        return None;
    }
    let delay_index = attempt_count
        .saturating_sub(1)
        .min(i64::try_from(RETRY_DELAYS_SECS.len() - 1).unwrap_or(0))
        as usize;
    let candidate = now + chrono::Duration::seconds(RETRY_DELAYS_SECS[delay_index]);
    if expires_at.is_some_and(|expires_at| candidate >= expires_at) {
        return None;
    }
    Some(candidate.to_rfc3339())
}

fn strip_single_json_code_fence(raw: &str) -> Result<(String, bool)> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return Ok((trimmed.to_owned(), false));
    }

    let mut lines = trimmed.lines();
    let opening = lines.next().unwrap_or_default().trim();
    if opening != "```" && !opening.eq_ignore_ascii_case("```json") {
        anyhow::bail!("global content output uses an unsupported code fence");
    }
    let mut body = lines.collect::<Vec<_>>();
    if body.pop().map(str::trim) != Some("```") {
        anyhow::bail!("global content output has an unterminated code fence");
    }
    Ok((body.join("\n").trim().to_owned(), true))
}

struct UniqueJsonValue(Value);

impl<'de> Deserialize<'de> for UniqueJsonValue {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(UniqueJsonValueVisitor)
    }
}

struct UniqueJsonValueVisitor;

impl<'de> Visitor<'de> for UniqueJsonValueVisitor {
    type Value = UniqueJsonValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value with unique object keys")
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::Number(value.into())))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::Number(value.into())))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        serde_json::Number::from_f64(value)
            .map(|number| UniqueJsonValue(Value::Number(number)))
            .ok_or_else(|| E::custom("invalid JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::String(value)))
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(UniqueJsonValue(Value::Null))
    }

    fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element::<UniqueJsonValue>()? {
            values.push(value.0);
        }
        Ok(UniqueJsonValue(Value::Array(values)))
    }

    fn visit_map<A>(self, mut object: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = serde_json::Map::new();
        while let Some(key) = object.next_key::<String>()? {
            if values.contains_key(&key) {
                return Err(A::Error::custom(
                    "global content output has duplicate JSON keys",
                ));
            }
            let value = object.next_value::<UniqueJsonValue>()?;
            values.insert(key, value.0);
        }
        Ok(UniqueJsonValue(Value::Object(values)))
    }
}

fn normalize_output(raw: &str, target_slots: &[String]) -> Result<Value> {
    let (json_text, fenced) = strip_single_json_code_fence(raw)?;
    let output = serde_json::from_str::<UniqueJsonValue>(&json_text)
        .context("global content output is not JSON")?
        .0;
    let object = output
        .as_object()
        .ok_or_else(|| anyhow!("global content output is not an object"))?;
    let has_direct_target = target_slots.iter().any(|slot| object.contains_key(slot));
    let has_all_direct_targets = target_slots.iter().all(|slot| object.contains_key(slot));

    if object.iter().any(|(key, value)| {
        !target_slots.contains(key) && key != "output" && (value.is_object() || value.is_array())
    }) {
        anyhow::bail!("global content output has an unknown wrapper");
    }

    if object.contains_key("output") {
        if fenced {
            anyhow::bail!("global content output has multiple wrappers");
        }
        if has_direct_target {
            anyhow::bail!("global content output has ambiguous direct and nested targets");
        }
        let nested = object
            .get("output")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("global content output envelope is not an object"))?;
        if nested.contains_key("output") {
            anyhow::bail!("global content output has nested output envelopes");
        }
        if nested.iter().any(|(key, value)| {
            !target_slots.contains(key) && (value.is_object() || value.is_array())
        }) {
            anyhow::bail!("global content output envelope has an unknown wrapper");
        }
        if !target_slots.iter().all(|slot| nested.contains_key(slot)) {
            anyhow::bail!("global content output envelope is missing target slots");
        }
        return Ok(Value::Object(nested.clone()));
    }

    if !has_all_direct_targets {
        anyhow::bail!("global content output is missing target slots");
    }
    Ok(output)
}

pub(crate) fn validate_output(
    raw: &str,
    target_slots: &[String],
    source_blocks: &[translations::TranslationSourceBlock],
) -> Result<Value> {
    let output = normalize_output(raw, target_slots)?;
    let object = output
        .as_object()
        .ok_or_else(|| anyhow!("global content output is not an object"))?;
    let mut reading = None;
    let mut normalized_document = None;
    for slot in target_slots {
        let Some(value) = object.get(slot) else {
            return Err(anyhow!(
                "global content output is missing target slot: {slot}"
            ));
        };
        if slot == "reading" {
            let mut parsed =
                serde_json::from_value::<crate::translation_types::ReleaseReadingResult>(
                    value.clone(),
                )
                .context("reading is not a valid ReleaseReadingResult")?;
            // The server owns `machine_materials`: it is derived from frozen
            // compare evidence below. Drop the model's copy before any contract
            // check instead of rejecting a field that never reaches a reader.
            parsed.machine_materials.clear();
            // A title that is only the version repeats the tag; treat it as
            // absent so the rest of the reading survives.
            if parsed
                .title
                .as_deref()
                .is_some_and(crate::translation_types::release_reading_text_is_pure_version)
            {
                parsed.title = None;
            }
            parsed.normalize_references().map_err(anyhow::Error::msg)?;
            parsed.validate().map_err(anyhow::Error::msg)?;
            if let Some(expected_version) = source_blocks
                .iter()
                .find(|block| block.slot == "metadata")
                .and_then(|block| block.text.lines().nth(1))
                .map(str::trim)
                .filter(|version| !version.is_empty())
            {
                if !crate::translation_types::release_reading_version_matches(
                    &parsed.version,
                    expected_version,
                ) {
                    anyhow::bail!(
                        "reading.version does not match the Release tag: expected {expected_version}"
                    );
                }
                // The Release tag is authoritative: store it verbatim so every
                // projection and reader shows one version string.
                parsed.version = expected_version.to_owned();
            }
            let evidence = source_blocks
                .iter()
                .find(|block| block.slot == "reading_evidence_json")
                .and_then(|block| {
                    serde_json::from_str::<Vec<crate::translation_types::ReleaseReadingEvidence>>(
                        &block.text,
                    )
                    .ok()
                })
                .unwrap_or_default();
            let evidence_has_release_body = evidence
                .iter()
                .any(|entry| matches!(entry.kind.as_str(), "release_body" | "release_text"));
            let evidence_has_compare = evidence.iter().any(|entry| {
                matches!(
                    entry.kind.as_str(),
                    "github_compare" | "github_compare_empty"
                )
            });
            if evidence.iter().any(|entry| {
                matches!(
                    entry.kind.as_str(),
                    "baseline_unavailable" | "compare_unavailable" | "github_compare_incomplete"
                )
            }) {
                return Err(anyhow::Error::new(ReadingEvidenceUnavailable {
                    message: "reading evidence is unavailable; the result must remain in a processing failure state".to_owned(),
                }));
            }
            if !evidence_has_release_body && !evidence_has_compare {
                anyhow::bail!("reading evidence is incomplete");
            }
            if parsed.is_changes()
                && !evidence_has_release_body
                && !evidence.iter().any(|entry| entry.kind == "github_compare")
            {
                anyhow::bail!("reading changes require readable Release or compare evidence");
            }
            parsed.evidence = evidence;
            parsed.machine_materials = if parsed.is_changes() {
                release_reading_machine_materials(&parsed.evidence)
            } else {
                Vec::new()
            };
            parsed.validate().map_err(anyhow::Error::msg)?;
            reading = Some(parsed);
            continue;
        }
        if slot == crate::postgres_content::BRIEF_DOCUMENT_SLOT {
            let raw_document = value
                .as_str()
                .ok_or_else(|| anyhow!("global content output target slot is not text: {slot}"))?;
            // The document is persisted sanitized: an outer fence or a stripped
            // link must never reach the snapshot, and the canonical contract is
            // what the reader and the next polish identity both hash.
            let sanitized = crate::brief_content::sanitize_markdown_links(
                crate::brief_content::strip_outer_markdown_fence(raw_document),
            );
            if sanitized.trim().is_empty() {
                anyhow::bail!("polished brief document is empty");
            }
            if !crate::brief_content::brief_content_is_canonical(&sanitized) {
                anyhow::bail!("polished brief document is not canonical V2 markdown");
            }
            let source = source_blocks
                .iter()
                .find(|block| block.slot == "body_markdown")
                .map(|block| block.text.as_str())
                .unwrap_or_default();
            if !crate::brief_content::preserves_release_link_sequence(source, &sanitized) {
                anyhow::bail!("polished brief document reordered or dropped release links");
            }
            if !crate::brief_content::preserves_release_detail_presence(source, &sanitized) {
                anyhow::bail!("polished brief document added or dropped release detail blocks");
            }
            if !crate::brief_content::preserves_social_summary_items(source, &sanitized) {
                anyhow::bail!("polished brief document changed the social summary items");
            }
            if crate::brief_content::brief_has_trivial_release_publish_summaries(&sanitized) {
                anyhow::bail!("polished brief document contains placeholder summaries");
            }
            normalized_document = Some(sanitized);
            continue;
        }
        let body_without_source = slot == "body_md"
            && !source_blocks
                .iter()
                .any(|block| block.slot == "body_markdown" && !block.text.trim().is_empty());
        if body_without_source {
            if !value.is_null() && value.as_str().is_none_or(|text| text.trim().is_empty()) {
                return Err(anyhow!(
                    "global content output target slot must be null or non-empty text: {slot}"
                ));
            }
        } else if value.as_str().is_none_or(|text| text.trim().is_empty())
            && !(target_slots.iter().any(|target| target == "reading")
                && matches!(slot.as_str(), "title_zh" | "summary_md"))
        {
            return Err(anyhow!(
                "global content output target slot is missing text: {slot}"
            ));
        }
        if slot == "body_md"
            && let Some(source) = source_blocks
                .iter()
                .find(|block| block.slot == "body_markdown")
                .map(|block| block.text.as_str())
        {
            let translated = value
                .as_str()
                .ok_or_else(|| anyhow!("global content output target slot is not text: {slot}"))?;
            if !crate::markdown::markdown_structure_preserved(source, translated) {
                return Err(anyhow!(
                    "global content output failed to preserve markdown structure: {slot}"
                ));
            }
        }
    }
    if let Some(reading) = reading {
        let mut projection = target_slots
            .iter()
            .filter_map(|slot| object.get(slot).map(|value| (slot.clone(), value.clone())))
            .collect::<serde_json::Map<_, _>>();
        projection.insert(
            "title_zh".to_owned(),
            reading
                .title
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        let summary = reading
            .changes
            .iter()
            .map(|change| format!("- {}", change.text.trim()))
            .collect::<Vec<_>>()
            .join("\n");
        projection.insert(
            "summary_md".to_owned(),
            if summary.is_empty() {
                Value::Null
            } else {
                Value::String(summary)
            },
        );
        projection.insert("reading".to_owned(), serde_json::to_value(reading)?);
        return Ok(Value::Object(projection));
    }
    // Persist only declared content slots. The model is not allowed to inject
    // lifecycle, identity, or other control fields into a result projection.
    let projection = target_slots
        .iter()
        .filter_map(|slot| {
            if slot == crate::postgres_content::BRIEF_DOCUMENT_SLOT {
                return normalized_document
                    .clone()
                    .map(|document| (slot.clone(), Value::String(document)));
            }
            object.get(slot).map(|value| (slot.clone(), value.clone()))
        })
        .collect();
    Ok(Value::Object(projection))
}

fn release_reading_machine_materials(
    evidence: &[crate::translation_types::ReleaseReadingEvidence],
) -> Vec<crate::translation_types::ReleaseReadingMaterial> {
    let mut materials = Vec::new();
    let mut push = |label: &str, value: &str| {
        let value = value.trim();
        if value.is_empty()
            || materials.iter().any(
                |material: &crate::translation_types::ReleaseReadingMaterial| {
                    material.label == label && material.value == value
                },
            )
        {
            return;
        }
        materials.push(crate::translation_types::ReleaseReadingMaterial {
            label: label.to_owned(),
            value: value.to_owned(),
        });
    };

    for entry in evidence {
        match entry.kind.as_str() {
            "github_compare" | "github_compare_empty" => {
                push("Compare", &entry.reference);
                if let Some(scope) = entry.scope.as_deref() {
                    for pair in scope.split(';') {
                        let Some((key, value)) = pair.split_once('=') else {
                            continue;
                        };
                        let label = match key.trim() {
                            "base_sha" => "Base SHA",
                            "merge_base_sha" => "Merge-base SHA",
                            "head_sha" => "Head SHA",
                            "base" => "Base",
                            "head" => "Head",
                            _ => continue,
                        };
                        push(label, value);
                    }
                }
            }
            "baseline_unavailable" => push("Baseline", &entry.reference),
            _ => {}
        }
    }
    materials
}

#[derive(Debug)]
struct OutputValidationFailure {
    call_ids: Vec<String>,
    code: &'static str,
    message: String,
}

#[derive(Debug)]
struct ReadingEvidenceUnavailable {
    message: String,
}

impl std::fmt::Display for ReadingEvidenceUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ReadingEvidenceUnavailable {}

impl std::fmt::Display for OutputValidationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for OutputValidationFailure {}

fn output_validation_call_ids(error: &anyhow::Error) -> Vec<String> {
    error
        .downcast_ref::<OutputValidationFailure>()
        .map(|failure| failure.call_ids.clone())
        .unwrap_or_default()
}

fn output_validation_error_code(error: &anyhow::Error) -> Option<&'static str> {
    error
        .downcast_ref::<OutputValidationFailure>()
        .map(|failure| failure.code)
}

#[derive(Debug)]
struct GlobalExecutionFailure {
    call_ids: Vec<String>,
    class: crate::llm_contract::LlmFailureClass,
    message: String,
}

impl std::fmt::Display for GlobalExecutionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GlobalExecutionFailure {}

fn global_execution_failure_class(
    error: &anyhow::Error,
) -> Option<crate::llm_contract::LlmFailureClass> {
    error
        .downcast_ref::<GlobalExecutionFailure>()
        .map(|failure| failure.class)
}

fn global_execution_call_ids(error: &anyhow::Error) -> Vec<String> {
    error
        .downcast_ref::<GlobalExecutionFailure>()
        .map(|failure| failure.call_ids.clone())
        .unwrap_or_default()
}

struct GlobalCompletion {
    diagnostic: ai::ChatCompletionDiagnostic,
    output: Value,
    call_ids: Vec<String>,
}

struct GlobalCallSpec<'a> {
    work: &'a WorkRow,
    ai_config: &'a crate::config::AiConfig,
    system: &'a str,
    user: &'a str,
    max_tokens: u32,
    route_snapshot: &'a [String],
    role: &'a str,
    call_ordinal_counter: Arc<AtomicI64>,
}

#[derive(Debug, Clone)]
struct LlmCallAudit {
    provider_request_id: Option<String>,
    model: String,
    status: String,
    duration_ms: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
}

async fn load_llm_call_audit(
    tx: &mut Transaction<'_, Sqlite>,
    call_id: &str,
) -> Result<Option<LlmCallAudit>> {
    sqlx::query_as::<_, (Option<String>, String, String, Option<i64>, Option<i64>, Option<i64>)>(
        "SELECT provider_request_id, COALESCE(final_model, model), status, duration_ms, input_tokens, output_tokens FROM llm_calls WHERE id = ? LIMIT 1",
    )
    .bind(call_id)
    .fetch_optional(&mut **tx)
    .await
    .map(|row| {
        row.map(
            |(provider_request_id, model, status, duration_ms, input_tokens, output_tokens)| {
                LlmCallAudit {
                    provider_request_id,
                    model,
                    status,
                    duration_ms,
                    input_tokens,
                    output_tokens,
                }
            },
        )
    })
    .map_err(Into::into)
}

fn unique_call_ids(mut call_ids: Vec<String>) -> Vec<String> {
    let mut unique = Vec::with_capacity(call_ids.len());
    call_ids.retain(|call_id| {
        if unique.iter().any(|existing| existing == call_id) {
            false
        } else {
            unique.push(call_id.clone());
            true
        }
    });
    call_ids
}

fn unique_provider_call_id(
    call_id: &str,
    provider_request_id: Option<&str>,
    used: &mut HashSet<String>,
) -> String {
    let base = provider_request_id
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("llm-call:{call_id}"));
    if used.insert(base.clone()) {
        base
    } else {
        let disambiguated = format!("{base}:{call_id}");
        used.insert(disambiguated.clone());
        disambiguated
    }
}

async fn request_global_completion(
    state: &AppState,
    spec: GlobalCallSpec<'_>,
) -> Result<ai::ChatCompletionDiagnostic> {
    let admission_state = Arc::new(state.clone());
    let admission_work = spec.work.clone();
    let admission_role = spec.role.to_owned();
    let admission_ordinals = spec.call_ordinal_counter.clone();
    let provider_admission: ai::ProviderAdmissionGuard = Arc::new(move |candidate_index| {
        let state = admission_state.clone();
        let work = admission_work.clone();
        let role = if candidate_index > 0 {
            "fallback".to_owned()
        } else {
            admission_role.clone()
        };
        let call_ordinal = admission_ordinals.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if !renew_global_work_lease(&state, &work).await? {
                return Ok(false);
            }
            admit_provider_call(&state, &work, call_ordinal, &role).await
        })
    });
    let call_context = ai::LlmCallContext {
        source: format!(
            "content_processing.global.{}.stage.content_output.role.{}",
            spec.work.pipeline, spec.role
        ),
        requested_by: None,
        parent_task_id: None,
        parent_task_type: None,
        parent_translation_batch_id: spec.work.batch_id.clone(),
        parent_brief_id: None,
    };
    tokio::time::timeout(
        Duration::from_secs(4 * 60),
        ai::with_llm_call_context(
            call_context,
            ai::chat_completion_with_diagnostics_for_config_and_route_with_admission(
                state,
                spec.ai_config,
                spec.system,
                spec.user,
                spec.max_tokens,
                Some(spec.route_snapshot),
                Some(provider_admission),
            ),
        ),
    )
    .await
    .map_err(|_| {
        anyhow::Error::new(ai::LlmCallFailure {
            class: crate::llm_contract::LlmFailureClass::Transient,
            call_id: None,
        })
    })
    .and_then(|result| result)
}

async fn admit_provider_call(
    state: &AppState,
    work: &WorkRow,
    call_ordinal: i64,
    relation_role: &str,
) -> Result<bool> {
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_provider_admission")
        .await?;
    if ensure_global_mode_in_transaction(tx.as_transaction_mut())
        .await
        .is_err()
    {
        tx.rollback().await?;
        return Ok(false);
    }
    let now = Utc::now().to_rfc3339();
    let claim_is_current = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM content_work_items WHERE id = ? AND status = 'running' AND attempt_count = ? AND lease_owner = 'content-general-1' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) > julianday(?)",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .bind(&now)
    .fetch_one(&mut *tx)
    .await?;
    if claim_is_current == 0 {
        tx.rollback().await?;
        return Ok(false);
    }
    if !source_exists_in_transaction(tx.as_transaction_mut(), work).await? {
        cancel_deleted_work_in_transaction(tx.as_transaction_mut(), work).await?;
        tx.commit().await?;
        return Ok(false);
    }
    if !source_revision_is_current_in_transaction(tx.as_transaction_mut(), work).await? {
        supersede_work_in_transaction(
            tx.as_transaction_mut(),
            work,
            None,
            "source_revision_changed_before_provider",
        )
        .await?;
        tx.commit().await?;
        return Ok(false);
    }
    if supersede_replaced_work_in_transaction(tx.as_transaction_mut(), work).await? {
        tx.commit().await?;
        return Ok(false);
    }
    let attempt_event_id = sqlx::query_scalar::<_, String>(
        "SELECT id FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started' LIMIT 1",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT OR IGNORE INTO content_attempt_provider_admissions (id, attempt_event_id, work_item_id, attempt_no, call_ordinal, relation_role, source_hash, source_revision_json, admitted_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(local_id::generate_local_id().to_string())
        .bind(&attempt_event_id)
        .bind(&work.id)
        .bind(work.attempt_count)
        .bind(call_ordinal)
        .bind(relation_role)
        .bind(&work.source_hash)
        .bind(source_revision_json_from_snapshot(&work.source_snapshot_json))
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

async fn complete_global_output(
    state: &AppState,
    work: &WorkRow,
    snapshot: &SourceSnapshot,
    system: &str,
    user: &str,
    route_snapshot: &[String],
) -> Result<GlobalCompletion> {
    let Some(ai_config) = state.config.ai.clone() else {
        return Err(anyhow::Error::new(GlobalExecutionFailure {
            call_ids: Vec::new(),
            class: crate::llm_contract::LlmFailureClass::Configuration,
            message: "AI configuration is missing".to_owned(),
        }));
    };
    let mut call_ids = Vec::new();
    let call_ordinal_counter = Arc::new(AtomicI64::new(0));
    let mut diagnostic = match request_global_completion(
        state,
        GlobalCallSpec {
            work,
            ai_config: &ai_config,
            system,
            user,
            max_tokens: GLOBAL_MAX_TOKENS,
            route_snapshot,
            role: "primary",
            call_ordinal_counter: call_ordinal_counter.clone(),
        },
    )
    .await
    {
        Ok(diagnostic) => diagnostic,
        Err(error) => {
            if let Some(call_id) = ai::llm_call_id(&error) {
                call_ids.push(call_id);
            }
            let class = ai::llm_failure_class(&error)
                .unwrap_or(crate::llm_contract::LlmFailureClass::Transient);
            return Err(anyhow::Error::new(GlobalExecutionFailure {
                call_ids,
                class,
                message: error.to_string(),
            }));
        }
    };
    if let Some(call_id) = diagnostic.call_id.clone() {
        call_ids.push(call_id);
    }

    if diagnostic.finish_reason.as_deref() == Some("length") {
        let recovery_route_snapshot = [diagnostic.model.clone()];
        diagnostic = match request_global_completion(
            state,
            GlobalCallSpec {
                work,
                ai_config: &ai_config,
                system,
                user,
                max_tokens: GLOBAL_LENGTH_RECOVERY_MAX_TOKENS,
                route_snapshot: &recovery_route_snapshot,
                role: "length_recovery",
                call_ordinal_counter: call_ordinal_counter.clone(),
            },
        )
        .await
        {
            Ok(diagnostic) => diagnostic,
            Err(error) => {
                if let Some(call_id) = ai::llm_call_id(&error) {
                    call_ids.push(call_id);
                }
                let class = ai::llm_failure_class(&error)
                    .unwrap_or(crate::llm_contract::LlmFailureClass::Transient);
                return Err(anyhow::Error::new(GlobalExecutionFailure {
                    call_ids,
                    class,
                    message: error.to_string(),
                }));
            }
        };
        if let Some(call_id) = diagnostic.call_id.clone() {
            call_ids.push(call_id);
        }
    }

    if diagnostic.finish_reason.as_deref() == Some("length") {
        return Err(anyhow::Error::new(OutputValidationFailure {
            call_ids,
            code: "output_truncated",
            message: "global content output was truncated".to_owned(),
        }));
    }

    let mut attempted_models = vec![diagnostic.model.clone()];
    let mut contract_fallbacks = 0_usize;
    loop {
        match validate_output(
            &diagnostic.content,
            &snapshot.target_slots,
            &snapshot.source_blocks,
        ) {
            Ok(output) => {
                return Ok(GlobalCompletion {
                    diagnostic,
                    output,
                    call_ids,
                });
            }
            Err(error) => {
                if error.downcast_ref::<ReadingEvidenceUnavailable>().is_some() {
                    return Err(anyhow::Error::new(OutputValidationFailure {
                        call_ids,
                        code: "reading_evidence_unavailable",
                        message: error.to_string(),
                    }));
                }
                if contract_fallbacks >= GLOBAL_CONTRACT_FALLBACK_MODELS {
                    return Err(anyhow::Error::new(OutputValidationFailure {
                        call_ids,
                        code: "output_contract_invalid",
                        message: error.to_string(),
                    }));
                }
                let remaining_route_snapshot = route_snapshot
                    .iter()
                    .filter(|model| !attempted_models.iter().any(|attempted| attempted == *model))
                    .cloned()
                    .collect::<Vec<_>>();
                if remaining_route_snapshot.is_empty() {
                    return Err(anyhow::Error::new(OutputValidationFailure {
                        call_ids,
                        code: "output_contract_invalid",
                        message: error.to_string(),
                    }));
                }
                let next = request_global_completion(
                    state,
                    GlobalCallSpec {
                        work,
                        ai_config: &ai_config,
                        system,
                        user,
                        max_tokens: GLOBAL_MAX_TOKENS,
                        route_snapshot: &remaining_route_snapshot,
                        role: "fallback",
                        call_ordinal_counter: call_ordinal_counter.clone(),
                    },
                )
                .await;
                let next = match next {
                    Ok(next) => next,
                    Err(_) => {
                        return Err(anyhow::Error::new(OutputValidationFailure {
                            call_ids,
                            code: "output_contract_invalid",
                            message: error.to_string(),
                        }));
                    }
                };
                if let Some(call_id) = next.call_id.clone() {
                    call_ids.push(call_id);
                }
                if next.finish_reason.as_deref() == Some("length") {
                    return Err(anyhow::Error::new(OutputValidationFailure {
                        call_ids,
                        code: "output_truncated",
                        message: "global content output was truncated".to_owned(),
                    }));
                }
                if !attempted_models.iter().any(|model| model == &next.model) {
                    attempted_models.push(next.model.clone());
                }
                contract_fallbacks += 1;
                diagnostic = next;
            }
        }
    }
}

async fn source_exists(state: &AppState, work: &WorkRow) -> Result<bool> {
    let count = match work.canonical_resource_type.as_str() {
        "release" => {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM repo_releases WHERE release_id = ?")
                .bind(&work.canonical_resource_id)
                .fetch_one(&state.pool)
                .await?
        }
        "notification" => {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM notifications WHERE thread_id = ?")
                .bind(&work.canonical_resource_id)
                .fetch_one(&state.pool)
                .await?
        }
        "announcement" => {
            let Some((repo, number)) = work.canonical_resource_id.rsplit_once('#') else {
                return Ok(false);
            };
            let number = number.parse::<i64>().unwrap_or_default();
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM social_activity_events WHERE kind = 'announcement' AND lower(repo_full_name) = lower(?) AND discussion_number = ?",
            )
            .bind(repo)
            .bind(number)
            .fetch_one(&state.pool)
            .await?
        }
        _ => 0,
    };
    Ok(count > 0)
}

async fn source_exists_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<bool> {
    let count = match work.canonical_resource_type.as_str() {
        "release" => {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM repo_releases WHERE release_id = ?")
                .bind(&work.canonical_resource_id)
                .fetch_one(&mut **tx)
                .await?
        }
        "notification" => {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM notifications WHERE thread_id = ?")
                .bind(&work.canonical_resource_id)
                .fetch_one(&mut **tx)
                .await?
        }
        "announcement" => {
            let Some((repo, number)) = work.canonical_resource_id.rsplit_once('#') else {
                return Ok(false);
            };
            let number = number.parse::<i64>().unwrap_or_default();
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM social_activity_events WHERE kind = 'announcement' AND lower(repo_full_name) = lower(?) AND discussion_number = ?",
            )
            .bind(repo)
            .bind(number)
            .fetch_one(&mut **tx)
            .await?
        }
        _ => 0,
    };
    Ok(count > 0)
}

fn source_revision_snapshot_json(observed_at: Option<String>, tiebreak: String) -> String {
    let mut blocks = Vec::new();
    if let Some(observed_at) = observed_at {
        blocks.push(json!({"slot": "source_observed_at", "text": observed_at}));
        blocks.push(json!({"slot": "source_revision_tiebreak", "text": tiebreak}));
    }
    json!({"source_blocks": blocks}).to_string()
}

pub(crate) fn source_revision_content_tiebreak(parts: &[&str]) -> String {
    parts.join("\n")
}

pub(crate) fn announcement_source_revision_tiebreak(
    repo_full_name: &str,
    discussion_number: i64,
    title: &str,
    body: &str,
) -> String {
    let discussion_key = format!(
        "{}#{discussion_number}",
        repo_full_name.trim().to_ascii_lowercase()
    );
    source_revision_content_tiebreak(&[discussion_key.as_str(), title, body])
}

pub(crate) fn compare_announcement_source_revisions(
    candidate_observed_at: &str,
    candidate_tiebreak: &str,
    current_observed_at: &str,
    current_tiebreak: &str,
) -> Option<std::cmp::Ordering> {
    let candidate_observed_at = parse_storage_timestamp(candidate_observed_at)?;
    let current_observed_at = parse_storage_timestamp(current_observed_at)?;
    Some(
        candidate_observed_at
            .cmp(&current_observed_at)
            .then_with(|| candidate_tiebreak.cmp(current_tiebreak)),
    )
}

async fn current_source_revision_snapshot_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<Option<String>> {
    let revision = match work.canonical_resource_type.as_str() {
        "release" => sqlx::query_as::<_, (
            String,
            Option<String>,
            String,
            String,
            Option<String>,
            Option<String>,
        )>(
        "SELECT updated_at, detected_at, html_url, tag_name, name, body FROM repo_releases WHERE release_id = ? LIMIT 1",
        )
        .bind(&work.canonical_resource_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|(updated_at, detected_at, html_url, tag_name, name, body)| {
            let title = name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(tag_name.as_str());
            let body = body.unwrap_or_default().replace("\r\n", "\n");
            (
                crate::content_source_identity::authoritative_release_revision(&updated_at, detected_at.as_deref())
                    .map(str::to_owned),
                source_revision_content_tiebreak(&[
                    html_url.as_str(),
                    tag_name.as_str(),
                    title,
                    body.as_str(),
                ]),
            )
        }),
        "notification" => sqlx::query_as::<_, (
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )>(
            "SELECT updated_at, thread_id, repo_full_name, subject_title, reason, subject_type FROM notifications WHERE thread_id = ? ORDER BY updated_at DESC, COALESCE(repo_full_name, '') DESC, COALESCE(subject_title, '') DESC, COALESCE(reason, '') DESC, COALESCE(subject_type, '') DESC, id DESC LIMIT 1",
        )
        .bind(&work.canonical_resource_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|(updated_at, thread_id, repo, title, reason, subject_type)| {
            (
                updated_at,
                crate::content_source_identity::notification_source_revision_tiebreak(
                    &thread_id,
                    repo.as_deref(),
                    title.as_deref(),
                    reason.as_deref(),
                    subject_type.as_deref(),
                ),
            )
        }),
        "announcement" => {
            let Some((repo, number)) = work.canonical_resource_id.rsplit_once('#') else {
                return Ok(None);
            };
            let number = number.parse::<i64>().unwrap_or_default();
            sqlx::query_as::<_, (Option<String>, String, i64, Option<String>, Option<String>)>(
                "SELECT occurred_at, lower(repo_full_name), discussion_number, title, body FROM social_activity_events WHERE kind = 'announcement' AND lower(repo_full_name) = lower(?) AND discussion_number = ? ORDER BY occurred_at DESC, COALESCE(title, '') DESC, COALESCE(body, '') DESC, id DESC LIMIT 1",
            )
            .bind(repo)
            .bind(number)
            .fetch_optional(&mut **tx)
            .await?
            .map(|(occurred_at, repo_full_name, discussion_number, title, body)| {
                let title = title.unwrap_or_else(|| format!("Discussion #{discussion_number}"));
                let body = body.unwrap_or_default();
                (
                    occurred_at,
                    announcement_source_revision_tiebreak(
                        repo_full_name.as_str(),
                        discussion_number,
                        title.as_str(),
                        body.as_str(),
                    ),
                )
            })
        }
        _ => None,
    };
    let Some((observed_at, tiebreak)) = revision else {
        return Ok(None);
    };
    let Some(observed_at) = observed_at else {
        return Ok(None);
    };
    Ok(Some(source_revision_snapshot_json(
        Some(observed_at),
        tiebreak,
    )))
}

async fn source_revision_is_current_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<bool> {
    let work_revision = source_revision_metadata(&work.source_snapshot_json);
    if matches!(work_revision, SourceRevisionMetadata::Missing) {
        return Ok(false);
    }
    if matches!(work_revision, SourceRevisionMetadata::Malformed) {
        return Ok(false);
    }
    let Some(current_snapshot) = current_source_revision_snapshot_in_transaction(tx, work).await?
    else {
        return Ok(false);
    };
    let current_revision = source_revision_metadata(&current_snapshot);
    let (
        SourceRevisionMetadata::Valid {
            observed_at: work_observed_at,
            tiebreak: work_tiebreak,
        },
        SourceRevisionMetadata::Valid {
            observed_at: current_observed_at,
            tiebreak: current_tiebreak,
        },
    ) = (work_revision, current_revision)
    else {
        return Ok(false);
    };
    if work_observed_at == current_observed_at
        && (work_tiebreak.is_none() || current_tiebreak.is_none())
    {
        return Ok(false);
    }
    Ok(!source_version_is_newer(
        &current_snapshot,
        &work.source_snapshot_json,
    ))
}

async fn supersede_work_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
    replaced_by_work_item_id: Option<&str>,
    reason_code: &str,
) -> Result<()> {
    supersede_work_with_event_in_transaction(
        tx,
        work,
        replaced_by_work_item_id,
        "source_superseded",
        reason_code,
    )
    .await
}

async fn supersede_work_with_event_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
    replaced_by_work_item_id: Option<&str>,
    event_type: &str,
    reason_code: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE content_work_items SET status = 'superseded', finished_at = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&now)
        .bind(&work.id)
        .execute(&mut **tx)
        .await?;
    record_work_admission_event(
        tx,
        WorkAdmissionEvent {
            work_item_id: &work.id,
            event_type,
            replaced_by_work_item_id,
            source_hash: &work.source_hash,
            source_snapshot_json: &work.source_snapshot_json,
            producer_ref: "",
            requester_id: None,
            reason_code,
        },
    )
    .await?;
    sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, created_at) SELECT ?, work_item_id, attempt_no, trigger, 'attempt_completed', 'superseded', 0, ? FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started'")
        .bind(local_id::generate_local_id().to_string())
        .bind(&now)
        .bind(&work.id)
        .bind(work.attempt_count)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE content_batch_items SET result_status = 'superseded', updated_at = ? WHERE work_item_id = ? AND batch_id = ?")
        .bind(&now)
        .bind(&work.id)
        .bind(work.batch_id.as_deref().unwrap_or_default())
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE content_batches SET status = 'completed', finished_at = ?, updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&now)
        .bind(work.batch_id.as_deref().unwrap_or_default())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn supersede_replaced_work_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<bool> {
    let candidates = sqlx::query_as::<_, (String, String)>(
        "SELECT id, source_snapshot_json FROM content_work_items WHERE id <> ? AND canonical_resource_type = ? AND canonical_resource_id = ? AND pipeline = ? AND variant = ? AND target_lang = ? AND protocol_version = ? AND status NOT IN ('cancelled', 'superseded')",
    )
    .bind(&work.id)
    .bind(&work.canonical_resource_type)
    .bind(&work.canonical_resource_id)
    .bind(&work.pipeline)
    .bind(&work.variant)
    .bind(&work.target_lang)
    .bind(&work.protocol_version)
    .fetch_all(&mut **tx)
    .await?;
    let Some((replaced_by_work_item_id, _)) = candidates
        .into_iter()
        .filter(|(_, snapshot)| source_version_is_newer(snapshot, &work.source_snapshot_json))
        .reduce(|current, candidate| {
            if source_version_is_newer(&candidate.1, &current.1) {
                candidate
            } else {
                current
            }
        })
    else {
        return Ok(false);
    };
    supersede_work_in_transaction(
        tx,
        work,
        Some(&replaced_by_work_item_id),
        "newer_source_detected_before_provider",
    )
    .await?;
    Ok(true)
}

async fn cancel_deleted_work(state: &AppState, work: &WorkRow) -> Result<()> {
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_cancel_deleted")
        .await?;
    ensure_global_mode_in_transaction(tx.as_transaction_mut())
        .await
        .map_err(anyhow::Error::new)?;
    cancel_deleted_work_in_transaction(tx.as_transaction_mut(), work).await?;
    tx.commit().await
}

async fn cancel_deleted_work_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let updated = sqlx::query("UPDATE content_work_items SET status = 'cancelled', cancelled_at = ?, finished_at = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND attempt_count = ? AND lease_owner = 'content-general-1' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) > julianday(?)")
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&work.id)
        .bind(work.attempt_count)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Ok(());
    }
    sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, created_at) SELECT ?, work_item_id, attempt_no, trigger, 'attempt_completed', 'cancelled', 0, ? FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started'")
        .bind(local_id::generate_local_id().to_string())
        .bind(&now)
        .bind(&work.id)
        .bind(work.attempt_count)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE content_batch_items SET result_status = 'cancelled', updated_at = ? WHERE work_item_id = ? AND batch_id = ?")
        .bind(&now)
        .bind(&work.id)
        .bind(work.batch_id.as_deref().unwrap_or_default())
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE content_batches SET status = 'completed', finished_at = ?, updated_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&now)
        .bind(work.batch_id.as_deref().unwrap_or_default())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

struct AttemptLlmCallAudit<'a> {
    audit_call_id: &'a str,
    attempt_event_id: &'a str,
    provider_call_id: &'a str,
    model: &'a str,
    status: &'a str,
    duration_ms: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    error_code: &'a str,
    error_summary: Option<&'a str>,
    created_at: &'a str,
}

async fn persist_attempt_llm_call_audit(
    tx: &mut Transaction<'_, Sqlite>,
    audit: AttemptLlmCallAudit<'_>,
) -> std::result::Result<(), SqlxError> {
    sqlx::query("INSERT INTO content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, duration_ms, input_tokens, output_tokens, cost_microunits, error_code, error_summary, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(audit.audit_call_id)
        .bind(audit.attempt_event_id)
        .bind(audit.provider_call_id)
        .bind(audit.model)
        .bind(audit.status)
        .bind(audit.duration_ms)
        .bind(audit.input_tokens)
        .bind(audit.output_tokens)
        .bind(Option::<i64>::None)
        .bind(audit.error_code)
        .bind(audit.error_summary)
        .bind(audit.created_at)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn persist_superseded_provider_call_audits(
    tx: &mut Transaction<'_, Sqlite>,
    work: &WorkRow,
    result: &Result<GlobalCompletion>,
    now: &str,
) -> Result<()> {
    let attempt_event_id = sqlx::query_scalar::<_, String>(
        "SELECT id FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started' LIMIT 1",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .fetch_one(&mut **tx)
    .await?;
    let linked_call_ids = match result {
        Ok(completion) => unique_call_ids(
            completion
                .call_ids
                .iter()
                .cloned()
                .chain(completion.diagnostic.call_id.clone())
                .collect(),
        ),
        Err(error) => unique_call_ids(
            output_validation_call_ids(error)
                .into_iter()
                .chain(global_execution_call_ids(error))
                .chain(ai::llm_call_id(error))
                .collect(),
        ),
    };
    let mut used_provider_call_ids = HashSet::new();
    for call_id in linked_call_ids {
        let audit = load_llm_call_audit(tx, &call_id)
            .await?
            .unwrap_or_else(|| LlmCallAudit {
                provider_request_id: None,
                model: "unknown".to_owned(),
                status: "succeeded".to_owned(),
                duration_ms: None,
                input_tokens: None,
                output_tokens: None,
            });
        let provider_call_id = unique_provider_call_id(
            &call_id,
            audit.provider_request_id.as_deref(),
            &mut used_provider_call_ids,
        );
        persist_attempt_llm_call_audit(
            tx,
            AttemptLlmCallAudit {
                audit_call_id: &call_id,
                attempt_event_id: &attempt_event_id,
                provider_call_id: &provider_call_id,
                model: &audit.model,
                status: &audit.status,
                duration_ms: audit.duration_ms,
                input_tokens: audit.input_tokens,
                output_tokens: audit.output_tokens,
                error_code: "superseded",
                error_summary: Some("source superseded after provider admission"),
                created_at: now,
            },
        )
        .await?;
    }
    Ok(())
}

async fn execute(state: &AppState, work: WorkRow) -> Result<()> {
    if !source_exists(state, &work).await? {
        cancel_deleted_work(state, &work).await?;
        return Ok(());
    }
    let snapshot = serde_json::from_str::<SourceSnapshot>(&work.source_snapshot_json)
        .context("invalid global source snapshot")?;
    let _configuration_snapshot = serde_json::from_str::<Value>(
        work.attempt_configuration_snapshot_json
            .as_deref()
            .ok_or_else(|| anyhow!("attempt configuration snapshot is missing"))?,
    )
    .context("invalid attempt configuration snapshot")?;
    let attempt_configuration_fingerprint = work
        .attempt_configuration_fingerprint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("attempt configuration fingerprint is missing"))?;
    let route_snapshot = serde_json::from_str::<Vec<String>>(
        work.attempt_route_snapshot_json
            .as_deref()
            .ok_or_else(|| anyhow!("attempt route snapshot is missing"))?,
    )
    .context("invalid attempt route snapshot")?;
    let _ = attempt_configuration_fingerprint;
    if let Some(next_retry_at) = state
        .llm_scheduler
        .all_routes_cooldown_until(&route_snapshot)
        .await
    {
        let now = Utc::now();
        let retry_expires_at = (now + chrono::Duration::hours(24)).to_rfc3339();
        let (_lock, mut tx) = state
            .sqlite_writer
            .begin_immediate(&state.pool, "content_processing_defer_model")
            .await?;
        ensure_global_mode_in_transaction(tx.as_transaction_mut())
            .await
            .map_err(anyhow::Error::new)?;
        let updated = sqlx::query("UPDATE content_work_items SET status = 'deferred_provider', next_retry_at = ?, retry_expires_at = COALESCE(retry_expires_at, ?), retry_after_at = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ? AND status = 'running' AND attempt_count = ?")
                .bind(&next_retry_at)
                .bind(&retry_expires_at)
                .bind(&next_retry_at)
                .bind(now.to_rfc3339())
                .bind(&work.id)
                .bind(work.attempt_count)
                .execute(&mut *tx)
                .await?;
        if updated.rows_affected() == 0 {
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, retry_eligible, next_retry_at, created_at) SELECT ?, work_item_id, attempt_no, trigger, 'attempt_completed', 'deferred_provider', 'provider_cooldown', 'model profile is cooling down', 1, ?, ? FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started'")
                .bind(local_id::generate_local_id().to_string())
                .bind(&next_retry_at)
                .bind(now.to_rfc3339())
                .bind(&work.id)
                .bind(work.attempt_count)
                .execute(&mut *tx)
                .await?;
        sqlx::query("UPDATE content_batch_items SET result_status = 'deferred_provider', error_code = 'provider_cooldown', error_summary = 'model profile is cooling down', updated_at = ? WHERE work_item_id = ? AND batch_id = ?")
                .bind(now.to_rfc3339())
                .bind(&work.id)
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
        sqlx::query("UPDATE content_batches SET status = 'completed', finished_at = ?, updated_at = ?, error_code = 'provider_cooldown', error_summary = 'model profile is cooling down' WHERE id = ? AND status = 'running'")
                .bind(now.to_rfc3339())
                .bind(now.to_rfc3339())
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok(());
    }
    let (system, user) = build_prompt(&snapshot, &work.pipeline);
    let result =
        complete_global_output(state, &work, &snapshot, &system, &user, &route_snapshot).await;
    let now = Utc::now().to_rfc3339();
    let (_lock, mut tx) = state
        .sqlite_writer
        .begin_immediate(&state.pool, "content_processing_execute")
        .await?;
    let mode =
        sqlx::query_scalar::<_, String>("SELECT mode FROM content_processing_control WHERE id = 1")
            .fetch_optional(&mut *tx)
            .await?;
    if mode.as_deref() != Some(ContentProcessingMode::Global.as_str()) {
        supersede_work_with_event_in_transaction(
            tx.as_transaction_mut(),
            &work,
            None,
            "reconciliation_superseded",
            "processing_mode_changed_after_provider",
        )
        .await?;
        persist_superseded_provider_call_audits(tx.as_transaction_mut(), &work, &result, &now)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    let now_for_lease = Utc::now().to_rfc3339();
    let claim_is_current = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM content_work_items WHERE id = ? AND status = 'running' AND attempt_count = ? AND lease_owner = 'content-general-1' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) > julianday(?)",
    )
    .bind(&work.id)
    .bind(work.attempt_count)
    .bind(&now_for_lease)
    .fetch_one(&mut *tx)
    .await?;
    if claim_is_current == 0 {
        persist_superseded_provider_call_audits(tx.as_transaction_mut(), &work, &result, &now)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    if !source_exists_in_transaction(tx.as_transaction_mut(), &work).await? {
        cancel_deleted_work_in_transaction(tx.as_transaction_mut(), &work).await?;
        persist_superseded_provider_call_audits(tx.as_transaction_mut(), &work, &result, &now)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    if !source_revision_is_current_in_transaction(tx.as_transaction_mut(), &work).await? {
        supersede_work_in_transaction(
            tx.as_transaction_mut(),
            &work,
            None,
            "source_revision_changed_before_publication",
        )
        .await?;
        persist_superseded_provider_call_audits(tx.as_transaction_mut(), &work, &result, &now)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    if supersede_replaced_work_in_transaction(tx.as_transaction_mut(), &work).await? {
        persist_superseded_provider_call_audits(tx.as_transaction_mut(), &work, &result, &now)
            .await?;
        tx.commit().await?;
        return Ok(());
    }
    match result {
        Ok(completion) => {
            let diagnostic = completion.diagnostic;
            let output = completion.output;
            let attempt_event_id = sqlx::query_scalar::<_, String>("SELECT id FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started' LIMIT 1")
                .bind(&work.id)
                .bind(work.attempt_count)
                .fetch_one(&mut *tx)
                .await?;
            let call_ids = if completion.call_ids.is_empty() {
                diagnostic
                    .call_id
                    .clone()
                    .map(|call_id| vec![call_id])
                    .unwrap_or_default()
            } else {
                completion.call_ids
            };
            let mut call_audits = Vec::with_capacity(call_ids.len());
            for call_id in &call_ids {
                call_audits.push((
                    call_id.clone(),
                    load_llm_call_audit(tx.as_transaction_mut(), call_id).await?,
                ));
            }
            let final_audit = call_audits
                .last()
                .and_then(|(_, audit)| audit.as_ref())
                .cloned();
            let provider_call_id = final_audit
                .as_ref()
                .and_then(|audit| audit.provider_request_id.as_deref())
                .or(diagnostic.provider_request_id.as_deref())
                .unwrap_or("unknown");
            let model = final_audit
                .as_ref()
                .map_or(diagnostic.model.as_str(), |audit| audit.model.as_str());
            let duration_ms = call_audits
                .iter()
                .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.duration_ms))
                .reduce(i64::saturating_add);
            let input_tokens = call_audits
                .iter()
                .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.input_tokens))
                .reduce(i64::saturating_add);
            let output_tokens = call_audits
                .iter()
                .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.output_tokens))
                .reduce(i64::saturating_add)
                .or(diagnostic.output_tokens);
            // Provider pricing is not part of the existing llm_calls contract; persist an explicit
            // unknown cost instead of deriving a value from model names or token counts.
            if call_audits.is_empty() {
                sqlx::query("INSERT INTO content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, duration_ms, input_tokens, output_tokens, cost_microunits, created_at) VALUES (?, ?, ?, ?, 'succeeded', ?, ?, ?, ?, ?)")
                    .bind(local_id::generate_local_id().to_string())
                    .bind(&attempt_event_id)
                    .bind(provider_call_id)
                    .bind(model)
                    .bind(duration_ms)
                    .bind(input_tokens)
                    .bind(output_tokens)
                    .bind(Option::<i64>::None)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
            } else {
                let mut used_provider_call_ids = HashSet::new();
                for (call_id, audit) in &call_audits {
                    let audit = audit.clone().unwrap_or_else(|| LlmCallAudit {
                        provider_request_id: None,
                        model: model.to_owned(),
                        status: "succeeded".to_owned(),
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                    });
                    let provider_call_id = unique_provider_call_id(
                        call_id,
                        audit.provider_request_id.as_deref(),
                        &mut used_provider_call_ids,
                    );
                    sqlx::query("INSERT INTO content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, duration_ms, input_tokens, output_tokens, cost_microunits, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                        .bind(call_id)
                        .bind(&attempt_event_id)
                        .bind(provider_call_id)
                        .bind(audit.model)
                        .bind(audit.status)
                        .bind(audit.duration_ms)
                        .bind(audit.input_tokens)
                        .bind(audit.output_tokens)
                        .bind(Option::<i64>::None)
                        .bind(&now)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            let token_count = match (input_tokens, output_tokens) {
                (Some(input), Some(output)) => Some(input.saturating_add(output)),
                _ => None,
            };
            sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, retry_eligible, duration_ms, token_count, cost_microunits, created_at) SELECT ?, work_item_id, attempt_no, trigger, 'attempt_completed', 'ready', 0, ?, ?, ?, ? FROM content_attempt_events WHERE id = ?")
                .bind(local_id::generate_local_id().to_string())
                .bind(duration_ms)
                .bind(token_count)
                .bind(Option::<i64>::None)
                .bind(&now)
                .bind(&attempt_event_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE content_work_items SET status = 'ready', finished_at = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ?, retry_after_at = NULL WHERE id = ?")
                .bind(&now)
                .bind(&now)
                .bind(&work.id)
                .execute(&mut *tx)
                .await?;
            let projection_id = sqlx::query_scalar::<_, String>("INSERT INTO content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, active_work_item_id, payload_json, published_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash) DO UPDATE SET work_item_id = excluded.work_item_id, active_work_item_id = excluded.active_work_item_id, payload_json = excluded.payload_json, published_at = excluded.published_at, updated_at = excluded.updated_at RETURNING id")
                .bind(local_id::generate_local_id().to_string())
                .bind(&work.canonical_resource_type)
                .bind(&work.canonical_resource_id)
                .bind(&work.pipeline)
                .bind(&work.variant)
                .bind(&work.target_lang)
                .bind(&work.protocol_version)
                .bind(model)
                .bind(&work.source_hash)
                .bind(&work.id)
                .bind(&work.id)
                .bind(output.to_string())
                .bind(&now)
                .bind(&now)
                .fetch_one(&mut *tx)
                .await?;
            let identity_id = content_identity_upgrade::ensure_identity_for_work(
                tx.as_transaction_mut(),
                &work.id,
                &now,
            )
            .await?;
            sqlx::query("INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(identity_id) DO UPDATE SET work_item_id = excluded.work_item_id, active_work_item_id = excluded.active_work_item_id, source_projection_id = excluded.source_projection_id, payload_json = excluded.payload_json, published_at = excluded.published_at, updated_at = excluded.updated_at")
                .bind(identity_id)
                .bind(&work.id)
                .bind(&work.id)
                .bind(projection_id)
                .bind(output.to_string())
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE content_batch_items SET result_status = 'ready', updated_at = ? WHERE work_item_id = ? AND batch_id = ?")
                .bind(&now)
                .bind(&work.id)
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE content_batches SET status = 'completed', finished_at = ?, updated_at = ? WHERE id = ?")
                .bind(&now)
                .bind(&now)
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
        }
        Err(error) => {
            let error_text = error.to_string();
            let llm_class =
                ai::llm_failure_class(&error).or_else(|| global_execution_failure_class(&error));
            let class = output_validation_error_code(&error)
                .map(str::to_owned)
                .or_else(|| {
                    llm_class
                        .map(|value| value.as_str().to_owned())
                        .or_else(|| {
                            crate::translation_error::classify_translation_error(Some(
                                error_text.as_str(),
                            ))
                            .map(|value| value.code.to_owned())
                        })
                })
                .unwrap_or_else(|| "unknown_internal_error".to_owned());
            let retryable = llm_class
                .is_some_and(crate::llm_contract::LlmFailureClass::is_recoverable)
                || matches!(
                    class.as_str(),
                    "output_contract_invalid" | "output_truncated" | "reading_evidence_unavailable"
                );
            let retryable = retryable
                && !(class == "output_contract_invalid"
                    && work.attempt_count >= OUTPUT_CONTRACT_MAX_ATTEMPTS);
            let now = Utc::now();
            let next_retry = next_retry_at_for_failure(
                work.attempt_count,
                work.retry_expires_at.as_deref(),
                retryable,
                now,
            );
            let now_text = now.to_rfc3339();
            let retry_after =
                (Utc::now() + chrono::Duration::seconds(RETRY_COOLDOWN_SECS)).to_rfc3339();
            let retry_expires = (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
            let attempt_event_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started' LIMIT 1",
            )
            .bind(&work.id)
            .bind(work.attempt_count)
            .fetch_one(&mut *tx)
            .await?;
            let error_summary =
                crate::translation_error::translation_error_summary(Some(error_text.as_str()));
            let linked_call_ids = unique_call_ids(
                output_validation_call_ids(&error)
                    .into_iter()
                    .chain(global_execution_call_ids(&error))
                    .chain(ai::llm_call_id(&error))
                    .collect(),
            );
            let mut call_audits = Vec::with_capacity(linked_call_ids.len());
            for call_id in &linked_call_ids {
                call_audits.push((
                    call_id.clone(),
                    load_llm_call_audit(tx.as_transaction_mut(), call_id).await?,
                ));
            }
            let link_status = if output_validation_error_code(&error).is_some() {
                "succeeded"
            } else {
                "failed"
            };
            if call_audits.is_empty() {
                let audit_call_id = local_id::generate_local_id().to_string();
                if let Err(audit_error) = persist_attempt_llm_call_audit(
                    tx.as_transaction_mut(),
                    AttemptLlmCallAudit {
                        audit_call_id: &audit_call_id,
                        attempt_event_id: &attempt_event_id,
                        provider_call_id: "unknown",
                        model: route_snapshot
                            .first()
                            .map(String::as_str)
                            .unwrap_or("unknown"),
                        status: link_status,
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                        error_code: &class,
                        error_summary: error_summary.as_deref(),
                        created_at: now_text.as_str(),
                    },
                )
                .await
                {
                    warn!(
                        ?audit_error,
                        work_item_id = %work.id,
                        attempt_event_id = %attempt_event_id,
                        "failed to persist content processing call audit"
                    );
                }
            } else {
                let mut used_provider_call_ids = HashSet::new();
                for (call_id, audit) in &call_audits {
                    let audit = audit.clone().unwrap_or_else(|| LlmCallAudit {
                        provider_request_id: None,
                        model: route_snapshot
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "unknown".to_owned()),
                        status: link_status.to_owned(),
                        duration_ms: None,
                        input_tokens: None,
                        output_tokens: None,
                    });
                    let provider_call_id = unique_provider_call_id(
                        call_id,
                        audit.provider_request_id.as_deref(),
                        &mut used_provider_call_ids,
                    );
                    if let Err(audit_error) = persist_attempt_llm_call_audit(
                        tx.as_transaction_mut(),
                        AttemptLlmCallAudit {
                            audit_call_id: call_id,
                            attempt_event_id: &attempt_event_id,
                            provider_call_id: &provider_call_id,
                            model: &audit.model,
                            status: &audit.status,
                            duration_ms: audit.duration_ms,
                            input_tokens: audit.input_tokens,
                            output_tokens: audit.output_tokens,
                            error_code: &class,
                            error_summary: error_summary.as_deref(),
                            created_at: now_text.as_str(),
                        },
                    )
                    .await
                    {
                        warn!(
                            ?audit_error,
                            work_item_id = %work.id,
                            attempt_event_id = %attempt_event_id,
                            call_id = %call_id,
                            "failed to persist content processing call audit"
                        );
                    }
                }
            }
            sqlx::query("UPDATE content_work_items SET status = 'failed', failure_class = ?, next_retry_at = ?, retry_expires_at = COALESCE(retry_expires_at, ?), retry_after_at = ?, finished_at = ?, lease_owner = NULL, lease_expires_at = NULL, updated_at = ? WHERE id = ?")
                .bind(&class)
                .bind(&next_retry)
                .bind(&retry_expires)
                .bind(&retry_after)
                .bind(now_text.as_str())
                .bind(now_text.as_str())
                .bind(&work.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE content_batch_items SET result_status = 'failed', error_code = ?, error_summary = ?, updated_at = ? WHERE work_item_id = ? AND batch_id = ?")
                .bind(&class)
                .bind(error_summary.as_deref())
                .bind(now_text.as_str())
                .bind(&work.id)
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
            let token_count = match (
                call_audits
                    .iter()
                    .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.input_tokens))
                    .reduce(i64::saturating_add),
                call_audits
                    .iter()
                    .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.output_tokens))
                    .reduce(i64::saturating_add),
            ) {
                (Some(input), Some(output)) => Some(input.saturating_add(output)),
                _ => None,
            };
            sqlx::query("INSERT OR IGNORE INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, next_retry_at, duration_ms, token_count, cost_microunits, created_at) SELECT ?, work_item_id, attempt_no, trigger, 'attempt_completed', 'failed', ?, ?, ?, ?, ?, ?, ?, ?, ? FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_started'")
                .bind(local_id::generate_local_id().to_string())
                .bind(&class)
                .bind(error_summary)
                .bind(&class)
                .bind(i64::from(next_retry.is_some()))
                .bind(&next_retry)
                .bind(
                    call_audits
                        .iter()
                        .filter_map(|(_, audit)| audit.as_ref().and_then(|audit| audit.duration_ms))
                        .reduce(i64::saturating_add),
                )
                .bind(token_count)
                .bind(Option::<i64>::None)
                .bind(now_text.as_str())
                .bind(&work.id)
                .bind(work.attempt_count)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE content_batches SET status = 'failed', finished_at = ?, updated_at = ?, error_code = ?, error_summary = ? WHERE id = ?")
                .bind(now_text.as_str())
                .bind(now_text.as_str())
                .bind(&class)
                .bind(&class)
                .bind(work.batch_id.as_deref().unwrap_or_default())
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

enum GlobalSchedulerAttempt {
    Idle,
    Claimed,
    ClaimedDatabaseFailure(anyhow::Error),
    BackgroundAdmissionDenied(anyhow::Error),
}

async fn run_once_with_outcome(state: &AppState) -> Result<GlobalSchedulerAttempt> {
    run_once_with_admission(state, &CONTENT_CLAIM_ADMISSION).await
}

async fn run_once_with_admission(
    state: &AppState,
    claim_admission: &ClaimAdmission,
) -> Result<GlobalSchedulerAttempt> {
    if current_mode(&state.pool).await? != ContentProcessingMode::Global {
        return Ok(GlobalSchedulerAttempt::Idle);
    }
    if !content_identity_upgrade::is_complete(&state.pool).await? {
        return Ok(GlobalSchedulerAttempt::Idle);
    }
    if let Err(error) = recover_due_with_admission(state, claim_admission).await {
        if is_sqlite_background_admission_error(error.as_ref()) {
            return Ok(GlobalSchedulerAttempt::BackgroundAdmissionDenied(error));
        }
        return Err(error);
    }
    if provider_breaker_open(state).await {
        defer_queued_for_provider(state).await?;
        return Ok(GlobalSchedulerAttempt::Idle);
    }
    let worker_count = state
        .translation_scheduler
        .desired_config()
        .await
        .general_worker_concurrency
        .max(1);
    // With a single general worker there is no separate background slot to
    // reserve; allowing one manual slot prevents accepted retries starving
    // forever. With two or more workers, retain one slot for background work.
    let manual_limit = if worker_count > 1 {
        i64::try_from(worker_count.saturating_sub(1)).unwrap_or(i64::MAX)
    } else {
        1
    };
    let Some(work) = (match claim_next_with_admission(state, manual_limit, claim_admission).await {
        Ok(work) => work,
        Err(error) if is_sqlite_background_admission_error(error.as_ref()) => {
            return Ok(GlobalSchedulerAttempt::BackgroundAdmissionDenied(error));
        }
        Err(error) => return Err(error),
    }) else {
        return Ok(GlobalSchedulerAttempt::Idle);
    };
    let execution =
        crate::metrics::observe_worker("content", "attempt", execute(state, work)).await;
    claim_admission.wake();
    match execution {
        Ok(()) => Ok(GlobalSchedulerAttempt::Claimed),
        Err(error) if is_sqlite_database_error(error.as_ref()) => {
            Ok(GlobalSchedulerAttempt::ClaimedDatabaseFailure(error))
        }
        Err(error) => {
            warn!(?error, "global content processing execution failed");
            Ok(GlobalSchedulerAttempt::Claimed)
        }
    }
}

pub fn spawn_global_scheduler(state: Arc<AppState>) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        let mut workers = JoinSet::new();
        let mut worker_count = 0usize;
        let desired_workers = Arc::new(AtomicUsize::new(0));
        loop {
            let desired = state
                .translation_scheduler
                .desired_config()
                .await
                .general_worker_concurrency
                .max(1);
            desired_workers.store(desired, Ordering::Release);
            while workers.try_join_next().is_some() {
                worker_count = worker_count.saturating_sub(1);
            }
            if desired > worker_count {
                let first_new_worker = worker_count;
                for worker_index in first_new_worker..desired {
                    let worker_state = state.clone();
                    let worker_target = desired_workers.clone();
                    workers.spawn(async move {
                        let mut claim_backoff = WorkerBackoff::default();
                        let mut execution_backoff = WorkerBackoff::default();
                        loop {
                            if worker_index >= worker_target.load(Ordering::Acquire) {
                                break;
                            }
                            match crate::metrics::observe_worker(
                                "content",
                                "logical",
                                run_once_with_outcome(worker_state.as_ref()),
                            )
                            .await
                            {
                                Ok(GlobalSchedulerAttempt::Idle) => {
                                    claim_backoff.reset();
                                    execution_backoff.reset();
                                    CONTENT_CLAIM_ADMISSION
                                        .wait(Duration::from_millis(250))
                                        .await;
                                }
                                Ok(GlobalSchedulerAttempt::Claimed) => {
                                    claim_backoff.reset();
                                    execution_backoff.reset();
                                    CONTENT_CLAIM_ADMISSION
                                        .wait(Duration::from_millis(250))
                                        .await;
                                }
                                Ok(GlobalSchedulerAttempt::ClaimedDatabaseFailure(error)) => {
                                    claim_backoff.reset();
                                    let retry_after = execution_backoff.next_delay();
                                    warn!(
                                        lane = "content_processing_execute",
                                        error_kind = "database_attempt",
                                        failure_count = execution_backoff.failure_count(),
                                        ?error,
                                        retry_after_ms = retry_after.as_millis(),
                                        "global content processing execution failed; backing off"
                                    );
                                    sleep(retry_after).await;
                                }
                                Ok(GlobalSchedulerAttempt::BackgroundAdmissionDenied(error)) => {
                                    let retry_after = claim_backoff.next_delay();
                                    debug!(
                                        lane = "content_processing_background_admission",
                                        error_kind = "background_admission",
                                        failure_count = claim_backoff.failure_count(),
                                        ?error,
                                        retry_after_ms = retry_after.as_millis(),
                                        "global content processing background writer admission was denied; backing off"
                                    );
                                    sleep(retry_after).await;
                                }
                                Err(error) => {
                                    let retry_after = claim_backoff.next_delay();
                                    warn!(
                                        lane = "content_processing_recovery_claim",
                                        error_kind = "database_attempt",
                                        failure_count = claim_backoff.failure_count(),
                                        ?error,
                                        retry_after_ms = retry_after.as_millis(),
                                        "global content processing scheduler failed; backing off"
                                    );
                                    sleep(retry_after).await;
                                }
                            }
                        }
                    });
                }
                worker_count = desired;
            }
            sleep(Duration::from_millis(250)).await;
        }
    })
    .abort_handle()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::{
        borrow::Cow,
        collections::VecDeque,
        io,
        sync::{Arc, Mutex},
        time::Duration as StdDuration,
    };

    use super::*;
    use crate::config::AppConfig;
    use crate::crypto::EncryptionKey;
    use crate::observability::LoggingThresholds;
    use crate::session_store::{CoordinatedSessionLayer, CoordinatedSqliteSessionStore};
    use crate::state::{build_oauth_client, build_webauthn};
    use crate::translations::{
        TranslationRequestItemInput, TranslationRuntimeConfig, TranslationSchedulerController,
    };
    use axum::{
        Router,
        body::Body,
        extract::Extension,
        http::Request,
        middleware,
        routing::{get, post},
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    use tokio::sync::Notify;
    use tower::{ServiceBuilder, ServiceExt};
    use tower_sessions::{Expiry, Session};
    use url::Url;

    async fn pool(mode: &str) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE content_processing_control (id INTEGER PRIMARY KEY, mode TEXT NOT NULL, switch_token TEXT, updated_at TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO content_processing_control (id, mode, updated_at) VALUES (1, ?, CURRENT_TIMESTAMP)")
            .bind(mode)
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn global_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
        "CREATE TABLE notifications (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, thread_id TEXT NOT NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0078_content_processing_global_model.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0084_content_processing_model_independent_identity.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0086_content_work_admission_events.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0092_content_work_supersession_lookup_index.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("ALTER TABLE content_work_items ADD COLUMN evidence_snapshot_id TEXT")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "ALTER TABLE content_work_items ADD COLUMN evidence_status TEXT NOT NULL DEFAULT 'not_required' CHECK (evidence_status IN ('not_required', 'pending', 'ready', 'failed'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE INDEX idx_content_work_items_evidence ON content_work_items(evidence_snapshot_id, evidence_status, status)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE content_processing_control SET mode = 'global' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE content_identity_upgrade_control SET status = 'completed', phase = 'complete' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn global_execution_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::database_migrations::run(&pool).await.unwrap();
        sqlx::query("UPDATE content_processing_control SET mode = 'global' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE content_identity_upgrade_control SET status = 'completed', phase = 'complete' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[derive(Clone, Default)]
    struct SharedLogBuffer(Arc<Mutex<Vec<u8>>>);

    struct SharedLogWriter(Arc<Mutex<Vec<u8>>>);

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedLogBuffer {
        type Writer = SharedLogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            SharedLogWriter(self.0.clone())
        }
    }

    impl io::Write for SharedLogWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("shared log buffer lock")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SharedLogBuffer {
        fn json_events(&self) -> Vec<Value> {
            let bytes = self.0.lock().expect("shared log buffer lock").clone();
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        }
    }

    #[tokio::test]
    async fn failed_llm_call_audit_persists_classification_and_usage() {
        let pool = global_pool().await;
        insert_test_work(&pool, "audit-work", "running", 1, None).await;
        sqlx::query(
            "INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, created_at) VALUES ('audit-event', 'audit-work', 1, 'initial', 'attempt_started', CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut transaction = pool.begin().await.unwrap();
        persist_attempt_llm_call_audit(
            &mut transaction,
            AttemptLlmCallAudit {
                audit_call_id: "audit-call",
                attempt_event_id: "audit-event",
                provider_call_id: "provider-request-1",
                model: "test-model",
                status: "failed",
                duration_ms: Some(125),
                input_tokens: Some(12),
                output_tokens: Some(8),
                error_code: "provider_unavailable",
                error_summary: Some("provider request failed"),
                created_at: "2026-09-20T12:00:00Z",
            },
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();

        let audit = sqlx::query_as::<_, (String, String, String, i64, i64, String)>(
            "SELECT status, provider_call_id, error_code, duration_ms, input_tokens, error_summary FROM content_attempt_llm_calls WHERE id = 'audit-call'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audit.0, "failed");
        assert_eq!(audit.1, "provider-request-1");
        assert_eq!(audit.2, "provider_unavailable");
        assert_eq!(audit.3, 125);
        assert_eq!(audit.4, 12);
        assert_eq!(audit.5, "provider request failed");
    }

    fn global_state(pool: SqlitePool) -> Arc<AppState> {
        global_state_with_writer(pool, crate::sqlite_write::SqliteWriteCoordinator::new())
    }

    fn global_state_with_writer(
        pool: SqlitePool,
        sqlite_writer: crate::sqlite_write::SqliteWriteCoordinator,
    ) -> Arc<AppState> {
        let encryption_key =
            EncryptionKey::from_base64("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let config = AppConfig {
            bind_addr: "127.0.0.1:58090".parse::<SocketAddr>().unwrap(),
            public_base_url: Url::parse("http://127.0.0.1:58090").unwrap(),
            database_url: "sqlite::memory:".to_owned(),
            database_pool_max_connections: 1,
            static_dir: None,
            task_log_dir: std::env::temp_dir().join("octo-rill-content-processing-tests"),
            job_worker_concurrency: 1,
            encryption_key: encryption_key.clone(),
            github: crate::config::GitHubOAuthConfig {
                client_id: "test-client-id".to_owned(),
                client_secret: "test-client-secret".to_owned(),
                redirect_url: Url::parse("http://127.0.0.1:58090/auth/callback").unwrap(),
            },
            linuxdo: None,
            ai: Some(crate::config::AiConfig {
                base_url: Url::parse("https://ai.example.test/v1/").unwrap(),
                model: "test-model".to_owned(),
                api_key: "test-api-key".to_owned(),
            }),
            ai_max_concurrency: 1,
            ai_daily_at_local: None,
            app_default_time_zone: "UTC".to_owned(),
            logging: LoggingThresholds::default(),
        };
        let github_oauth = build_oauth_client(&config).unwrap();
        let webauthn = build_webauthn(&config).unwrap();
        Arc::new(AppState {
            config,
            pool,
            sqlite_writer,
            api_key_last_used_touches: crate::api_keys::ApiKeyLastUsedTouchQueue::new(),
            http: reqwest::Client::new(),
            github_rest_http: reqwest::Client::new(),
            github_rest_api_base: Url::parse("https://api.github.com/").unwrap(),
            github_graphql_url: Url::parse("https://api.github.com/graphql").unwrap(),
            github_oauth,
            linuxdo_oauth: None,
            webauthn,
            encryption_key,
            llm_scheduler: Arc::new(ai::LlmScheduler::new(1)),
            translation_scheduler: Arc::new(TranslationSchedulerController::new(
                TranslationRuntimeConfig::default(),
            )),
            runtime_owner_id: "content-processing-test-owner".to_owned(),
        })
    }

    async fn spawn_test_ai_server(app: Router) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test ai server");
        let addr = listener.local_addr().expect("resolve test ai server addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test ai app");
        });
        Url::parse(&format!("http://{addr}/v1/")).expect("parse test ai base url")
    }

    async fn spawn_sequenced_test_ai_server(
        responses: Vec<(&str, &str)>,
    ) -> (Url, Arc<Mutex<Vec<u32>>>, Arc<Mutex<Vec<String>>>) {
        let responses = Arc::new(Mutex::new(
            responses
                .into_iter()
                .map(|(content, finish_reason)| (content.to_owned(), finish_reason.to_owned()))
                .collect::<VecDeque<_>>(),
        ));
        let requested_tokens = Arc::new(Mutex::new(Vec::new()));
        let requested_models = Arc::new(Mutex::new(Vec::new()));
        let response_state = responses.clone();
        let token_state = requested_tokens.clone();
        let model_state = requested_models.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(request): Json<Value>| {
                let response_state = response_state.clone();
                let token_state = token_state.clone();
                let model_state = model_state.clone();
                async move {
                    token_state
                        .lock()
                        .expect("token state lock")
                        .push(request["max_tokens"].as_u64().unwrap_or_default() as u32);
                    model_state
                        .lock()
                        .expect("model state lock")
                        .push(request["model"].as_str().unwrap_or_default().to_owned());
                    let (content, finish_reason) = response_state
                        .lock()
                        .expect("response state lock")
                        .pop_front()
                        .expect("mock response remains");
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "mock-provider-response",
                            "choices": [{
                                "message": {"content": content},
                                "finish_reason": finish_reason
                            }],
                            "usage": {
                                "prompt_tokens": 10,
                                "completion_tokens": 5,
                                "total_tokens": 15
                            }
                        })),
                    )
                }
            }),
        );
        (
            spawn_test_ai_server(app).await,
            requested_tokens,
            requested_models,
        )
    }

    async fn seed_executable_work(pool: &SqlitePool, id: &str, target_slots: &[&str]) {
        sqlx::query("INSERT INTO repo_releases (id, repo_id, release_id, tag_name, html_url, detected_at, updated_at) VALUES (?, 1, 12345, 'v1', 'https://example.test/releases/12345', '2026-01-01T00:00:01Z', '2026-01-01T00:00:00Z')")
            .bind(format!("release-row-{id}"))
            .execute(pool)
            .await
            .unwrap();
        let source_snapshot = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                {"slot": "source_revision_tiebreak", "text": "https://example.test/releases/12345\nv1\nv1\n"},
                {"slot": "title", "text": "A release title"}
            ],
            "target_slots": target_slots
        });
        sqlx::query("INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', '12345', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', 'queued', 0, 0, 1, 0, '2000-01-01T00:00:00Z', '2000-01-01T00:00:00Z')")
            .bind(id)
            .bind(format!("source-hash-{id}"))
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(source_snapshot.to_string())
            .execute(pool)
            .await
            .unwrap();
    }

    async fn set_persisted_llm_models(pool: &SqlitePool, models: &[&str]) {
        let models = serde_json::to_string(models).expect("serialize test route models");
        sqlx::query(
            "INSERT INTO admin_runtime_settings (id, llm_models_json, llm_max_concurrency, translation_general_worker_concurrency, translation_dedicated_worker_concurrency, created_at, updated_at) VALUES (1, ?, 1, 1, 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP) ON CONFLICT(id) DO UPDATE SET llm_models_json = excluded.llm_models_json",
        )
        .bind(models)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn assert_retryable_failure(pool: &SqlitePool, work_id: &str, attempt_no: i64) {
        let (status, failure_class, work_next_retry, lease_owner): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, failure_class, next_retry_at, lease_owner FROM content_work_items WHERE id = ?",
        )
        .bind(work_id)
        .fetch_one(pool)
        .await
        .unwrap();
        let (error_code, retry_eligible, event_next_retry): (Option<String>, i64, Option<String>) =
            sqlx::query_as(
                "SELECT error_code, retry_eligible, next_retry_at FROM content_attempt_events WHERE work_item_id = ? AND attempt_no = ? AND event_type = 'attempt_completed'",
            )
            .bind(work_id)
            .bind(attempt_no)
            .fetch_one(pool)
            .await
            .unwrap();

        assert_eq!(status, "failed");
        assert_eq!(failure_class.as_deref(), error_code.as_deref());
        assert!(work_next_retry.is_some());
        assert_eq!(work_next_retry, event_next_retry);
        assert_eq!(lease_owner, None);
        assert_eq!(retry_eligible, 1);
    }

    async fn insert_test_work(
        pool: &SqlitePool,
        id: &str,
        status: &str,
        attempt_count: i64,
        next_retry_at: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, next_retry_at, created_at, updated_at) VALUES (?, 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-1', ?, 'test-model', '{}', 'config-1', ?, 0, 0, 1, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind(id)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(status)
        .bind(attempt_count)
        .bind(next_retry_at)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn execute_persists_failure_finalization_atomically() {
        let pool = global_execution_pool().await;
        sqlx::query("INSERT INTO repo_releases (id, repo_id, release_id, tag_name, html_url, detected_at, updated_at) VALUES ('test-release', 1, 12345, 'v1', 'https://example.test/releases/12345', '2026-01-01T00:00:01Z', '2026-01-01T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        let source_snapshot = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                {"slot": "source_revision_tiebreak", "text": "https://example.test/releases/12345\nv1\nv1\n"},
                {"slot": "title", "text": "A release title"}
            ],
            "target_slots": ["title_zh"]
        });
        sqlx::query("INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES ('execute-failure-work', 'release', '12345', 'translation', 'summary', 'zh-CN', 'source-hash', ?, 'test-model', ?, 'test-fingerprint', 'queued', 0, 0, 1, 0, '2000-01-01T00:00:00Z', '2000-01-01T00:00:00Z')")
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(source_snapshot.to_string())
            .execute(&pool)
            .await
            .unwrap();

        let base_url = spawn_test_ai_server(Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": {"message": "synthetic provider failure"}})),
                )
            }),
        ))
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        let batch_id = work.batch_id.clone().expect("claimed work has a batch");
        let execution = execute(&state, work).await;
        assert!(
            execution.is_ok(),
            "failure finalizer returned: {execution:?}"
        );

        let (work_status, failure_class, work_retry, lease_owner, lease_expires_at): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as("SELECT status, failure_class, next_retry_at, lease_owner, lease_expires_at FROM content_work_items WHERE id = 'execute-failure-work'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(work_status, "failed");
        assert!(failure_class.is_some());
        assert_eq!(lease_owner, None);
        assert_eq!(lease_expires_at, None);

        let (result_status, event_class, retry_eligible, event_retry): (
            String,
            Option<String>,
            i64,
            Option<String>,
        ) = sqlx::query_as("SELECT result_status, failure_class, retry_eligible, next_retry_at FROM content_attempt_events WHERE work_item_id = 'execute-failure-work' AND attempt_no = ? AND event_type = 'attempt_completed'")
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(result_status, "failed");
        assert_eq!(event_class, failure_class);
        assert_eq!(work_retry, event_retry);
        assert_eq!(retry_eligible, 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'execute-failure-work' AND attempt_no = ? AND event_type = 'attempt_completed'")
                .bind(attempt_no)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );

        let started_event_id: String = sqlx::query_scalar(
            "SELECT id FROM content_attempt_events WHERE work_item_id = 'execute-failure-work' AND attempt_no = ? AND event_type = 'attempt_started'",
        )
        .bind(attempt_no)
        .fetch_one(&pool)
        .await
        .unwrap();
        let (call_status, linked_event_id): (String, String) = sqlx::query_as(
            "SELECT status, attempt_event_id FROM content_attempt_llm_calls WHERE attempt_event_id = ?",
        )
        .bind(&started_event_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(call_status, "failed");
        assert_eq!(linked_event_id, started_event_id);

        let batch_item_status: String = sqlx::query_scalar(
            "SELECT result_status FROM content_batch_items WHERE work_item_id = 'execute-failure-work' AND batch_id = ?",
        )
        .bind(&batch_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let batch_status: String =
            sqlx::query_scalar("SELECT status FROM content_batches WHERE id = ?")
                .bind(&batch_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(batch_item_status, "failed");
        assert_eq!(batch_status, "failed");
    }

    #[tokio::test]
    async fn execute_normalizes_wrapped_output_and_persists_declared_projection() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "wrapped-output-work", &["title_zh"]).await;
        let base_url = spawn_sequenced_test_ai_server(vec![(
            r#"{"output":{"title_zh":"标题","status":"ready"}}"#,
            "stop",
        )])
        .await
        .0;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        let status: String = sqlx::query_scalar(
            "SELECT status FROM content_work_items WHERE id = 'wrapped-output-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "ready");
        let payload: String = sqlx::query_scalar(
            "SELECT payload_json FROM content_result_projections WHERE work_item_id = 'wrapped-output-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            json!({"title_zh": "标题"})
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'wrapped-output-work' AND attempt_no = ? AND event_type = 'attempt_started') AND status = 'succeeded'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn execute_rejects_unknown_output_wrapper_after_provider_success() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "unknown-wrapper-work", &["title_zh"]).await;
        let base_url = spawn_sequenced_test_ai_server(vec![(
            r#"{"title_zh":"标题","result":{"title_zh":"错误"}}"#,
            "stop",
        )])
        .await
        .0;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        let (status, failure_class, error_code): (String, String, String) = sqlx::query_as(
            "SELECT w.status, w.failure_class, e.error_code FROM content_work_items w JOIN content_attempt_events e ON e.work_item_id = w.id AND e.attempt_no = ? AND e.event_type = 'attempt_completed' WHERE w.id = 'unknown-wrapper-work'",
        )
        .bind(attempt_no)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(failure_class, "output_contract_invalid");
        assert_eq!(error_code, "output_contract_invalid");
        assert_retryable_failure(&pool, "unknown-wrapper-work", attempt_no).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_result_projections WHERE work_item_id = 'unknown-wrapper-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'unknown-wrapper-work' AND attempt_no = ? AND event_type = 'attempt_started') AND status = 'succeeded'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn execute_rotates_contract_failure_to_next_route_model() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "contract-rotation-work", &["title_zh"]).await;
        set_persisted_llm_models(&pool, &["model-a", "model-b"]).await;
        let (base_url, _, requested_models) = spawn_sequenced_test_ai_server(vec![
            (r#"{"title_zh":""}"#, "stop"),
            (r#"{"title_zh":"标题"}"#, "stop"),
        ])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        assert_eq!(
            *requested_models.lock().expect("model state lock"),
            vec!["model-a".to_owned(), "model-b".to_owned()]
        );
        let status: String = sqlx::query_scalar(
            "SELECT status FROM content_work_items WHERE id = 'contract-rotation-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "ready");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'contract-rotation-work' AND attempt_no = ? AND event_type = 'attempt_started') AND status = 'succeeded'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn execute_stops_contract_retry_after_bounded_attempts() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "contract-cap-work", &["title_zh"]).await;
        set_persisted_llm_models(&pool, &["model-a", "model-b", "model-c", "model-d"]).await;
        sqlx::query(
            "UPDATE content_work_items SET attempt_count = 1 WHERE id = 'contract-cap-work'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (base_url, _, requested_models) = spawn_sequenced_test_ai_server(vec![
            (r#"{"title_zh":""}"#, "stop"),
            (r#"{"title_zh":""}"#, "stop"),
            (r#"{"title_zh":""}"#, "stop"),
        ])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        assert_eq!(attempt_no, 2);
        execute(&state, work).await.unwrap();

        assert_eq!(
            *requested_models.lock().expect("model state lock"),
            vec![
                "model-a".to_owned(),
                "model-b".to_owned(),
                "model-c".to_owned()
            ]
        );
        let (status, failure_class, next_retry_at): (String, String, Option<String>) = sqlx::query_as(
            "SELECT status, failure_class, next_retry_at FROM content_work_items WHERE id = 'contract-cap-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(failure_class, "output_contract_invalid");
        assert_eq!(next_retry_at, None);
        let (retry_eligible, event_next_retry): (i64, Option<String>) = sqlx::query_as(
            "SELECT retry_eligible, next_retry_at FROM content_attempt_events WHERE work_item_id = 'contract-cap-work' AND attempt_no = ? AND event_type = 'attempt_completed'",
        )
        .bind(attempt_no)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(retry_eligible, 0);
        assert_eq!(event_next_retry, None);
    }

    #[tokio::test]
    async fn global_work_lease_renews_only_for_the_current_live_claim() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "lease-renewal-work", &["title_zh"]).await;
        let state = global_state(pool.clone());
        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let short_expiry = (Utc::now() + chrono::Duration::seconds(30)).to_rfc3339();
        sqlx::query("UPDATE content_work_items SET lease_expires_at = ? WHERE id = ?")
            .bind(&short_expiry)
            .bind(&work.id)
            .execute(&pool)
            .await
            .unwrap();

        assert!(renew_global_work_lease(&state, &work).await.unwrap());
        let renewed_expiry: String =
            sqlx::query_scalar("SELECT lease_expires_at FROM content_work_items WHERE id = ?")
                .bind(&work.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            parse_storage_timestamp(&renewed_expiry).unwrap()
                > Utc::now() + chrono::Duration::minutes(4)
        );

        let expired = (Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
        sqlx::query("UPDATE content_work_items SET lease_expires_at = ? WHERE id = ?")
            .bind(expired)
            .bind(&work.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!renew_global_work_lease(&state, &work).await.unwrap());
    }

    #[tokio::test]
    async fn execute_performs_one_length_recovery_and_links_both_calls() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "length-recovery-work", &["title_zh"]).await;
        let (base_url, requested_tokens, requested_models) = spawn_sequenced_test_ai_server(vec![
            (r#"{"title_zh":"截断但仍是 JSON"}"#, "length"),
            (r#"{"title_zh":"完整标题"}"#, "stop"),
        ])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        assert_eq!(
            *requested_tokens.lock().expect("token state lock"),
            vec![GLOBAL_MAX_TOKENS, GLOBAL_LENGTH_RECOVERY_MAX_TOKENS]
        );
        let requested_models = requested_models.lock().expect("model state lock").clone();
        assert_eq!(requested_models.len(), 2);
        assert_eq!(requested_models[0], requested_models[1]);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'length-recovery-work' AND attempt_no = ? AND event_type = 'attempt_started')",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT provider_call_id) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'length-recovery-work' AND attempt_no = ? AND event_type = 'attempt_started')",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        let status: String = sqlx::query_scalar(
            "SELECT status FROM content_work_items WHERE id = 'length-recovery-work'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "ready");
    }

    #[tokio::test]
    async fn execute_marks_second_length_response_as_bounded_truncation_failure() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "length-failure-work", &["title_zh"]).await;
        let (base_url, requested_tokens, requested_models) = spawn_sequenced_test_ai_server(vec![
            (r#"{"title_zh":"第一次截断"}"#, "length"),
            (r#"{"title_zh":"第二次截断"}"#, "length"),
        ])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .base_url = base_url;

        let work = claim_next(&state, 1)
            .await
            .unwrap()
            .expect("queued work should be claimed");
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        assert_eq!(
            *requested_tokens.lock().expect("token state lock"),
            vec![GLOBAL_MAX_TOKENS, GLOBAL_LENGTH_RECOVERY_MAX_TOKENS]
        );
        let requested_models = requested_models.lock().expect("model state lock").clone();
        assert_eq!(requested_models.len(), 2);
        assert_eq!(requested_models[0], requested_models[1]);
        let (status, failure_class, error_code): (String, String, String) = sqlx::query_as(
            "SELECT w.status, w.failure_class, e.error_code FROM content_work_items w JOIN content_attempt_events e ON e.work_item_id = w.id AND e.attempt_no = ? AND e.event_type = 'attempt_completed' WHERE w.id = 'length-failure-work'",
        )
        .bind(attempt_no)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(failure_class, "output_truncated");
        assert_eq!(error_code, "output_truncated");
        assert_retryable_failure(&pool, "length-failure-work", attempt_no).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'length-failure-work' AND attempt_no = ? AND event_type = 'attempt_started')",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE attempt_event_id = (SELECT id FROM content_attempt_events WHERE work_item_id = 'length-failure-work' AND attempt_no = ? AND event_type = 'attempt_started') AND status = 'succeeded'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn reads_modes_and_transitions_only_from_freeze() {
        let pool = pool("rollback_freeze").await;
        assert_eq!(
            current_mode(&pool).await.unwrap(),
            ContentProcessingMode::RollbackFreeze
        );
        assert!(transition_to_global(&pool, "cutover-1").await.unwrap());
        assert_eq!(
            current_mode(&pool).await.unwrap(),
            ContentProcessingMode::Global
        );
        assert!(!transition_to_global(&pool, "cutover-2").await.unwrap());
    }

    #[tokio::test]
    async fn legacy_route_guard_serializes_mode_transition() {
        let pool = pool("legacy").await;
        let state = global_state(pool.clone());
        let route = legacy_writer_route(state.as_ref())
            .await
            .unwrap()
            .expect("legacy mode should expose the legacy route");

        let transition_state = state.clone();
        let transition = tokio::spawn(async move {
            transition_to_rollback_freeze_state(transition_state.as_ref(), "freeze-guard")
                .await
                .unwrap()
        });
        tokio::task::yield_now().await;
        assert!(!transition.is_finished());

        drop(route);
        assert!(transition.await.unwrap());
        assert_eq!(
            current_mode(&pool).await.unwrap(),
            ContentProcessingMode::RollbackFreeze
        );
    }

    #[tokio::test]
    async fn legacy_mode_can_enter_the_controlled_freeze_window() {
        let pool = pool("legacy").await;
        let mut tx = pool.begin().await.unwrap();
        assert!(
            transition_to_rollback_freeze_in_transaction(&mut tx, "freeze-1")
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert_eq!(
            current_mode(&pool).await.unwrap(),
            ContentProcessingMode::RollbackFreeze
        );
        let mut tx = pool.begin().await.unwrap();
        assert!(
            !transition_to_rollback_freeze_in_transaction(&mut tx, "freeze-2")
                .await
                .unwrap()
        );
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn migration_preserves_legacy_rows_and_creates_only_global_tables() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE translation_work_items (id TEXT PRIMARY KEY, scope_user_id TEXT NOT NULL, kind TEXT NOT NULL, entity_id TEXT NOT NULL, target_lang TEXT NOT NULL, source_hash TEXT NOT NULL, result_status TEXT, status TEXT NOT NULL, attempt_count INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP); CREATE TABLE ai_translations (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, lang TEXT NOT NULL, source_hash TEXT NOT NULL, status TEXT NOT NULL, title TEXT, summary TEXT, value TEXT NOT NULL); CREATE TABLE notifications (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, thread_id TEXT NOT NULL, updated_at TEXT); INSERT INTO translation_work_items (id, scope_user_id, kind, entity_id, target_lang, source_hash, result_status, status) VALUES ('legacy-1', 'user-1', 'release_summary', 'release-1', 'zh-CN', 'hash-1', 'ready', 'completed'); INSERT INTO ai_translations VALUES ('cache-1', 'user-1', 'release', 'release-1', 'zh-CN', 'hash-1', 'ready', 'Cached title', 'Cached summary', 'cached');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let before_work: (String, String, String, String) =
            sqlx::query_as("SELECT id, kind, entity_id, status FROM translation_work_items")
                .fetch_one(&pool)
                .await
                .unwrap();
        let before_cache: (String, String, String, String, String, String, String, String) =
            sqlx::query_as("SELECT id, user_id, entity_type, entity_id, status, title, summary, value FROM ai_translations")
                .fetch_one(&pool)
                .await
                .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/0078_content_processing_global_model.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0079_admin_collection_read_budget_indexes.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, attempt_count, created_at, updated_at) VALUES ('global-model-a', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-1', 'protocol-1', 'model-a', '{}', 'config-a', 'blocked_config', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('global-model-b', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-1', 'protocol-1', 'model-b', '{}', 'config-b', 'ready', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('global-model-c', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-2', 'protocol-1', 'model-a', '{}', 'config-a', 'ready', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('global-model-d', 'release', 'release-2', 'translation', 'summary', 'zh-CN', 'hash-3', 'protocol-1', 'model-c', '{}', 'config-c', 'ready', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('global-model-e', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-2', 'protocol-1', 'model-b', '{}', 'config-b', 'ready', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_request_links (id, request_id, work_item_id, requester_type, requester_id, authorization_snapshot_json, producer_ref, request_source, delivery_mode, created_at, updated_at) VALUES ('request-link-a', 'request-a', 'global-model-a', 'user', 'user-1', '{}', 'test', 'test', 'async', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, retry_eligible, created_at) VALUES ('attempt-start-a', 'global-model-a', 1, 'initial', 'attempt_started', 0, CURRENT_TIMESTAMP), ('attempt-end-a', 'global-model-a', 1, 'initial', 'attempt_completed', 0, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_attempt_llm_calls (id, attempt_event_id, provider_call_id, model, status, created_at) VALUES ('call-a', 'attempt-start-a', 'provider-call-a', 'model-a', 'failed', CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, payload_json, published_at, updated_at) VALUES ('projection-a', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'protocol-1', 'model-a', 'hash-1', 'global-model-a', '{\"title_zh\":\"A\"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'), ('projection-b', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'protocol-1', 'model-b', 'hash-1', 'global-model-b', '{\"title_zh\":\"B\"}', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z'), ('projection-c', 'release', 'release-2', 'translation', 'summary', 'zh-CN', 'protocol-1', 'model-c', 'hash-3', 'global-model-d', '{\"title_zh\":\"C\"}', '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/0084_content_processing_model_independent_identity.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let after_work: (String, String, String, String) =
            sqlx::query_as("SELECT id, kind, entity_id, status FROM translation_work_items")
                .fetch_one(&pool)
                .await
                .unwrap();
        let after_cache: (String, String, String, String, String, String, String, String) = sqlx::query_as("SELECT id, user_id, entity_type, entity_id, status, title, summary, value FROM ai_translations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(before_work, after_work);
        assert_eq!(before_cache, after_cache);
        let new_table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('content_processing_control', 'content_work_items', 'content_batches', 'content_batch_items', 'content_result_projections', 'content_request_links', 'content_attempt_events', 'content_attempt_llm_calls', 'content_legacy_observations', 'content_work_identities', 'content_work_identity_members', 'content_current_result_projections', 'content_identity_upgrade_control')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(new_table_count, 13);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_items WHERE id IN ('global-model-a', 'global-model-b') AND source_hash = 'hash-1'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_result_projections WHERE id IN ('projection-a', 'projection-b')",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_request_links WHERE id = 'request-link-a'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'global-model-a'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls WHERE id = 'call-a'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        for table in [
            "content_work_identities",
            "content_work_identity_members",
            "content_current_result_projections",
        ] {
            let row_count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(row_count, 0, "compatibility migration backfilled {table}");
        }
        let upgrade_state: (String, String, Option<String>) = sqlx::query_as(
            "SELECT status, phase, cursor FROM content_identity_upgrade_control WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            upgrade_state,
            (
                "pending".to_owned(),
                "work_identity_backfill".to_owned(),
                None
            )
        );
        let attempt_snapshot: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT configuration_snapshot_json, route_snapshot_json, configuration_fingerprint FROM content_attempt_events WHERE id = 'attempt-start-a'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attempt_snapshot, (None, None, None));
        let model_independent_columns: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM pragma_table_info('content_work_identities') ORDER BY cid",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(
            !model_independent_columns
                .iter()
                .any(|column| column == "model_profile")
        );

        for (id, resource_id, source_hash) in [
            ("identity-a", "release-1", "hash-1"),
            ("identity-b", "release-1", "hash-2"),
            ("identity-c", "release-2", "hash-3"),
        ] {
            sqlx::query(
                "INSERT INTO content_work_identities (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, created_at, updated_at) VALUES (?, 'release', ?, 'translation', 'summary', 'zh-CN', ?, 'protocol-1', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(id)
            .bind(resource_id)
            .bind(source_hash)
            .execute(&pool)
            .await
            .unwrap();
        }
        let duplicate_identity = sqlx::query(
            "INSERT INTO content_work_identities (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, created_at, updated_at) VALUES ('identity-duplicate', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-1', 'protocol-1', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(duplicate_identity.is_err());
        for (work_item_id, identity_id, resource_id, source_hash) in [
            ("global-model-a", "identity-a", "release-1", "hash-1"),
            ("global-model-b", "identity-a", "release-1", "hash-1"),
            ("global-model-c", "identity-b", "release-1", "hash-2"),
            ("global-model-d", "identity-c", "release-2", "hash-3"),
        ] {
            sqlx::query(
                "INSERT INTO content_work_identity_members (work_item_id, identity_id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, linked_at) VALUES (?, ?, 'release', ?, 'translation', 'summary', 'zh-CN', ?, 'protocol-1', CURRENT_TIMESTAMP)",
            )
            .bind(work_item_id)
            .bind(identity_id)
            .bind(resource_id)
            .bind(source_hash)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mismatched_work_member = sqlx::query(
            "INSERT INTO content_work_identity_members (work_item_id, identity_id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, linked_at) VALUES ('global-model-e', 'identity-a', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-1', 'protocol-1', CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_work_member.is_err());
        let mismatched_identity_member = sqlx::query(
            "INSERT INTO content_work_identity_members (work_item_id, identity_id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, linked_at) VALUES ('global-model-e', 'identity-a', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'hash-2', 'protocol-1', CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_identity_member.is_err());

        sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-a', 'global-model-a', 'global-model-c', 'projection-b', '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mismatched_projection_provenance = sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-b', 'global-model-c', NULL, 'projection-a', '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_projection_provenance.is_err());
        let mismatched_projection_resource = sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-c', 'global-model-d', NULL, 'projection-a', '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_projection_resource.is_err());
        let mismatched_projection_work = sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-a', 'global-model-c', NULL, NULL, '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_projection_work.is_err());
        let mismatched_active_work = sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-a', 'global-model-a', 'global-model-d', NULL, '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await;
        assert!(mismatched_active_work.is_err());
        let invalid_active_work_update = sqlx::query(
            "UPDATE content_current_result_projections SET active_work_item_id = 'global-model-d' WHERE identity_id = 'identity-a'",
        )
        .execute(&pool)
        .await;
        assert!(invalid_active_work_update.is_err());
        let valid_active_work_update = sqlx::query(
            "UPDATE content_current_result_projections SET active_work_item_id = 'global-model-b' WHERE identity_id = 'identity-a'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(valid_active_work_update.rows_affected(), 1);
        let invalid_provenance_update = sqlx::query(
            "UPDATE content_current_result_projections SET source_projection_id = 'projection-c' WHERE identity_id = 'identity-a'",
        )
        .execute(&pool)
        .await;
        assert!(invalid_provenance_update.is_err());
        let valid_provenance_update = sqlx::query(
            "UPDATE content_current_result_projections SET source_projection_id = 'projection-a' WHERE identity_id = 'identity-a'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(valid_provenance_update.rows_affected(), 1);
        sqlx::query(
            "INSERT INTO content_current_result_projections (identity_id, work_item_id, active_work_item_id, source_projection_id, payload_json, published_at, updated_at) VALUES ('identity-b', 'global-model-c', NULL, NULL, '{}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN ('idx_notifications_admin_canonical_source', 'idx_translation_work_items_admin_entity_kind_attempt')",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        let notification_index_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_notifications_admin_canonical_source'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(notification_index_sql.contains("(thread_id, updated_at DESC, id DESC)"));
        let work_item_index_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_translation_work_items_admin_entity_kind_attempt'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(work_item_index_sql.contains("(entity_id, kind, attempt_count DESC)"));
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT mode FROM content_processing_control WHERE id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "legacy"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_legacy_observations")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        let mut tx = pool.begin().await.unwrap();
        assert!(
            transition_to_rollback_freeze_in_transaction(&mut tx, "freeze-1")
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert!(transition_to_global(&pool, "global-1").await.unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_legacy_observations")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT classification FROM content_legacy_observations WHERE legacy_table = 'translation_work_items'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "legacy_cached"
        );
    }

    #[tokio::test]
    async fn legacy_writer_is_frozen_in_rollback_and_global_modes() {
        for mode in ["rollback_freeze", "global"] {
            let pool = pool(mode).await;
            let error = ensure_legacy_writer(&pool)
                .await
                .expect_err("writer must be blocked");
            assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.code(), "content_processing_transition");
        }
    }

    #[tokio::test]
    async fn migration_preceding_migrator_is_rejected_after_global_schema() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::database_migrations::run(&pool).await.unwrap();

        let current_migrations = sqlx::migrate!("./migrations");
        let pre_cutover_migrator = sqlx::migrate::Migrator {
            migrations: Cow::Owned(
                current_migrations
                    .iter()
                    .filter(|migration| migration.version < CONTENT_PROCESSING_MIGRATION_VERSION)
                    .cloned()
                    .collect(),
            ),
            ignore_missing: false,
            locking: true,
            no_tx: false,
        };
        let error = pre_cutover_migrator
            .run(&pool)
            .await
            .expect_err("a migrator without 0078 must be rejected");
        assert!(matches!(
            error,
            sqlx::migrate::MigrateError::VersionMissing(CONTENT_PROCESSING_MIGRATION_VERSION)
        ));
    }

    #[tokio::test]
    async fn ready_projection_remains_readable_after_model_profile_changes() {
        let pool = global_pool().await;
        insert_test_work(&pool, "model-a-work", "ready", 0, None).await;
        sqlx::query(
            "INSERT INTO content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, active_work_item_id, payload_json, published_at, updated_at) VALUES (?, 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, 'test-model', 'hash-1', ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind("model-a-projection")
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind("model-a-work")
        .bind("model-a-work")
        .bind(r#"{"title_zh":"保留标题","body_md":"保留摘要"}"#)
        .execute(&pool)
        .await
        .unwrap();

        let mut tx = pool.begin().await.unwrap();
        let now = Utc::now().to_rfc3339();
        let identity_id =
            content_identity_upgrade::ensure_identity_for_work(&mut tx, "model-a-work", &now)
                .await
                .unwrap();
        content_identity_upgrade::ensure_current_projection_for_key(&mut tx, &identity_id, &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let state = global_state(pool);
        let (status, payload) = read_global_resource(
            &state,
            "release",
            "release-1",
            "translation",
            "summary",
            "hash-1",
        )
        .await
        .unwrap()
        .expect("ready projection should survive a model-profile change");
        assert_eq!(status, "ready");
        assert_eq!(payload["title_zh"], "保留标题");
        assert_eq!(payload["body_md"], "保留摘要");
    }

    #[tokio::test]
    async fn submission_repairs_historical_modes_without_changing_admission_status() {
        for mode in ["legacy", "rollback_freeze"] {
            let pool = global_pool().await;
            sqlx::query("UPDATE content_processing_control SET mode = ? WHERE id = 1")
                .bind(mode)
                .execute(&pool)
                .await
                .unwrap();
            let state = global_state(pool.clone());
            let item = translations::TranslationRequestItemInput {
                producer_ref: "feed.auto_translate:release:repair-1".to_owned(),
                kind: "release_summary".to_owned(),
                variant: "summary".to_owned(),
                entity_id: "repair-1".to_owned(),
                target_lang: "zh-CN".to_owned(),
                max_wait_ms: 0,
                source_blocks: vec![translations::TranslationSourceBlock {
                    slot: "title".to_owned(),
                    text: "A repairable release title".to_owned(),
                }],
                target_slots: vec!["title_zh".to_owned()],
            };

            let (status, response) = submit_item(&state, "user-1", "async", &item).await.unwrap();
            assert_eq!(status, StatusCode::ACCEPTED, "mode={mode}");
            assert_eq!(response.status, "queued", "mode={mode}");
            assert_eq!(
                sqlx::query_scalar::<_, String>(
                    "SELECT mode FROM content_processing_control WHERE id = 1",
                )
                .fetch_one(&pool)
                .await
                .unwrap(),
                "global",
                "mode={mode}"
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>(
                    "SELECT switch_token FROM content_processing_control WHERE id = 1",
                )
                .fetch_one(&pool)
                .await
                .unwrap(),
                "online-admission-repair",
                "mode={mode}"
            );

            let mut duplicate = item.clone();
            duplicate.producer_ref = "feed.manual:release:repair-1".to_owned();
            let (duplicate_status, duplicate_response) =
                submit_item(&state, "user-1", "async", &duplicate)
                    .await
                    .unwrap();
            assert_eq!(duplicate_status, StatusCode::CONFLICT, "mode={mode}");
            assert_eq!(duplicate_response.work_item_id, response.work_item_id);
            assert_eq!(
                duplicate_response.error.as_ref().unwrap()["code"],
                "content_processing_active",
                "mode={mode}"
            );
        }
    }

    #[tokio::test]
    async fn submission_reuses_a_ready_projection_created_by_another_model() {
        let pool = global_pool().await;
        let item = translations::TranslationRequestItemInput {
            producer_ref: "feed.auto_translate:release:release-1".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "A release title".to_owned(),
            }],
            target_slots: vec!["title_zh".to_owned()],
        };
        let hash = source_hash(&item).unwrap();
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES ('old-model-work', 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, ?, 'retired-model', '{}', 'historical-config', 'ready', 0, 0, 1, 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind(&hash)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, active_work_item_id, payload_json, published_at, updated_at) VALUES ('old-model-projection', 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, 'retired-model', ?, 'old-model-work', 'old-model-work', '{\"title_zh\":\"保留译文\",\"body_md\":\"保留正文\"}', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
        let state = global_state(pool.clone());

        let (status, response) = submit_item(&state, "user-1", "async", &item).await.unwrap();

        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(response.work_item_id, "old-model-work");
        assert_eq!(response.status, "ready");
        assert_eq!(response.result["title_zh"], "保留译文");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_work_items")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_attempt_events")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn older_source_cannot_displace_newer_source() {
        let pool = global_pool().await;
        let make_item = |producer_ref: &str, revision: &str, title: &str| {
            translations::TranslationRequestItemInput {
                producer_ref: producer_ref.to_owned(),
                kind: "release_summary".to_owned(),
                variant: "summary".to_owned(),
                entity_id: "ordered-release".to_owned(),
                target_lang: "zh-CN".to_owned(),
                max_wait_ms: 0,
                source_blocks: vec![
                    translations::TranslationSourceBlock {
                        slot: "source_observed_at".to_owned(),
                        text: revision.to_owned(),
                    },
                    translations::TranslationSourceBlock {
                        slot: "title".to_owned(),
                        text: title.to_owned(),
                    },
                ],
                target_slots: vec!["title_zh".to_owned()],
            }
        };
        let newer = make_item("feed.newer", "2026-01-02T00:00:00Z", "New title");
        let older = make_item("feed.older", "2026-01-01T00:00:00Z", "Old title");
        let state = global_state(pool.clone());
        let (newer_status, newer_response) = submit_item(&state, "user-1", "async", &newer)
            .await
            .unwrap();
        assert_eq!(newer_status, StatusCode::ACCEPTED);
        let (older_status, older_response) = submit_item(&state, "user-1", "async", &older)
            .await
            .unwrap();

        assert_eq!(older_status, StatusCode::CONFLICT);
        assert_eq!(older_response.work_item_id, newer_response.work_item_id);
        assert_eq!(older_response.status, "queued");
        assert_eq!(
            older_response.error.as_ref().unwrap()["code"],
            "content_processing_superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE source_hash = ?",
            )
            .bind(source_hash(&older).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events e JOIN content_work_items w ON w.id = e.work_item_id WHERE w.source_hash = ? AND e.event_type = 'attempt_queued'",
            )
            .bind(source_hash(&older).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_admission_events e JOIN content_work_items w ON w.id = e.work_item_id WHERE w.source_hash = ? AND e.event_type = 'admission_rejected_superseded'",
            )
            .bind(source_hash(&older).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );

        let (repeated_status, repeated_response) = submit_item(&state, "user-1", "async", &older)
            .await
            .unwrap();
        assert_eq!(repeated_status, StatusCode::CONFLICT);
        assert_eq!(repeated_response.work_item_id, newer_response.work_item_id);
        assert_eq!(
            repeated_response.error.as_ref().unwrap()["code"],
            "content_processing_superseded"
        );
    }

    #[tokio::test]
    async fn submission_does_not_requeue_superseded_work() {
        let pool = global_pool().await;
        let old_item = translations::TranslationRequestItemInput {
            producer_ref: "sync.global.release:release-1:summary".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![
                translations::TranslationSourceBlock {
                    slot: "source_observed_at".to_owned(),
                    text: "2026-01-01T00:00:00Z".to_owned(),
                },
                translations::TranslationSourceBlock {
                    slot: "title".to_owned(),
                    text: "Old title".to_owned(),
                },
            ],
            target_slots: vec!["title_zh".to_owned()],
        };
        let mut new_item = old_item.clone();
        new_item.source_blocks[1].text = "New title".to_owned();
        new_item.source_blocks[0].text = "2026-01-02T00:00:00Z".to_owned();
        let old_snapshot = serde_json::to_string(&json!({
            "source_blocks": old_item.source_blocks,
            "target_slots": old_item.target_slots,
        }))
        .unwrap();
        let new_snapshot = serde_json::to_string(&json!({
            "source_blocks": new_item.source_blocks,
            "target_slots": new_item.target_slots,
        }))
        .unwrap();
        let old_hash = source_hash(&old_item).unwrap();
        let new_hash = source_hash(&new_item).unwrap();
        for (id, hash, snapshot, status, retry_expires_at, created_at) in [
            (
                "superseded-old",
                old_hash.as_str(),
                old_snapshot.as_str(),
                "superseded",
                Some("2026-01-03T00:00:00Z"),
                "2026-01-01T00:00:00Z",
            ),
            (
                "superseded-new",
                new_hash.as_str(),
                new_snapshot.as_str(),
                "queued",
                None,
                "2026-01-02T00:00:00Z",
            ),
        ] {
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, retry_expires_at, created_at, updated_at) VALUES (?, 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'config-1', ?, 0, 0, 1, 0, ?, ?, ?)",
            )
            .bind(id)
            .bind(hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(snapshot)
            .bind(status)
            .bind(retry_expires_at)
            .bind(created_at)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut tx = pool.begin().await.unwrap();
        content_identity_upgrade::ensure_identity_for_work(
            &mut tx,
            "superseded-old",
            "2026-01-02T00:00:00Z",
        )
        .await
        .unwrap();
        content_identity_upgrade::ensure_identity_for_work(
            &mut tx,
            "superseded-new",
            "2026-01-02T00:00:00Z",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let state = global_state(pool.clone());
        let (status, response) = submit_item(&state, "user-1", "async", &old_item)
            .await
            .unwrap();

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(response.work_item_id, "superseded-new");
        assert_eq!(response.status, "queued");
        assert_eq!(
            response.error.as_ref().unwrap()["code"],
            "content_processing_superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'superseded-old' AND event_type = 'attempt_queued'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT retry_expires_at FROM content_work_items WHERE id = 'superseded-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "2026-01-03T00:00:00Z"
        );
    }

    #[tokio::test]
    async fn execute_checks_supersession_before_provider_call() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "stale-execution-old", &["title_zh"]).await;
        sqlx::query(
            "UPDATE content_work_items SET source_snapshot_json = ?, created_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(
            json!({
                "source_blocks": [
                    {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                    {"slot": "source_revision_tiebreak", "text": "https://example.test/releases/12345\nv1\nv1\n"},
                    {"slot": "title", "text": "Old title"}
                ],
                "target_slots": ["title_zh"]
            })
            .to_string(),
        )
        .bind("2026-01-01T00:00:00Z")
        .bind("2026-01-01T00:00:00Z")
        .bind("stale-execution-old")
        .execute(&pool)
        .await
        .unwrap();
        let (base_url, requested_tokens, _) = spawn_sequenced_test_ai_server(vec![(
            r#"{"title_zh":"should not be called"}"#,
            "stop",
        )])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .unwrap()
            .config
            .ai
            .as_mut()
            .unwrap()
            .base_url = base_url;

        let work = claim_next(&state, 1).await.unwrap().unwrap();
        assert_eq!(work.id, "stale-execution-old");
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, supersedes_work_item_id, created_at, updated_at) VALUES ('stale-execution-new', 'release', '12345', 'translation', 'summary', 'zh-CN', 'new-source-hash', ?, 'test-model', ?, 'test-fingerprint', 'queued', 0, 0, 1, 0, 'stale-execution-old', ?, ?)",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(
            json!({
                "source_blocks": [{"slot": "source_observed_at", "text": "2026-01-02T00:00:00Z"}, {"slot": "title", "text": "New title"}],
                "target_slots": ["title_zh"]
            })
            .to_string(),
        )
        .bind("2026-01-02T00:00:00Z")
        .bind("2026-01-02T00:00:00Z")
        .execute(&pool)
        .await
        .unwrap();
        let attempt_no = work.attempt_count;
        execute(&state, work).await.unwrap();

        assert!(requested_tokens.lock().unwrap().is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'stale-execution-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_attempt_events WHERE work_item_id = 'stale-execution-old' AND attempt_no = ? AND event_type = 'attempt_completed'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_provider_admissions WHERE work_item_id = 'stale-execution-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn legacy_snapshot_is_superseded_before_provider_call() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "legacy-source-work", &["title_zh"]).await;
        sqlx::query("UPDATE content_work_items SET source_snapshot_json = ? WHERE id = ?")
            .bind(
                json!({
                    "source_blocks": [{"slot": "title", "text": "Legacy title"}],
                    "target_slots": ["title_zh"]
                })
                .to_string(),
            )
            .bind("legacy-source-work")
            .execute(&pool)
            .await
            .unwrap();
        let (base_url, requested_tokens, _) = spawn_sequenced_test_ai_server(vec![(
            r#"{"title_zh":"should not be called"}"#,
            "stop",
        )])
        .await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .unwrap()
            .config
            .ai
            .as_mut()
            .unwrap()
            .base_url = base_url;

        let work = claim_next(&state, 1).await.unwrap().unwrap();
        execute(&state, work).await.unwrap();

        assert!(requested_tokens.lock().unwrap().is_empty());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'legacy-source-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_provider_admissions WHERE work_item_id = 'legacy-source-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn retry_of_superseded_work_points_to_current_work() {
        let pool = global_pool().await;
        for (id, hash, revision, status) in [
            (
                "retry-superseded-old",
                "retry-old-hash",
                "2026-01-01T00:00:00Z",
                "superseded",
            ),
            (
                "retry-superseded-new",
                "retry-new-hash",
                "2026-01-02T00:00:00Z",
                "queued",
            ),
        ] {
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, retry_after_at, retry_expires_at, created_at, updated_at) VALUES (?, 'release', 'retry-release', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, ?, ?, 0, 0, 1, 0, '2099-01-01T00:00:00Z', '2099-01-02T00:00:00Z', ?, ?)",
            )
            .bind(id)
            .bind(hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(
                json!({
                    "source_blocks": [{"slot": "source_observed_at", "text": revision}, {"slot": "title", "text": id}],
                    "target_slots": ["title_zh"]
                })
                .to_string(),
            )
            .bind("test-fingerprint")
            .bind(status)
            .bind(revision)
            .bind(revision)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut tx = pool.begin().await.unwrap();
        content_identity_upgrade::ensure_identity_for_work(
            &mut tx,
            "retry-superseded-old",
            "2026-01-02T00:00:00Z",
        )
        .await
        .unwrap();
        content_identity_upgrade::ensure_identity_for_work(
            &mut tx,
            "retry-superseded-new",
            "2026-01-02T00:00:00Z",
        )
        .await
        .unwrap();
        insert_request_link(
            &mut tx,
            "retry-superseded-request",
            "retry-superseded-old",
            "user-1",
            "async",
            "global.release.summary",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let state = global_state(pool.clone());
        let (status, response) = retry_request(&state, "user-1", "retry-superseded-request")
            .await
            .unwrap();

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(response["error"]["code"], "content_processing_superseded");
        assert_eq!(
            response["error"]["superseded_work_item_id"],
            "retry-superseded-old"
        );
        assert_eq!(
            response["error"]["current_work_item_id"],
            "retry-superseded-new"
        );
        assert_eq!(response["work_item_id"], "retry-superseded-new");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'retry-superseded-old' AND event_type = 'attempt_queued'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_admission_events WHERE work_item_id = 'retry-superseded-old' AND event_type = 'admission_rejected_superseded' AND replaced_by_work_item_id = 'retry-superseded-new'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn admitted_call_finishes_without_publishing_superseded_output() {
        let pool = global_execution_pool().await;
        seed_executable_work(&pool, "admitted-race-old", &["title_zh"]).await;
        sqlx::query(
            "UPDATE repo_releases SET updated_at = '2026-01-01T00:00:00Z' WHERE release_id = 12345",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE content_work_items SET source_snapshot_json = ?, created_at = ?, updated_at = ? WHERE id = ?",
        )
        .bind(
            json!({
                "source_blocks": [
                    {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                    {"slot": "source_revision_tiebreak", "text": "https://example.test/releases/12345\nv1\nv1\n"},
                    {"slot": "title", "text": "Old title"}
                ],
                "target_slots": ["title_zh"]
            })
            .to_string(),
        )
        .bind("2026-01-01T00:00:00Z")
        .bind("2026-01-01T00:00:00Z")
        .bind("admitted-race-old")
        .execute(&pool)
        .await
        .unwrap();
        let request_seen = Arc::new(Notify::new());
        let server_request_seen = request_seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(_request): Json<Value>| {
                let request_seen = server_request_seen.clone();
                async move {
                    request_seen.notify_one();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "admitted-race-provider-call",
                            "choices": [{
                                "message": {"content": "{\"title_zh\":\"old result\"}"},
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                        })),
                    )
                }
            }),
        );
        let base_url = spawn_test_ai_server(app).await;
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .unwrap()
            .config
            .ai
            .as_mut()
            .unwrap()
            .base_url = base_url;
        let work = claim_next(&state, 1).await.unwrap().unwrap();
        let attempt_no = work.attempt_count;
        let execution = tokio::spawn({
            let state = state.clone();
            async move { execute(&state, work).await }
        });
        request_seen.notified().await;
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, supersedes_work_item_id, created_at, updated_at) VALUES ('admitted-race-new', 'release', '12345', 'translation', 'summary', 'zh-CN', 'admitted-new-hash', ?, 'test-model', ?, 'test-fingerprint', 'queued', 0, 0, 1, 0, 'admitted-race-old', ?, ?)",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(
            json!({
                "source_blocks": [{"slot": "source_observed_at", "text": "2026-01-02T00:00:00Z"}, {"slot": "title", "text": "New title"}],
                "target_slots": ["title_zh"]
            })
            .to_string(),
        )
        .bind("2026-01-02T00:00:00Z")
        .bind("2026-01-02T00:00:00Z")
        .execute(&pool)
        .await
        .unwrap();
        execution.await.unwrap().unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'admitted-race-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_provider_admissions WHERE work_item_id = 'admitted-race-old' AND call_ordinal = 0",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_llm_calls c JOIN content_attempt_events e ON e.id = c.attempt_event_id WHERE e.work_item_id = 'admitted-race-old' AND e.attempt_no = ?",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_result_projections WHERE work_item_id = 'admitted-race-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT retry_eligible FROM content_attempt_events WHERE work_item_id = 'admitted-race-old' AND attempt_no = ? AND event_type = 'attempt_completed'",
            )
            .bind(attempt_no)
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn startup_reconciliation_is_idempotent_and_provider_free() {
        let pool = global_pool().await;
        for (id, hash, revision, status, created_at) in [
            (
                "startup-old",
                "startup-old-hash",
                "2026-01-01T00:00:00Z",
                "queued",
                "2026-01-01T00:00:00Z",
            ),
            (
                "startup-new",
                "startup-new-hash",
                "2026-01-02T00:00:00Z",
                "ready",
                "2026-01-02T00:00:00Z",
            ),
        ] {
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', 'startup-release', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', ?, 0, 0, 1, 0, ?, ?)",
            )
            .bind(id)
            .bind(hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(json!({
                "source_blocks": [{"slot": "source_observed_at", "text": revision}, {"slot": "title", "text": id}],
                "target_slots": ["title_zh"]
            }).to_string())
            .bind(status)
            .bind(created_at)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = global_state(pool.clone());
        assert_eq!(run_supersession_batch(&state).await.unwrap(), 1);
        assert_eq!(run_supersession_batch(&state).await.unwrap(), 0);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'startup-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_admission_events WHERE work_item_id = 'startup-old' AND event_type = 'reconciliation_superseded'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn supersession_scan_skips_unique_ready_items() {
        let pool = global_pool().await;
        for index in 0..5_185 {
            let id = format!("unique-ready-{index}");
            let resource_id = format!("unique-release-{index}");
            let source_hash = format!("unique-hash-{index}");
            let snapshot = json!({
                "source_blocks": [{
                    "slot": "source_observed_at",
                    "text": format!("2026-01-01T00:{index:02}:00Z")
                }],
                "target_slots": ["title_zh"]
            });
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', ?, 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', 'ready', 0, 0, 1, 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(id)
            .bind(resource_id)
            .bind(source_hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(snapshot.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }

        let state = global_state(pool.clone());
        assert_eq!(run_supersession_batch(&state).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn supersession_writer_batch_is_bounded_and_advances_cursor() {
        let pool = global_pool().await;
        for index in 0..150 {
            let resource_id = format!("bounded-release-{index:04}");
            for (suffix, revision) in [("old", "0"), ("new", "1")] {
                let id = format!("bounded-{index:04}-{suffix}");
                let snapshot = json!({
                    "source_blocks": [
                        {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                        {"slot": "source_revision_tiebreak", "text": revision}
                    ],
                    "target_slots": ["title_zh"]
                });
                sqlx::query(
                    "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', ?, 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', 'ready', 0, 0, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                )
                .bind(id)
                .bind(resource_id.clone())
                .bind(format!("bounded-hash-{index}-{suffix}"))
                .bind(GLOBAL_PROTOCOL_VERSION)
                .bind(snapshot.to_string())
                .execute(&pool)
                .await
                .unwrap();
            }
        }

        let state = global_state(pool.clone());
        let first_changed = run_supersession_batch(&state).await.unwrap();
        assert!(
            first_changed > 0 && first_changed <= GLOBAL_SUPERSESSION_BATCH_SIZE as u64,
            "first supersession write must stay within the batch limit: {first_changed}"
        );
        let first_superseded = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM content_work_items WHERE status = 'superseded'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(first_superseded, first_changed as i64);

        let second_changed = run_supersession_batch(&state).await.unwrap();
        assert!(
            second_changed > 0,
            "the shared cursor must allow the next batch to make progress"
        );
    }

    #[tokio::test]
    async fn supersession_batch_coalesces_while_another_scan_is_in_flight() {
        let pool = global_pool().await;
        for (id, revision, status) in [
            ("coalesced-old", "0", "ready"),
            ("coalesced-new", "1", "ready"),
        ] {
            let snapshot = json!({
                "source_blocks": [
                    {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                    {"slot": "source_revision_tiebreak", "text": revision}
                ],
                "target_slots": ["title_zh"]
            });
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', 'coalesced-release', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', ?, 0, 0, 1, 0, ?, ?)",
            )
            .bind(id)
            .bind(format!("{id}-hash"))
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(snapshot.to_string())
            .bind(status)
            .bind(format!("2026-01-01T00:00:0{revision}Z"))
            .bind(format!("2026-01-01T00:00:0{revision}Z"))
            .execute(&pool)
            .await
            .unwrap();
        }

        let state = global_state(pool.clone());
        let guard = state
            .sqlite_writer
            .try_begin_background_lane(GLOBAL_SUPERSESSION_LANE)
            .expect("the first supersession scan should acquire its in-flight guard");
        assert_eq!(run_supersession_batch(&state).await.unwrap(), 0);
        drop(guard);

        assert_eq!(run_supersession_batch(&state).await.unwrap(), 1);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'coalesced-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
    }

    #[tokio::test]
    async fn supersession_reads_large_resource_history_in_bounded_pages() {
        let pool = global_pool().await;
        let row_count = GLOBAL_SUPERSESSION_READ_PAGE_SIZE * 3 + 17;
        let newest_source_index = GLOBAL_SUPERSESSION_READ_PAGE_SIZE + 7;
        let mut tx = pool.begin().await.unwrap();
        for index in 0..row_count {
            // The newest source occurs in the middle of the history, not at the
            // largest created_at/id, so stopping at one page or taking its tail is wrong.
            let revision = if index == newest_source_index {
                100_000
            } else {
                index
            };
            let snapshot = json!({
                "source_blocks": [
                    {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                    {"slot": "source_revision_tiebreak", "text": revision.to_string()}
                ],
                "target_slots": ["title_zh"]
            });
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', 'large-history-release', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', ?, 0, 0, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(format!("history-{index:05}"))
            .bind(format!("history-hash-{index}"))
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(snapshot.to_string())
            .bind(if index == 0 { "queued" } else { "not_applicable" })
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();

        let batch = load_supersession_batch(&pool, None).await.unwrap();
        assert_eq!(batch.selected, 1);
        assert_eq!(batch.read_rows, row_count);
        assert_eq!(batch.read_pages, 4);
        assert_eq!(batch.largest_read_page, GLOBAL_SUPERSESSION_READ_PAGE_SIZE);
        assert_eq!(batch.changes.len(), 1);
        assert_eq!(batch.changes[0].work_item_id, "history-00000");
        assert_eq!(
            batch.changes[0].replacement_work_item_id,
            format!("history-{newest_source_index:05}")
        );
        let state = global_state(pool);
        assert_eq!(
            apply_supersession_batch(&state, &batch.changes)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn supersession_scan_uses_resource_scope_index() {
        let pool = global_pool().await;
        for (query, expected_indexes) in [
            (
                "EXPLAIN QUERY PLAN SELECT candidate.id FROM content_work_items AS candidate INDEXED BY idx_content_work_items_supersession_cursor WHERE candidate.status IN ('queued', 'failed', 'deferred_provider', 'blocked_config', 'ready') AND EXISTS (SELECT 1 FROM content_work_items AS active INDEXED BY idx_content_work_items_supersession_history WHERE active.id <> candidate.id AND active.status NOT IN ('cancelled', 'superseded') AND active.canonical_resource_type = candidate.canonical_resource_type AND active.canonical_resource_id = candidate.canonical_resource_id AND active.pipeline = candidate.pipeline AND active.variant = candidate.variant AND active.target_lang = candidate.target_lang AND active.protocol_version = candidate.protocol_version) AND (candidate.created_at, candidate.id) > ('2026-01-01T00:00:00Z', 'cursor-id') ORDER BY candidate.created_at ASC, candidate.id ASC LIMIT 100",
                &[
                    "idx_content_work_items_supersession_cursor",
                    "idx_content_work_items_supersession_history",
                ][..],
            ),
            (
                "EXPLAIN QUERY PLAN SELECT work.id FROM content_work_items AS work WHERE work.status NOT IN ('cancelled', 'superseded') AND (work.canonical_resource_type, work.canonical_resource_id, work.pipeline, work.variant, work.target_lang, work.protocol_version) IN (VALUES ('release', 'release-1', 'translation', 'summary', 'zh-CN', 'content-processing.v1'))",
                &["idx_content_work_items_resource_scope_status"][..],
            ),
        ] {
            let plan = sqlx::query(query)
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.get::<String, _>("detail"))
                .collect::<Vec<_>>();

            for expected_index in expected_indexes {
                assert!(
                    plan.iter().any(|detail| detail.contains(expected_index)),
                    "supersession query must use {expected_index}: {plan:?}"
                );
            }
        }

        let history_plan = sqlx::query(
            "EXPLAIN QUERY PLAN SELECT work.id FROM content_work_items AS work INDEXED BY idx_content_work_items_supersession_history WHERE work.status NOT IN ('cancelled', 'superseded') AND work.canonical_resource_type = ? AND work.canonical_resource_id = ? AND work.pipeline = ? AND work.variant = ? AND work.target_lang = ? AND work.protocol_version = ? AND (work.created_at, work.id) > (?, ?) ORDER BY work.created_at ASC, work.id ASC LIMIT ?",
        )
        .bind("release")
        .bind("release-1")
        .bind("translation")
        .bind("summary")
        .bind("zh-CN")
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind("2026-01-01T00:00:00Z")
        .bind("cursor-id")
        .bind(GLOBAL_SUPERSESSION_READ_PAGE_SIZE as i64)
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>();
        assert!(
            history_plan.iter().any(|detail| detail
                .contains("SEARCH work USING INDEX idx_content_work_items_supersession_history")
                && detail.contains("(created_at,id)>(?,?)")),
            "resource history pages must seek through the full keyset: {history_plan:?}"
        );
        assert!(
            !history_plan
                .iter()
                .any(|detail| detail.contains("TEMP B-TREE")),
            "resource history pages must not sort the full history: {history_plan:?}"
        );

        let bound_plan = sqlx::query(
            "EXPLAIN QUERY PLAN SELECT candidate.id FROM content_work_items AS candidate INDEXED BY idx_content_work_items_supersession_cursor WHERE candidate.status IN ('queued', 'failed', 'deferred_provider', 'blocked_config', 'ready') AND (candidate.created_at, candidate.id) > (?, ?) ORDER BY candidate.created_at ASC, candidate.id ASC LIMIT 100",
        )
        .bind("2026-01-01T00:00:00Z")
        .bind("cursor-id")
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>();
        assert!(
            bound_plan.iter().any(|detail| {
                detail.contains(
                    "SEARCH candidate USING INDEX idx_content_work_items_supersession_cursor",
                )
            }),
            "bound supersession cursor must use an index range: {bound_plan:?}"
        );
    }

    #[tokio::test]
    async fn submission_uses_persisted_routes_when_the_local_scheduler_is_stale() {
        let pool = global_pool().await;
        sqlx::query(
            "CREATE TABLE admin_runtime_settings (id INTEGER PRIMARY KEY, llm_models_json TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO admin_runtime_settings (id, llm_models_json) VALUES (1, '[\"persisted-route\"]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .model
            .clear();
        let item = translations::TranslationRequestItemInput {
            producer_ref: "feed.auto_translate:release:release-1".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "A release title".to_owned(),
            }],
            target_slots: vec!["title_zh".to_owned()],
        };

        let (http_status, response) = submit_item(&state, "user-1", "async", &item).await.unwrap();
        let (stored_status, model_profile): (String, String) =
            sqlx::query_as("SELECT status, model_profile FROM content_work_items WHERE id = ?")
                .bind(&response.work_item_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(http_status, StatusCode::ACCEPTED);
        assert_eq!(response.status, "queued");
        assert_eq!(stored_status, "queued");
        assert_eq!(model_profile, "persisted-route");
    }

    #[tokio::test]
    async fn runtime_configuration_reload_requeues_blocked_identity_once() {
        let pool = global_pool().await;
        insert_test_work(&pool, "blocked-work", "blocked_config", 1, None).await;
        let mut state = global_state(pool.clone());
        let valid_ai = state.config.ai.clone().unwrap();
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai = None;
        let now = Utc::now().to_rfc3339();
        let mut tx = pool.begin().await.unwrap();
        content_identity_upgrade::ensure_identity_for_work(&mut tx, "blocked-work", &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        on_runtime_configuration_reload(&state).await.unwrap();

        let status: String =
            sqlx::query_scalar("SELECT status FROM content_work_items WHERE id = 'blocked-work'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "blocked_config");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'blocked-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai = Some(valid_ai);
        on_runtime_configuration_reload(&state).await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM content_work_items WHERE id = 'blocked-work'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "queued");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'blocked-work' AND event_type = 'attempt_queued' AND trigger = 'automatic_recovery'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'blocked-work' AND event_type = 'attempt_started'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        on_runtime_configuration_reload(&state).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'blocked-work' AND event_type = 'attempt_queued' AND trigger = 'automatic_recovery'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn runtime_configuration_reload_revalidates_persisted_routes_before_requeue() {
        let pool = global_pool().await;
        sqlx::query(
            "CREATE TABLE admin_runtime_settings (id INTEGER PRIMARY KEY, llm_models_json TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO admin_runtime_settings (id, llm_models_json) VALUES (1, '[]')")
            .execute(&pool)
            .await
            .unwrap();
        insert_test_work(&pool, "blocked-work", "blocked_config", 1, None).await;
        let now = Utc::now().to_rfc3339();
        let mut tx = pool.begin().await.unwrap();
        content_identity_upgrade::ensure_identity_for_work(&mut tx, "blocked-work", &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut state = global_state(pool.clone());
        Arc::get_mut(&mut state)
            .expect("state has a single owner")
            .config
            .ai
            .as_mut()
            .expect("AI configuration")
            .model
            .clear();
        assert!(
            crate::admin_runtime::default_llm_models(&state.config).is_empty(),
            "test requires no legacy environment model override"
        );
        state
            .llm_scheduler
            .set_model_routing(vec!["stale-route".to_owned()])
            .await;
        assert!(has_valid_runtime_configuration(&state).await);

        on_runtime_configuration_reload(&state).await.unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'blocked-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "blocked_config"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'blocked-work' AND event_type = 'attempt_queued' AND trigger = 'automatic_recovery'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn claim_snapshots_the_persisted_route_before_the_claim_transaction() {
        let pool = global_pool().await;
        sqlx::query(
            "CREATE TABLE admin_runtime_settings (id INTEGER PRIMARY KEY, llm_models_json TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO admin_runtime_settings (id, llm_models_json) VALUES (1, '[\"current-route\"]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        insert_test_work(&pool, "route-work", "queued", 0, None).await;
        sqlx::query(
            "UPDATE content_work_items SET created_at = '2000-01-01T00:00:00Z' WHERE id = 'route-work'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let state = global_state(pool.clone());

        let claimed = claim_next(&state, 1).await.unwrap().unwrap();

        assert_eq!(
            claimed.attempt_route_snapshot_json.as_deref(),
            Some("[\"current-route\"]")
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT route_snapshot_json FROM content_attempt_events WHERE work_item_id = 'route-work' AND attempt_no = 1 AND event_type = 'attempt_started'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            r#"["current-route"]"#
        );
    }

    #[tokio::test]
    async fn claim_does_not_cross_a_content_mode_freeze() {
        let pool = global_pool().await;
        insert_test_work(&pool, "frozen-work", "queued", 0, None).await;
        sqlx::query("UPDATE content_processing_control SET mode = 'rollback_freeze' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        let state = global_state(pool.clone());

        assert!(claim_next(&state, 1).await.unwrap().is_none());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'frozen-work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "queued"
        );
        assert_eq!(
            current_mode(&pool).await.unwrap(),
            ContentProcessingMode::RollbackFreeze
        );
    }

    #[tokio::test]
    async fn superseded_claim_progress_does_not_start_empty_queue_backoff() {
        let pool = global_pool().await;
        insert_test_work(&pool, "superseded-claim-old", "queued", 0, None).await;
        sqlx::query(
            "UPDATE content_work_items SET source_hash = 'old-hash', source_snapshot_json = '{\"source_blocks\":[{\"slot\":\"source_observed_at\",\"text\":\"2000-01-01T00:00:00Z\"}]}', created_at = '2000-01-01T00:00:00Z', updated_at = '2000-01-01T00:00:00Z' WHERE id = 'superseded-claim-old'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES ('superseded-claim-new', 'release', 'release-1', 'translation', 'summary', 'zh-CN', 'new-hash', ?, 'test-model', '{\"source_blocks\":[{\"slot\":\"source_observed_at\",\"text\":\"2000-01-02T00:00:00Z\"}]}', 'config-1', 'queued', 0, 0, 1, 0, '2000-01-02T00:00:00Z', '2000-01-02T00:00:00Z')",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .execute(&pool)
        .await
        .unwrap();
        let state = global_state(pool.clone());
        let admission = ClaimAdmission::new();

        assert!(
            claim_next_with_admission(&state, 1, &admission)
                .await
                .unwrap()
                .is_none()
        );
        let claimed = claim_next_with_admission(&state, 1, &admission)
            .await
            .unwrap()
            .expect("the newer work item should be claimable immediately");
        assert_eq!(claimed.id, "superseded-claim-new");
        assert_eq!(admission.retry_after(Duration::ZERO), Duration::ZERO);
    }

    #[tokio::test]
    async fn foreground_submit_is_not_blocked_by_claim_settings_wait() {
        let _test_claim_guard = CONTENT_CLAIM_TEST_SERIALIZER.lock().await;
        let pool = global_pool().await;
        let state = global_state(pool);
        let settings_guard = crate::admin_runtime::runtime_settings_update_lock()
            .lock()
            .await;
        let preparing = Arc::new(Notify::new());
        let preparing_signal = preparing.clone();
        let claim_state = state.clone();
        let claim = tokio::spawn(async move {
            claim_next_admitted_with_hook(&claim_state, 1, move || {
                preparing_signal.notify_one();
            })
            .await
        });
        preparing.notified().await;

        let item = translations::TranslationRequestItemInput {
            producer_ref: "feed.auto_translate:release:lock-order-1".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "lock-order-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "Foreground submission remains available".to_owned(),
            }],
            target_slots: vec!["title_zh".to_owned()],
        };
        let (status, response) = tokio::time::timeout(
            StdDuration::from_secs(1),
            submit_item(&state, "user-1", "async", &item),
        )
        .await
        .expect("foreground submission must not wait for the claim settings lock")
        .unwrap();

        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(response.status, "queued");
        drop(settings_guard);
        assert!(claim.await.unwrap().unwrap().is_none());
    }

    #[tokio::test]
    async fn claim_rechecks_freeze_in_transaction_without_repairing_mode() {
        let _test_claim_guard = CONTENT_CLAIM_TEST_SERIALIZER.lock().await;
        let pool = global_pool().await;
        insert_test_work(&pool, "freeze-during-claim", "queued", 0, None).await;
        let state = global_state(pool.clone());
        let settings_guard = crate::admin_runtime::runtime_settings_update_lock()
            .lock()
            .await;
        let preparing = Arc::new(Notify::new());
        let preparing_signal = preparing.clone();
        let claim_state = state.clone();
        let claim = tokio::spawn(async move {
            claim_next_admitted_with_hook(&claim_state, 1, move || {
                preparing_signal.notify_one();
            })
            .await
        });
        preparing.notified().await;

        sqlx::query("UPDATE content_processing_control SET mode = 'rollback_freeze' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        drop(settings_guard);

        assert!(claim.await.unwrap().unwrap().is_none());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT mode FROM content_processing_control WHERE id = 1",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "rollback_freeze"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'freeze-during-claim'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "queued"
        );
    }

    #[tokio::test]
    async fn retained_projection_survives_chained_source_refreshes() {
        let pool = global_pool().await;
        insert_test_work(&pool, "refresh-w1", "ready", 0, None).await;
        for (id, hash, supersedes, status) in [
            ("refresh-w2", "hash-2", Some("refresh-w1"), "queued"),
            ("refresh-w3", "hash-3", Some("refresh-w2"), "queued"),
        ] {
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, supersedes_work_item_id, attempt_count, created_at, updated_at) VALUES (?, 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', '{}', 'config-1', ?, 0, 0, 1, ?, 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(id)
            .bind(hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(status)
            .bind(supersedes)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, protocol_version, model_profile, source_hash, work_item_id, active_work_item_id, payload_json, published_at, updated_at) VALUES (?, 'release', 'release-1', 'translation', 'summary', 'zh-CN', ?, 'test-model', 'hash-1', ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind("refresh-projection")
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind("refresh-w1")
        .bind("refresh-w3")
        .bind(r#"{"title_zh":"连续刷新仍可见","body_md":"保留旧摘要"}"#)
        .execute(&pool)
        .await
        .unwrap();

        let mut tx = pool.begin().await.unwrap();
        let now = Utc::now().to_rfc3339();
        let identity_id =
            content_identity_upgrade::ensure_identity_for_work(&mut tx, "refresh-w1", &now)
                .await
                .unwrap();
        content_identity_upgrade::ensure_identity_for_work(&mut tx, "refresh-w2", &now)
            .await
            .unwrap();
        content_identity_upgrade::ensure_identity_for_work(&mut tx, "refresh-w3", &now)
            .await
            .unwrap();
        content_identity_upgrade::ensure_current_projection_for_key(&mut tx, &identity_id, &now)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let state = global_state(pool);
        let (status, payload) = read_global_resource(
            &state,
            "release",
            "release-1",
            "translation",
            "summary",
            "hash-3",
        )
        .await
        .unwrap()
        .expect("retained projection should survive chained refreshes");
        assert_eq!(status, "queued");
        assert_eq!(payload["title_zh"], "连续刷新仍可见");
        assert_eq!(payload["body_md"], "保留旧摘要");
    }

    #[test]
    fn transition_error_maps_to_pollable_service_unavailable() {
        let error = api_error_from_anyhow(transition_error(ContentProcessingMode::RollbackFreeze));
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.code(), "content_processing_transition");
    }

    #[tokio::test]
    async fn manual_retry_reuses_next_attempt_and_claims_it_once() {
        let pool = global_pool().await;
        insert_test_work(&pool, "work-1", "failed", 1, None).await;
        sqlx::query("INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, created_at) VALUES ('attempt-1', 'work-1', 1, 'initial', 'attempt_completed', 'failed', CURRENT_TIMESTAMP)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO content_request_links (id, request_id, work_item_id, requester_type, requester_id, authorization_snapshot_json, producer_ref, request_source, delivery_mode, created_at, updated_at) VALUES ('link-1', 'request-1', 'work-1', 'user', 'user-1', '{}', 'test', 'api', 'async', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .execute(&pool)
            .await
            .unwrap();
        let state = global_state(pool.clone());

        let (status, body) = retry_request(&state, "user-1", "request-1").await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["status"], "queued");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT attempt_no FROM content_attempt_events WHERE work_item_id = 'work-1' AND event_type = 'attempt_queued'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );

        let claimed = claim_next(&state, 1).await.unwrap().unwrap();
        assert_eq!(claimed.attempt_count, 2);
        let attempt_snapshot: (String, String, String) = sqlx::query_as(
            "SELECT configuration_snapshot_json, route_snapshot_json, configuration_fingerprint FROM content_attempt_events WHERE work_item_id = 'work-1' AND attempt_no = 2 AND event_type = 'attempt_started'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let configuration: Value = serde_json::from_str(&attempt_snapshot.0).unwrap();
        assert_eq!(configuration["base_url_origin"], "https://ai.example.test");
        assert!(configuration.get("base_url").is_none());
        assert!(configuration["api_key_sha256"].is_string());
        assert!(!attempt_snapshot.0.contains("test-api-key"));
        assert_eq!(attempt_snapshot.1, r#"["test-model"]"#);
        assert_eq!(
            claimed.attempt_configuration_fingerprint.as_deref(),
            Some(attempt_snapshot.2.as_str())
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'work-1' AND attempt_no = 2 AND event_type = 'attempt_started'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn automatic_recovery_normalizes_zero_attempts_to_one() {
        let pool = global_pool().await;
        insert_test_work(&pool, "work-2", "failed", 0, Some("2000-01-01T00:00:00Z")).await;
        sqlx::query(
            "UPDATE content_work_items SET created_at = '2000-01-01T00:00:00Z' WHERE id = 'work-2'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let state = global_state(pool.clone());

        recover_due(&state).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT attempt_no FROM content_attempt_events WHERE work_item_id = 'work-2' AND event_type = 'attempt_queued'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        let claimed = claim_next(&state, 1).await.unwrap().unwrap();
        assert_eq!(claimed.attempt_count, 1);
    }

    #[tokio::test]
    async fn global_scheduler_coalesces_recovery_across_workers() {
        let pool = global_pool().await;
        insert_test_work(
            &pool,
            "recovery-work",
            "failed",
            1,
            Some("2000-01-01T00:00:00Z"),
        )
        .await;
        let state = global_state(pool.clone());

        let mut workers = Vec::new();
        for _ in 0..8 {
            let worker_state = state.clone();
            workers.push(tokio::spawn(async move {
                recover_due(worker_state.as_ref()).await
            }));
        }

        for worker in workers {
            worker
                .await
                .expect("scheduler worker should join")
                .expect("scheduler recovery should succeed");
        }

        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'recovery-work' AND event_type = 'attempt_queued'",
            )
            .fetch_one(&pool)
            .await
            .expect("count recovery attempts"),
            1,
            "coalesced recovery should enqueue the due work item once"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'recovery-work'",
            )
            .fetch_one(&pool)
            .await
            .expect("read recovered work status"),
            "queued"
        );

        assert_eq!(
            state
                .sqlite_writer
                .runtime_status()
                .background_lane_admitted,
            2,
            "each worker should not repeat the recovery or supersession pass"
        );
    }

    #[tokio::test]
    async fn recovery_processes_at_most_one_hundred_candidates_per_transaction() {
        let pool = global_pool().await;
        for index in 0..=GLOBAL_RECOVERY_BATCH_SIZE {
            let id = format!("recovery-batch-{index}");
            insert_test_work(&pool, &id, "failed", 1, Some("2000-01-01T00:00:00Z")).await;
            sqlx::query(
                "UPDATE content_work_items SET canonical_resource_id = ?, created_at = '2000-01-01T00:00:00Z', updated_at = '2000-01-01T00:00:00Z' WHERE id = ?",
            )
            .bind(format!("recovery-resource-{index}"))
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = global_state(pool.clone());

        recover_due(&state).await.unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_items WHERE id LIKE 'recovery-batch-%' AND status = 'queued'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            GLOBAL_RECOVERY_BATCH_SIZE as i64,
            "one recovery transaction must process at most the fixed batch size"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_items WHERE id LIKE 'recovery-batch-%' AND status = 'failed'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id LIKE 'recovery-batch-%' AND event_type = 'attempt_queued'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            GLOBAL_RECOVERY_BATCH_SIZE as i64
        );
    }

    #[tokio::test]
    async fn recovery_releases_writer_before_supersession_apply() {
        let pool = global_pool().await;
        insert_test_work(
            &pool,
            "recovery-due",
            "failed",
            1,
            Some("2000-01-01T00:00:00Z"),
        )
        .await;
        for (id, hash, revision) in [
            ("recovery-old", "recovery-old-hash", "2026-01-01T00:00:00Z"),
            ("recovery-new", "recovery-new-hash", "2026-01-02T00:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO content_work_items (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, model_profile, source_snapshot_json, configuration_fingerprint, status, priority, cache_hit, token_estimate, attempt_count, created_at, updated_at) VALUES (?, 'release', 'recovery-release', 'translation', 'summary', 'zh-CN', ?, ?, 'test-model', ?, 'test-fingerprint', 'ready', 0, 0, 1, 0, ?, ?)",
            )
            .bind(id)
            .bind(hash)
            .bind(GLOBAL_PROTOCOL_VERSION)
            .bind(
                json!({
                    "source_blocks": [{"slot": "source_observed_at", "text": revision}],
                    "target_slots": ["title_zh"]
                })
                .to_string(),
            )
            .bind(revision)
            .bind(revision)
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = global_state(pool.clone());

        tokio::time::timeout(StdDuration::from_secs(1), recover_due(&state))
            .await
            .expect("recovery should not wait on its own writer permit")
            .unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_work_items WHERE id = 'recovery-old'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "superseded"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_admission_events WHERE work_item_id = 'recovery-old' AND event_type = 'reconciliation_superseded'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn recovery_candidate_updates_seek_by_primary_key() {
        let pool = global_pool().await;
        let plan = sqlx::query(
            "EXPLAIN QUERY PLAN UPDATE content_batch_items SET result_status = 'failed' WHERE (batch_id, work_item_id) IN (SELECT batch_id, id FROM content_work_items INDEXED BY sqlite_autoindex_content_work_items_1 WHERE id IN ('recovery-plan-a', 'recovery-plan-b') AND status = 'running' AND lease_expires_at IS NOT NULL AND julianday(lease_expires_at) <= julianday('2026-01-01T00:00:00Z'))",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>();
        assert!(
            plan.iter().any(|detail| detail.contains(
                "SEARCH content_work_items USING INDEX sqlite_autoindex_content_work_items_1"
            )),
            "recovery candidate updates must use the work item primary key: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|detail| detail.contains("idx_content_work_items_retry")),
            "recovery candidate updates must not scan the retry index: {plan:?}"
        );
    }

    async fn foreground_session_probe(
        Extension(started): Extension<Arc<Notify>>,
        session: Session,
    ) -> StatusCode {
        session
            .insert(
                "foreground_probe",
                crate::local_id::generate_local_id().to_string(),
            )
            .await
            .expect("write foreground session probe");
        started.notify_one();
        StatusCode::NO_CONTENT
    }

    #[tokio::test(flavor = "current_thread")]
    async fn file_backed_scheduler_pressure_preserves_foreground_session_writes() {
        let log_buffer = SharedLogBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_target(false)
            .with_writer(log_buffer.clone())
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _log_guard = tracing::subscriber::set_default(subscriber);

        let database_path = std::env::temp_dir().join(format!(
            "octo-rill-content-processing-load-{}.db",
            crate::local_id::generate_local_id()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_millis(100));
        let reader_pool = SqlitePoolOptions::new()
            .max_connections(4)
            .after_release(|connection, _metadata| {
                Box::pin(async move {
                    crate::sqlite_write::cleanup_sqlite_pool_connection(connection).await?;
                    Ok(true)
                })
            })
            .connect_with(options.clone())
            .await
            .expect("create file-backed reader pool");
        let writer_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .after_release(|connection, _metadata| {
                Box::pin(async move {
                    crate::sqlite_write::cleanup_sqlite_write_connection(connection).await?;
                    Ok(true)
                })
            })
            .connect_with(options.clone())
            .await
            .expect("create file-backed writer pool");
        crate::database_migrations::run(&reader_pool)
            .await
            .expect("run production migrations");
        sqlx::query("UPDATE content_processing_control SET mode = 'global' WHERE id = 1")
            .execute(&reader_pool)
            .await
            .expect("enable global processing mode");
        sqlx::query("UPDATE content_identity_upgrade_control SET status = 'completed', phase = 'complete' WHERE id = 1")
            .execute(&reader_pool)
            .await
            .expect("complete identity upgrade");

        let sqlite_writer =
            crate::sqlite_write::SqliteWriteCoordinator::with_write_pool(writer_pool.clone());
        let state = global_state_with_writer(reader_pool.clone(), sqlite_writer.clone());
        let session_store = CoordinatedSqliteSessionStore::new(
            tower_sessions_sqlx_store::SqliteStore::new(reader_pool.clone()),
            reader_pool.clone(),
            sqlite_writer.clone(),
        );
        session_store
            .migrate()
            .await
            .expect("migrate production session store");

        let foreground_started = Arc::new(Notify::new());
        let (set_request_id, propagate_request_id) = crate::observability::request_id_layers();
        let app = Router::new()
            .route("/probe", get(foreground_session_probe))
            .layer(
                CoordinatedSessionLayer::new(session_store)
                    .with_secure(false)
                    .with_same_site(tower_sessions::cookie::SameSite::Lax)
                    .with_expiry(Expiry::OnInactivity(time::Duration::days(30))),
            )
            .layer(
                ServiceBuilder::new()
                    .layer(Extension(foreground_started.clone()))
                    .layer(set_request_id)
                    .layer(middleware::from_fn(
                        crate::observability::access_log_middleware,
                    ))
                    .layer(propagate_request_id),
            );

        let seed_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/probe")
                    .header("x-request-id", "session-seed")
                    .body(Body::empty())
                    .expect("build session seed request"),
            )
            .await
            .expect("session seed response");
        assert_eq!(seed_response.status(), StatusCode::NO_CONTENT);
        let session_cookie = seed_response
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::to_owned)
            .expect("session seed cookie");
        foreground_started.notified().await;

        let external_lock = reader_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("hold external sqlite writer lock");

        let contention_probe = {
            let sqlite_writer = sqlite_writer.clone();
            let reader_pool = reader_pool.clone();
            tokio::spawn(async move {
                sqlite_writer
                    .write_foreground("sqlite_acceptance_lock_probe", move |_| {
                        let reader_pool = reader_pool.clone();
                        async move {
                            sqlx::query(
                                "UPDATE content_processing_control SET updated_at = CURRENT_TIMESTAMP WHERE id = 1",
                            )
                            .execute(&reader_pool)
                            .await?;
                            Ok::<_, anyhow::Error>(())
                        }
                    })
                    .await
            })
        };
        tokio::time::timeout(StdDuration::from_secs(1), async {
            loop {
                if log_buffer.json_events().iter().any(|event| {
                    event.get("event") == Some(&Value::String("sqlite.write".to_owned()))
                        && event.get("error_kind") == Some(&Value::String("sqlite_busy".to_owned()))
                }) {
                    break;
                }
                tokio::time::sleep(StdDuration::from_millis(1)).await;
            }
        })
        .await
        .expect("coordinated write should observe the external sqlite lock");

        let claim_admission = Arc::new(ClaimAdmission::new());
        let mut background_tasks = Vec::new();
        for _ in 0..8 {
            let worker_state = state.clone();
            let worker_admission = claim_admission.clone();
            background_tasks.push(tokio::spawn(async move {
                for _ in 0..16 {
                    run_once_with_admission(worker_state.as_ref(), worker_admission.as_ref())
                        .await
                        .expect("background scheduler attempt");
                    tokio::task::yield_now().await;
                }
            }));
        }
        let mut foreground_tasks = Vec::new();
        for request_index in 0..8 {
            let request_cookie = session_cookie.clone();
            let request_app = app.clone();
            foreground_tasks.push(tokio::spawn(async move {
                let response = tokio::time::timeout(
                    StdDuration::from_secs(2),
                    request_app.oneshot(
                        Request::builder()
                            .uri("/probe")
                            .header(axum::http::header::COOKIE, request_cookie)
                            .header("x-request-id", format!("foreground-{request_index}"))
                            .body(Body::empty())
                            .expect("build foreground session request"),
                    ),
                )
                .await
                .expect("foreground request should not exceed test deadline")
                .expect("foreground request should produce a response");
                assert_eq!(
                    response.status(),
                    StatusCode::NO_CONTENT,
                    "foreground session write returned an unexpected status"
                );
            }));
        }
        tokio::time::timeout(StdDuration::from_secs(1), foreground_started.notified())
            .await
            .expect("foreground session request should start while sqlite lock is held");
        external_lock
            .rollback()
            .await
            .expect("release external sqlite writer lock");

        for task in foreground_tasks {
            task.await.expect("foreground request task should join");
        }
        contention_probe
            .await
            .expect("sqlite contention probe should join")
            .expect("sqlite contention probe should succeed after lock release");

        for task in background_tasks.drain(..) {
            tokio::time::timeout(StdDuration::from_secs(30), task)
                .await
                .expect("empty-queue background scheduler should stay bounded")
                .expect("background scheduler task should join");
        }
        assert_eq!(
            sqlite_writer.runtime_status().waiting_background,
            0,
            "empty-queue claim probes must not wait for the writer"
        );
        assert!(
            claim_admission.retry_after(Duration::ZERO) > Duration::ZERO,
            "shared claim admission should install an empty-queue cooldown"
        );
        let empty_status = sqlite_writer.runtime_status();
        assert_eq!(
            empty_status.background_admitted, 0,
            "empty claim probes must not enter the background writer: {empty_status:?}"
        );
        assert_eq!(
            empty_status.background_rejected, 0,
            "empty claim probes must not be rejected after waiting for the writer: {empty_status:?}"
        );
        assert!(
            empty_status.background_lane_admitted * 4 < 128,
            "recovery admission should be materially lower than worker attempts: {empty_status:?}"
        );
        assert!(
            empty_status.background_lane_coalesced + empty_status.background_lane_admitted >= 128,
            "recovery cadence should coalesce repeated worker passes: {empty_status:?}"
        );
        assert!(
            empty_status.background_lane_coalesced > 0,
            "repeated empty recovery passes should be coalesced: {empty_status:?}"
        );

        let item = translations::TranslationRequestItemInput {
            producer_ref: "feed.auto_translate:release:shared-admission-wake".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "shared-admission-wake".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "Shared claim admission wake".to_owned(),
            }],
            target_slots: vec!["title_zh".to_owned()],
        };
        let (submit_status, submit_response) =
            submit_item_with_admission(&state, "user-1", "async", &item, claim_admission.as_ref())
                .await
                .expect("foreground submission should wake the shared claim admission");
        assert_eq!(submit_status, StatusCode::ACCEPTED);
        assert_eq!(submit_response.status, "queued");
        sqlx::query(
            "UPDATE content_work_items SET created_at = '2000-01-01T00:00:00Z' WHERE id = ?",
        )
        .bind(&submit_response.work_item_id)
        .execute(&reader_pool)
        .await
        .expect("make the submitted work due for the claim probe");
        assert!(
            claim_next_with_admission(&state, 1, claim_admission.as_ref())
                .await
                .expect("claim should observe the submission wake")
                .is_some(),
            "submission wake should bypass the empty-queue cooldown"
        );

        let status = sqlite_writer.runtime_status();
        assert!(!status.active, "writer permit must be released after load");
        assert_eq!(status.waiting_foreground, 0);
        assert_eq!(status.waiting_background, 0);

        let cleanup_probe_pool = reader_pool.clone();
        sqlite_writer
            .write_foreground("acceptance_cleanup_probe", move |_| {
                let cleanup_probe_pool = cleanup_probe_pool.clone();
                async move {
                    sqlx::query("CREATE TABLE IF NOT EXISTS acceptance_cleanup_probe (id INTEGER PRIMARY KEY)")
                        .execute(&cleanup_probe_pool)
                        .await?;
                    Ok::<_, anyhow::Error>(())
                }
            })
            .await
            .expect("writer should accept a foreground write after load");

        reader_pool.close().await;
        writer_pool.close().await;
        let _ = std::fs::remove_file(&database_path);
        let _ = std::fs::remove_file(database_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(database_path.with_extension("db-shm"));
    }

    #[tokio::test]
    async fn file_backed_recovery_runs_with_foreground_session_and_enqueue_writes() {
        let database_path = std::env::temp_dir().join(format!(
            "octo-rill-content-recovery-{}.db",
            crate::local_id::generate_local_id()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_millis(100));
        let reader_pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options.clone())
            .await
            .expect("create file-backed recovery reader pool");
        let writer_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(options)
            .await
            .expect("create file-backed recovery writer pool");
        crate::database_migrations::run(&reader_pool)
            .await
            .expect("run production migrations");
        sqlx::query("UPDATE content_processing_control SET mode = 'global' WHERE id = 1")
            .execute(&reader_pool)
            .await
            .expect("enable global processing mode");
        sqlx::query("UPDATE content_identity_upgrade_control SET status = 'completed', phase = 'complete' WHERE id = 1")
            .execute(&reader_pool)
            .await
            .expect("complete identity upgrade");

        let sqlite_writer =
            crate::sqlite_write::SqliteWriteCoordinator::with_write_pool(writer_pool.clone());
        let state = global_state_with_writer(reader_pool.clone(), sqlite_writer.clone());
        let session_store = Arc::new(CoordinatedSqliteSessionStore::new(
            tower_sessions_sqlx_store::SqliteStore::new(reader_pool.clone()),
            reader_pool.clone(),
            sqlite_writer.clone(),
        ));
        session_store
            .migrate()
            .await
            .expect("migrate recovery session store");

        for index in 0..GLOBAL_RECOVERY_BATCH_SIZE {
            let id = format!("foreground-recovery-{index}");
            insert_test_work(&reader_pool, &id, "failed", 1, Some("2000-01-01T00:00:00Z")).await;
            sqlx::query(
                "UPDATE content_work_items SET canonical_resource_id = ?, created_at = '2000-01-01T00:00:00Z', updated_at = '2000-01-01T00:00:00Z' WHERE id = ?",
            )
            .bind(format!("foreground-recovery-resource-{index}"))
            .bind(&id)
            .execute(&reader_pool)
            .await
            .unwrap();
        }

        let session = Session::new(None, session_store.clone(), None);
        session
            .insert("user_id", "foreground-recovery-user".to_owned())
            .await
            .expect("seed recovery session");
        session.save().await.expect("persist recovery session");
        let session_id = session.id().expect("recovery session has an id");

        let external_lock = reader_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("hold sqlite writer lock while recovery is admitted");

        let recovery_task = {
            let state = state.clone();
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                recover_due(state.as_ref())
                    .await
                    .expect("recovery should succeed");
                started.elapsed()
            })
        };
        tokio::time::timeout(StdDuration::from_secs(1), async {
            loop {
                if sqlite_writer.runtime_status().active {
                    break;
                }
                tokio::time::sleep(StdDuration::from_millis(1)).await;
            }
        })
        .await
        .expect("recovery should acquire the writer before foreground work starts");
        let session_task = {
            let session_store = session_store.clone();
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                crate::session_store::with_session_baseline_scope(async move {
                    let session = Session::new(Some(session_id), session_store, None);
                    session.load().await.expect("load recovery session");
                    session
                        .insert("foreground_probe", "ready".to_owned())
                        .await
                        .expect("update recovery session");
                    session.save().await.expect("save recovery session");
                })
                .await;
                started.elapsed()
            })
        };
        let enqueue_task = {
            let state = state.clone();
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                crate::jobs::enqueue_task(
                    state.as_ref(),
                    crate::jobs::NewTask {
                        task_type: crate::jobs::TASK_SYNC_ALL.to_owned(),
                        payload: json!({"trigger": "foreground-recovery"}),
                        source: "foreground-recovery-test".to_owned(),
                        requested_by: None,
                        parent_task_id: None,
                    },
                )
                .await
                .expect("enqueue should succeed during recovery");
                started.elapsed()
            })
        };

        tokio::time::timeout(StdDuration::from_secs(1), async {
            loop {
                if sqlite_writer.runtime_status().waiting_foreground > 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("foreground writes should wait while recovery owns the writer admission");
        assert!(
            sqlite_writer.runtime_status().active,
            "recovery should retain the writer admission while foreground writes wait"
        );
        external_lock
            .rollback()
            .await
            .expect("release sqlite writer lock after foreground waiters are observed");

        let (recovery_latency, session_latency, enqueue_latency) =
            tokio::join!(recovery_task, session_task, enqueue_task,);
        let recovery_latency = recovery_latency.expect("join recovery task");
        let session_latency = session_latency.expect("join session task");
        let enqueue_latency = enqueue_latency.expect("join enqueue task");
        let max_latency = [recovery_latency, session_latency, enqueue_latency]
            .into_iter()
            .max()
            .expect("foreground latency samples");
        eprintln!(
            "recovery_foreground_production_shape recovery_ms={} session_save_ms={} enqueue_ms={} max_request_ms={}",
            recovery_latency.as_millis(),
            session_latency.as_millis(),
            enqueue_latency.as_millis(),
            max_latency.as_millis(),
        );
        assert!(
            max_latency < StdDuration::from_secs(2),
            "foreground writes exceeded the recovery contention budget: {} ms",
            max_latency.as_millis()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM content_work_items WHERE id LIKE 'foreground-recovery-%' AND status = 'queued'",
            )
            .fetch_one(&reader_pool)
            .await
            .unwrap(),
            GLOBAL_RECOVERY_BATCH_SIZE as i64
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM job_tasks WHERE source = 'foreground-recovery-test'",
            )
            .fetch_one(&reader_pool)
            .await
            .unwrap(),
            1
        );
        let status = sqlite_writer.runtime_status();
        assert!(
            !status.active,
            "recovery writer permit must be released: {status:?}"
        );
        assert_eq!(status.waiting_foreground, 0);

        reader_pool.close().await;
        writer_pool.close().await;
        let _ = std::fs::remove_file(&database_path);
        let _ = std::fs::remove_file(database_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(database_path.with_extension("db-shm"));
    }

    #[tokio::test]
    async fn expired_manual_retry_reopens_the_retry_window() {
        let pool = global_pool().await;
        insert_test_work(&pool, "work-expired", "failed", 1, None).await;
        sqlx::query(
            "UPDATE content_work_items SET retry_expires_at = '2000-01-01T00:00:00Z' WHERE id = 'work-expired'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, created_at) VALUES ('attempt-expired', 'work-expired', 1, 'initial', 'attempt_completed', 'failed', CURRENT_TIMESTAMP)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO content_request_links (id, request_id, work_item_id, requester_type, requester_id, authorization_snapshot_json, producer_ref, request_source, delivery_mode, created_at, updated_at) VALUES ('link-expired', 'request-expired', 'work-expired', 'user', 'user-1', '{}', 'test', 'api', 'async', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .execute(&pool)
            .await
            .unwrap();
        let state = global_state(pool.clone());

        let (status, _) = retry_request(&state, "user-1", "request-expired")
            .await
            .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        let retry_expires_at: String = sqlx::query_scalar(
            "SELECT retry_expires_at FROM content_work_items WHERE id = 'work-expired'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(parse_storage_timestamp(&retry_expires_at).unwrap() > Utc::now());
        assert_eq!(
            claim_next(&state, 1).await.unwrap().unwrap().attempt_count,
            2
        );
    }

    #[tokio::test]
    async fn provider_cooldown_expiry_closes_the_existing_attempt_audit() {
        let pool = global_pool().await;
        insert_test_work(
            &pool,
            "work-provider-expired",
            "deferred_provider",
            1,
            Some("2000-01-01T00:00:00Z"),
        )
        .await;
        sqlx::query("UPDATE content_work_items SET retry_expires_at = '2000-01-01T00:00:00Z' WHERE id = 'work-provider-expired'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, created_at) VALUES ('provider-started', 'work-provider-expired', 1, 'initial', 'attempt_started', NULL, CURRENT_TIMESTAMP), ('provider-completed', 'work-provider-expired', 1, 'initial', 'attempt_completed', 'deferred_provider', CURRENT_TIMESTAMP)")
            .execute(&pool)
            .await
            .unwrap();
        let state = global_state(pool.clone());

        recover_due(&state).await.unwrap();
        let audit: (String, String, String) = sqlx::query_as("SELECT result_status, error_code, failure_class FROM content_attempt_events WHERE id = 'provider-completed'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            audit,
            (
                "failed".to_owned(),
                "provider_unavailable".to_owned(),
                "provider_unavailable".to_owned()
            )
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM content_attempt_events WHERE work_item_id = 'work-provider-expired' AND event_type = 'attempt_completed'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn recovery_does_not_project_stale_candidate_state() {
        let pool = global_pool().await;
        insert_test_work(&pool, "stale-provider", "queued", 1, None).await;
        sqlx::query(
            "UPDATE content_work_items SET canonical_resource_id = 'stale-provider-resource' WHERE id = 'stale-provider'",
        )
        .execute(&pool)
        .await
        .unwrap();
        insert_test_work(&pool, "stale-running", "queued", 1, None).await;
        sqlx::query(
            "UPDATE content_work_items SET canonical_resource_id = 'stale-running-resource' WHERE id = 'stale-running'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_attempt_events (id, work_item_id, attempt_no, trigger, event_type, result_status, created_at) VALUES ('stale-provider-event', 'stale-provider', 1, 'initial', 'attempt_completed', 'deferred_provider', CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_batches (id, partition_key, target_lang, protocol_version, model_profile, trigger_reason, status, created_at, updated_at) VALUES ('stale-batch', 'test', 'zh-CN', ?, 'test-model', 'test', 'running', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE content_work_items SET batch_id = 'stale-batch' WHERE id = 'stale-running'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_batch_items (id, batch_id, work_item_id, item_index, result_status, created_at, updated_at) VALUES ('stale-provider-item', 'stale-batch', 'stale-provider', 0, 'deferred_provider', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('stale-running-item', 'stale-batch', 'stale-running', 1, 'running', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let batch = RecoveryBatch {
            retryable_ids: Vec::new(),
            provider_expired_ids: vec!["stale-provider".to_owned()],
            running_expired_ids: vec!["stale-running".to_owned()],
        };
        let mut tx = pool.begin().await.unwrap();
        recover_due_batch(&mut tx, &batch, "2026-10-19T00:00:00Z")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_attempt_events WHERE id = 'stale-provider-event'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "deferred_provider"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_batch_items WHERE id = 'stale-provider-item'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "deferred_provider"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_batch_items WHERE id = 'stale-running-item'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "running"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM content_batches WHERE id = 'stale-batch'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "running"
        );
    }

    #[tokio::test]
    async fn recovery_only_updates_the_current_batch_projection() {
        let pool = global_pool().await;
        insert_test_work(&pool, "active-running", "running", 1, None).await;
        sqlx::query(
            "INSERT INTO content_batches (id, partition_key, target_lang, protocol_version, model_profile, trigger_reason, status, created_at, updated_at) VALUES ('current-batch', 'test', 'zh-CN', ?, 'test-model', 'test', 'running', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('old-batch', 'test', 'zh-CN', ?, 'test-model', 'test', 'running', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .bind(GLOBAL_PROTOCOL_VERSION)
        .bind(GLOBAL_PROTOCOL_VERSION)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE content_work_items SET canonical_resource_id = 'active-running-resource', batch_id = 'current-batch', lease_owner = 'worker', lease_expires_at = '2000-01-01T00:00:00Z' WHERE id = 'active-running'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO content_batch_items (id, batch_id, work_item_id, item_index, result_status, created_at, updated_at) VALUES ('current-batch-item', 'current-batch', 'active-running', 0, 'running', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), ('old-batch-item', 'old-batch', 'active-running', 0, 'ready', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let batch = RecoveryBatch {
            retryable_ids: Vec::new(),
            provider_expired_ids: Vec::new(),
            running_expired_ids: vec!["active-running".to_owned()],
        };
        let mut tx = pool.begin().await.unwrap();
        recover_due_batch(&mut tx, &batch, "2026-10-19T00:00:00Z")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_batch_items WHERE id = 'current-batch-item'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "failed"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT result_status FROM content_batch_items WHERE id = 'old-batch-item'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "ready"
        );
    }

    #[test]
    fn bodyless_detail_output_accepts_a_null_body() {
        let output = validate_output(
            r#"{"title_zh":"标题","body_md":null}"#,
            &["title_zh".to_owned(), "body_md".to_owned()],
            &[translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "Title".to_owned(),
            }],
        )
        .expect("bodyless detail output is valid");
        assert_eq!(output["body_md"], Value::Null);
    }

    fn release_reading_work(variant: &str) -> WorkRow {
        WorkRow {
            id: "reading-work".to_owned(),
            canonical_resource_type: "release".to_owned(),
            canonical_resource_id: "release-1".to_owned(),
            pipeline: "polishing".to_owned(),
            variant: variant.to_owned(),
            target_lang: "zh-CN".to_owned(),
            source_hash: "source-hash".to_owned(),
            protocol_version: GLOBAL_PROTOCOL_VERSION.to_owned(),
            model_profile: "test-model".to_owned(),
            source_snapshot_json: "{}".to_owned(),
            configuration_fingerprint: "test-fingerprint".to_owned(),
            status: "ready".to_owned(),
            priority: 0,
            cache_hit: 0,
            token_estimate: 1,
            batch_id: None,
            attempt_count: 0,
            next_retry_at: None,
            retry_expires_at: None,
            retry_after_at: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            evidence_snapshot_id: None,
            evidence_status: "not_required".to_owned(),
            lease_owner: None,
            lease_expires_at: None,
            attempt_configuration_snapshot_json: None,
            attempt_route_snapshot_json: None,
            attempt_configuration_fingerprint: None,
        }
    }

    #[test]
    fn evidence_snapshot_marker_maps_pending_and_ready_states() {
        let mut item = TranslationRequestItemInput {
            producer_ref: "evidence-test".to_owned(),
            kind: "release".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![crate::translations::TranslationSourceBlock {
                slot: "release_evidence_snapshot".to_owned(),
                text: r#"{"snapshot_id":"snapshot-1","status":"pending"}"#.to_owned(),
            }],
            target_slots: Vec::new(),
        };
        assert_eq!(
            evidence_snapshot_marker(&item),
            (Some("snapshot-1".to_owned()), "pending")
        );

        item.source_blocks[0].text = r#"{"snapshot_id":"snapshot-1","status":"ready"}"#.to_owned();
        assert_eq!(
            evidence_snapshot_marker(&item),
            (Some("snapshot-1".to_owned()), "ready")
        );

        item.source_blocks[0].text = r#"{"snapshot_id":"snapshot-1","status":"failed"}"#.to_owned();
        assert_eq!(
            evidence_snapshot_marker(&item),
            (Some("snapshot-1".to_owned()), "failed")
        );
    }

    #[test]
    fn request_result_marks_semantically_invalid_reading_incompatible() {
        let work = release_reading_work(translations::RELEASE_READING_PUBLIC_VARIANT);
        let result = request_result(
            &work,
            Some(json!({
                "reading": {
                    "version": "v1.0.0",
                    "outcome": "changes",
                    "changes": [],
                    "machine_materials": [],
                    "evidence": []
                }
            })),
        );

        assert_eq!(result["status"], "incompatible");
        assert_eq!(result["error_code"], "reading_incompatible");
        assert!(result["reading"].is_null());
    }

    #[test]
    fn request_status_preserves_incompatible_projection_status() {
        let result = json!({"status": "incompatible"});
        assert_eq!(
            request_status_for_projection(&result, "ready"),
            "incompatible"
        );
        assert_eq!(
            submission_status_for_result(&result, "ready"),
            "incompatible"
        );
        assert_eq!(request_status_for_projection(&json!({}), "ready"), "ready");
    }

    #[test]
    fn release_request_variant_must_match_current_audience() {
        let work = release_reading_work(translations::RELEASE_READING_AUTHORIZED_VARIANT);
        let public_item = TranslationRequestItemInput {
            producer_ref: "test".to_owned(),
            kind: "release_smart".to_owned(),
            variant: translations::RELEASE_READING_PUBLIC_VARIANT.to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: Vec::new(),
            target_slots: Vec::new(),
        };
        assert!(!release_request_variant_is_current(&work, &public_item));
    }

    #[test]
    fn release_reading_output_derives_legacy_slots_and_server_evidence() {
        let output = validate_output(
            r#"{"title_zh":"v1.2.0 版本更新","summary_md":"- 相关链接：...","reading":{"version":"v1.2.0","outcome":"changes","title":"新增批处理","changes":[{"text":"每轮最多处理 10 批","versions":["v1.2.0"]}],"machine_materials":[{"label":"Compare SHA","value":"base..head"}],"evidence":[{"kind":"model","reference":"must be replaced"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "reading_evidence_json".to_owned(),
                text: r#"[{"kind":"github_compare","reference":"v1.1.0...v1.2.0","scope":"head=abc"}]"#.to_owned(),
            }],
        )
        .expect("release reading output should validate");

        assert_eq!(output["title_zh"], "新增批处理");
        assert_eq!(output["summary_md"], "- 每轮最多处理 10 批");
        assert_eq!(output["reading"]["evidence"][0]["kind"], "github_compare");
        assert_eq!(
            output["reading"]["evidence"][0]["reference"],
            "v1.1.0...v1.2.0"
        );
        assert_eq!(
            output["reading"]["machine_materials"][0]["label"],
            "Compare"
        );
        assert_eq!(
            output["reading"]["machine_materials"][0]["value"],
            "v1.1.0...v1.2.0"
        );
    }

    #[test]
    fn release_reading_output_replaces_model_machine_materials() {
        let output = validate_output(
            r#"{"title_zh":"","summary_md":"","reading":{"version":"v1.2.0","outcome":"changes","changes":[{"text":"迁移配置"}],"machine_materials":[{"label":"迁移配置","value":"必须执行"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "reading_evidence_json".to_owned(),
                text: r#"[{"kind":"github_compare","reference":"v1.1.0...v1.2.0"}]"#.to_owned(),
            }],
        )
        .expect("the server owns machine materials");
        let materials = output["reading"]["machine_materials"]
            .as_array()
            .expect("machine materials array");
        assert_eq!(materials.len(), 1);
        assert_eq!(materials[0]["label"], "Compare");
        assert_eq!(materials[0]["value"], "v1.1.0...v1.2.0");
    }

    #[test]
    fn release_reading_output_clears_machine_materials_for_insufficient_result() {
        let output = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.2.0","outcome":"insufficient","title":null,"changes":[],"machine_materials":[{"label":"Compare SHA","value":"base..head"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "reading_evidence_json".to_owned(),
                text: r#"[{"kind":"release_text","reference":"174056956"}]"#.to_owned(),
            }],
        )
        .expect("insufficient results keep the minimal release record");
        assert_eq!(
            output["reading"]["machine_materials"],
            serde_json::json!([]),
            "insufficient results publish no machine materials"
        );
    }

    #[test]
    fn release_reading_output_normalizes_a_version_the_model_rewrote() {
        for (tag, reported) in [
            ("v7.6.2", "7.6.2"),
            ("@biomejs/biome@2.4.11", "2.4.11"),
            ("chrome-devtools-mcp-v1.0.0", "1.0.0"),
            ("stagehand-server-v3/v3.6.8", "v3.6.8"),
        ] {
            let raw = format!(
                r#"{{"title_zh":null,"summary_md":null,"reading":{{"version":"{reported}","outcome":"changes","title":"新增批处理","changes":[{{"text":"每轮最多处理 10 批"}}]}}}}"#
            );
            let output = validate_output(
                &raw,
                &[
                    "title_zh".to_owned(),
                    "summary_md".to_owned(),
                    "reading".to_owned(),
                ],
                &[
                    translations::TranslationSourceBlock {
                        slot: "metadata".to_owned(),
                        text: format!("owner/repo\n{tag}"),
                    },
                    translations::TranslationSourceBlock {
                        slot: "reading_evidence_json".to_owned(),
                        text: r#"[{"kind":"release_text","reference":"174056956"}]"#.to_owned(),
                    },
                ],
            )
            .expect("a normalized version names the same Release");
            assert_eq!(output["reading"]["version"], tag);
        }
    }

    #[test]
    fn release_reading_output_rejects_a_different_version() {
        let error = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"1.3.0","outcome":"changes","title":"新增批处理","changes":[{"text":"每轮最多处理 10 批"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[
                translations::TranslationSourceBlock {
                    slot: "metadata".to_owned(),
                    text: "owner/repo\nv1.2.0".to_owned(),
                },
                translations::TranslationSourceBlock {
                    slot: "reading_evidence_json".to_owned(),
                    text: r#"[{"kind":"release_text","reference":"174056956"}]"#.to_owned(),
                },
            ],
        )
        .expect_err("a different version is still a contract failure");
        assert!(error.to_string().contains("reading.version does not match"));
    }

    #[test]
    fn release_reading_version_matching_ignores_only_tag_decoration() {
        for (tag, reported) in [
            ("v7.6.2", "7.6.2"),
            ("v7.6.2", "v7.6.2"),
            ("@biomejs/biome@2.4.11", "2.4.11"),
            ("chrome-devtools-mcp-v1.0.0", "1.0.0"),
            ("stagehand-server-v3/v3.6.8", "v3.6.8"),
            ("v1.2.0", "1.2"),
            // The version-bearing tail of a prefixed tag carries its own build
            // and `x.y.0` forms.
            ("chrome-devtools-mcp-v1.2.3+build.4", "1.2.3"),
            ("chrome-devtools-mcp-v1.2.3-rc.1+build.2", "1.2.3-rc.1"),
            ("chrome-devtools-mcp-v1.0.0", "1.0"),
            ("stagehand-server-v3/v1.0.0", "1.0"),
            ("v1.2.0-beta2", "1.2.0-beta2"),
            ("v1.2.3-rc.1", "1.2.3-rc.1"),
            ("1.2.3-rc.1+build.2", "1.2.3-rc.1"),
            ("v1.3.2+6", "1.3.2"),
            ("Android-Dex-v.0.3", "0.3"),
            ("V1.1", "1.1"),
            ("v0.6", "0.6"),
            ("v2026.5.24", "2026.5.24"),
            ("v1.2.3.4", "1.2.3.4"),
            ("v123456789012345678901234", "123456789012345678901234"),
            ("sing-box", "sing-box"),
        ] {
            assert!(
                crate::translation_types::release_reading_version_matches(reported, tag),
                "{reported} names {tag}"
            );
        }
    }

    #[test]
    fn release_reading_version_matching_rejects_another_releases_number() {
        for (tag, reported) in [
            ("v1.2.0", "1.3.0"),
            ("Android-Dex-v.0.6", "v0.3"),
            ("v2.0.0-rc.1", "1.0.0"),
            ("v2.0.0-rc.1", "2.0.0-rc.2"),
            // Sibling prereleases of one number are different Releases.
            ("v1.2.0-rc.1", "1.2.0-beta.1"),
            ("v1.0.0-beta.2", "1.0.0-alpha.2"),
            ("v1.2.0-rc.3", "3.0.0"),
            ("v1.0.0+build.5", "5.0.0"),
            ("project-2024-v1.0.0", "2024.0.0"),
            ("2026-12-06.52b2a7a", "52.0.0"),
            ("v2026.5.24", "2026.5.25"),
            ("v11", "1.1"),
            ("test-pre", "197efc9"),
            ("1.2.0", "1-2-0"),
            ("v1.4.0.0", "1.4.0"),
            ("v1.99999999999999999999999", "1"),
            // A date- or word-suffixed tag is its own Release: dropping the
            // suffix is a different string, and failing the attempt is the safe
            // direction when the alternative is publishing another version.
            // Only one leading `v` is dropped: case and the rest of the string
            // stay significant, so a case-differing sibling label is another
            // Release.
            ("v2.0.0-RC.1", "2.0.0-rc.1"),
            ("Sing-Box", "sing-box"),
            ("chrome-devtools-mcp-v1.2.3+build.4", "1.2.4"),
            ("1.2.3-2024.10.01", "1.2.3"),
            ("release-2024-1.2.3", "1.2.3"),
            ("release-1.4.0-tag", "release-1.4.0"),
            ("nightly-2026-12-06.52b2a7a", "2026.12.6"),
            ("mineru-3.1.5-released", "3.1.5"),
        ] {
            assert!(
                !crate::translation_types::release_reading_version_matches(reported, tag),
                "{reported} must not name {tag}"
            );
        }
    }

    #[test]
    fn release_reading_output_rejects_a_sibling_prerelease_version() {
        let error = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"2.0.0-beta.1","outcome":"changes","title":"新增批处理","changes":[{"text":"每轮最多处理 10 批"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[
                translations::TranslationSourceBlock {
                    slot: "metadata".to_owned(),
                    text: "owner/repo\nv2.0.0-rc.1".to_owned(),
                },
                translations::TranslationSourceBlock {
                    slot: "reading_evidence_json".to_owned(),
                    text: r#"[{"kind":"release_text","reference":"174056956"}]"#.to_owned(),
                },
            ],
        )
        .expect_err("a sibling prerelease is a different Release");
        assert!(error.to_string().contains("reading.version does not match"));
    }

    #[test]
    fn release_reading_output_drops_a_version_only_title() {
        let output = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.2.0","outcome":"changes","title":"v1.2.0","changes":[{"text":"每轮最多处理 10 批"}]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[
                translations::TranslationSourceBlock {
                    slot: "metadata".to_owned(),
                    text: "owner/repo\nv1.2.0".to_owned(),
                },
                translations::TranslationSourceBlock {
                    slot: "reading_evidence_json".to_owned(),
                    text: r#"[{"kind":"release_text","reference":"174056956"}]"#.to_owned(),
                },
            ],
        )
        .expect("a version-only title is not a change title");
        assert_eq!(output["reading"]["title"], serde_json::Value::Null);
    }

    #[test]
    fn release_reading_output_does_not_turn_compare_failure_into_insufficient() {
        let error = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.2.0","outcome":"insufficient","title":null,"changes":[],"machine_materials":[]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "reading_evidence_json".to_owned(),
                text: r#"[{"kind":"compare_unavailable","reference":"v1.1.0...v1.2.0","scope":"rate_limited"}]"#.to_owned(),
            }],
        )
        .expect_err("failed compare evidence must remain a failure state");
        assert!(error.to_string().contains("evidence is unavailable"));
    }

    #[test]
    fn release_reading_output_rejects_missing_or_incomplete_compare_evidence() {
        for evidence in [
            r#"[{"kind":"baseline_unavailable","reference":"v1.2.0"}]"#,
            r#"[{"kind":"github_compare_incomplete","reference":"v1.1.0...v1.2.0"}]"#,
        ] {
            let error = validate_output(
                r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.2.0","outcome":"insufficient","title":null,"changes":[],"machine_materials":[]}}"#,
                &[
                    "title_zh".to_owned(),
                    "summary_md".to_owned(),
                    "reading".to_owned(),
                ],
                &[translations::TranslationSourceBlock {
                    slot: "reading_evidence_json".to_owned(),
                    text: evidence.to_owned(),
                }],
            )
            .expect_err("incomplete compare evidence must not become no-change");
            assert!(error.to_string().contains("evidence is unavailable"));
        }
    }

    #[test]
    fn release_reading_output_accepts_a_completed_empty_compare_as_insufficient() {
        let output = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.2.0","outcome":"insufficient","title":null,"changes":[],"machine_materials":[]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "reading_evidence_json".to_owned(),
                text: r#"[{"kind":"github_compare_empty","reference":"v1.1.0...v1.2.0","scope":"compare completed"}]"#.to_owned(),
            }],
        )
        .expect("completed empty compare may produce an insufficient result");
        assert_eq!(output["reading"]["outcome"], "insufficient");
    }

    #[test]
    fn release_reading_output_rejects_a_model_version_mismatch() {
        let error = validate_output(
            r#"{"title_zh":null,"summary_md":null,"reading":{"version":"v1.1.0","outcome":"insufficient","title":null,"changes":[],"machine_materials":[]}}"#,
            &[
                "title_zh".to_owned(),
                "summary_md".to_owned(),
                "reading".to_owned(),
            ],
            &[translations::TranslationSourceBlock {
                slot: "metadata".to_owned(),
                text: "acme/demo\nv1.2.0".to_owned(),
            }],
        )
        .expect_err("model must not change the Release version");
        assert!(error.to_string().contains("does not match the Release tag"));
    }

    #[test]
    fn build_prompt_requires_direct_declared_slots() {
        let snapshot = SourceSnapshot {
            source_blocks: vec![],
            target_slots: vec!["title_zh".to_owned()],
        };
        let (system, user) = build_prompt(&snapshot, "translation");
        assert!(system.contains("顶层必须直接包含 target_slots"));
        assert!(user.contains("target_slots"));
        assert!(user.contains("response_contract"));
        assert!(user.contains("extra scalar metadata is ignored"));
        assert!(!user.contains("\"output\": {"));
    }

    #[test]
    fn output_normalization_accepts_one_fence_or_envelope() {
        let target_slots = ["title_zh".to_owned()];
        let source_blocks = [];
        for raw in [
            r#"{"title_zh":"标题"}"#,
            "```json\n{\"title_zh\":\"标题\"}\n```",
            r#"{"output":{"title_zh":"标题"}}"#,
        ] {
            let output = validate_output(raw, &target_slots, &source_blocks)
                .expect("supported output wrapper should normalize");
            assert_eq!(output, json!({"title_zh": "标题"}));
        }
    }

    #[test]
    fn output_normalization_rejects_ambiguous_or_nested_envelopes() {
        let target_slots = ["title_zh".to_owned()];
        let source_blocks = [];
        for raw in [
            r#"{"title_zh":"标题","output":{"title_zh":"另一个标题"}}"#,
            r#"{"title_zh":"第一个标题","title_zh":"第二个标题"}"#,
            r#"{"output":{"output":{"title_zh":"标题"}}}"#,
            r#"{"output":{"title_zh":"第一个标题","title_zh":"第二个标题"}}"#,
            r#"{"output":{"title_zh":"标题"},"output":{"title_zh":"另一个标题"}}"#,
            r#"{"title_zh":"标题","result":{"title_zh":"另一个标题"}}"#,
            r#"{"title_zh":"标题","data":[]}"#,
            r#"{"output":{"title_zh":"标题","result":{"title_zh":"另一个标题"}}}"#,
            "```json\n{\"output\":{\"title_zh\":\"标题\"}}\n```",
            "```json\n{\"title_zh\":\"标题\"}",
        ] {
            assert!(validate_output(raw, &target_slots, &source_blocks).is_err());
        }
    }

    /// The brief document is the whole daily brief, so a polish that keeps the
    /// canonical shape while swapping real social activity for the empty state
    /// must be refused: nothing downstream would notice the loss.
    #[test]
    fn brief_document_output_keeps_the_social_summary_items() {
        let source = concat!(
            "## 项目更新\n\n",
            "### [acme/rocket](https://github.com/acme/rocket)\n\n",
            "- [v1.0.0](/acme/rocket/releases/tag/v1.0.0?from=briefs) · 2026-12-05T02:00:00Z\n",
            "  - 修复：重试不再丢弃队列。\n\n",
            "## 获星与关注\n\n",
            "### 获星\n\n",
            "- [acme/rocket](https://github.com/acme/rocket)：@alice、@bob\n\n",
            "### 关注\n\n",
            "- @carol\n",
        );
        let slot = crate::postgres_content::BRIEF_DOCUMENT_SLOT.to_owned();
        let target_slots = [slot.clone()];
        let source_blocks = [translations::TranslationSourceBlock {
            slot: "body_markdown".to_owned(),
            text: source.to_owned(),
        }];
        let accepted = json!({ slot.clone(): source }).to_string();
        validate_output(&accepted, &target_slots, &source_blocks)
            .expect("the document the engine built is acceptable");

        let emptied = source.replace(
            "### 获星\n\n- [acme/rocket](https://github.com/acme/rocket)：@alice、@bob\n\n### 关注\n\n- @carol\n",
            "- 本时间窗口内没有新的获星或关注动态。\n",
        );
        assert_ne!(emptied, source, "the social items are the point");
        let error = validate_output(
            &json!({ slot: emptied }).to_string(),
            &target_slots,
            &source_blocks,
        )
        .expect_err("losing the social items must be refused");
        assert!(
            error.to_string().contains("social summary"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn bodyless_detail_output_rejects_non_text_body() {
        let error = validate_output(
            r#"{"title_zh":"标题","body_md":{}}"#,
            &["title_zh".to_owned(), "body_md".to_owned()],
            &[translations::TranslationSourceBlock {
                slot: "title".to_owned(),
                text: "Title".to_owned(),
            }],
        )
        .expect_err("bodyless body must remain null or text");
        assert!(error.to_string().contains("null or non-empty text"));
    }

    #[test]
    fn output_validation_drops_untrusted_control_metadata() {
        let output = validate_output(
            r#"{"title_zh":"标题","status":"ready","work_item_id":"attacker","batch_id":"attacker"}"#,
            &["title_zh".to_owned()],
            &[],
        )
        .expect("declared output is valid");
        assert_eq!(output, json!({"title_zh": "标题"}));
    }

    #[test]
    fn output_validation_rejects_markdown_structure_loss() {
        let error = validate_output(
            r#"{"body_md":"plain text"}"#,
            &["body_md".to_owned()],
            &[translations::TranslationSourceBlock {
                slot: "body_markdown".to_owned(),
                text: "- one\n- two".to_owned(),
            }],
        )
        .expect_err("markdown structure must be preserved");
        assert!(error.to_string().contains("preserve markdown structure"));
    }

    #[test]
    fn source_observed_at_is_ordering_metadata_not_content_identity() {
        let item = translations::TranslationRequestItemInput {
            producer_ref: "test".to_owned(),
            kind: "release_summary".to_owned(),
            variant: "summary".to_owned(),
            entity_id: "release-1".to_owned(),
            target_lang: "zh-CN".to_owned(),
            max_wait_ms: 0,
            source_blocks: vec![
                translations::TranslationSourceBlock {
                    slot: "source_observed_at".to_owned(),
                    text: "2026-01-01T00:00:00Z".to_owned(),
                },
                translations::TranslationSourceBlock {
                    slot: "title".to_owned(),
                    text: "Release".to_owned(),
                },
            ],
            target_slots: vec!["title_zh".to_owned()],
        };
        let mut later = item.clone();
        later.source_blocks[0].text = "2026-01-01T00:01:00Z".to_owned();
        assert_eq!(source_hash(&item).unwrap(), source_hash(&later).unwrap());
        assert!(
            source_observed_at(
                &serde_json::to_string(&json!({
                    "source_blocks": item.source_blocks,
                    "target_slots": item.target_slots,
                }))
                .unwrap()
            )
            .is_some()
        );
    }

    #[test]
    fn equal_source_revision_timestamp_uses_authoritative_tiebreak() {
        let older = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                {"slot": "source_revision_tiebreak", "text": "0001"},
            ]
        })
        .to_string();
        let newer = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                {"slot": "source_revision_tiebreak", "text": "0002"},
            ]
        })
        .to_string();
        assert!(source_version_is_newer(&newer, &older,));
        assert!(!source_version_is_newer(&older, &newer,));
        assert!(!source_version_is_newer(&newer, &newer,));
        let legacy = json!({"source_blocks": [{"slot": "title", "text": "legacy"}]}).to_string();
        assert!(source_version_is_newer(&newer, &legacy));
        assert!(!source_version_is_newer(&legacy, &newer));
        let numeric_10 = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "2026-01-01T00:00:00Z"},
                {"slot": "source_revision_tiebreak", "text": "10"},
            ]
        })
        .to_string();
        let numeric_9 = numeric_10.replace("\"10\"", "\"9\"");
        assert!(source_version_is_newer(&numeric_10, &numeric_9));
        let malformed = json!({
            "source_blocks": [
                {"slot": "source_observed_at", "text": "not-a-timestamp"},
                {"slot": "source_revision_tiebreak", "text": "0003"},
            ]
        })
        .to_string();
        assert!(!source_version_is_newer(&malformed, &older));
        assert!(source_version_is_newer(&newer, &malformed));
    }

    #[test]
    fn canonical_source_revision_helpers_use_authoritative_shapes() {
        assert_eq!(
            announcement_source_revision_tiebreak("Octo/Demo", 42, "Title", "Body"),
            "octo/demo#42\nTitle\nBody"
        );
        assert_eq!(
            crate::content_source_identity::authoritative_release_revision(
                "2026-01-01T00:00:00Z",
                Some("2026-01-01T00:00:01Z")
            ),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            crate::content_source_identity::authoritative_release_revision(
                "2026-01-01T00:00:00Z",
                Some("2026-01-01T00:00:00Z")
            ),
            None
        );
        assert_eq!(
            crate::content_source_identity::authoritative_release_revision(
                "2026-01-01T00:00:00Z",
                None
            ),
            None
        );
        assert_eq!(
            compare_announcement_source_revisions(
                "2026-01-01T00:00:01Z",
                "new",
                "2026-01-01T00:00:00Z",
                "old",
            ),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(
            compare_announcement_source_revisions(
                "2026-01-01T00:00:00Z",
                "z-new",
                "2026-01-01T00:00:00Z",
                "old",
            ),
            Some(std::cmp::Ordering::Greater)
        );
        assert_eq!(
            compare_announcement_source_revisions(
                "malformed",
                "new",
                "2026-01-01T00:00:00Z",
                "old",
            ),
            None
        );
    }

    #[test]
    fn automatic_retry_uses_the_last_delay_until_expiry() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let next = next_retry_at_for_failure(6, Some("2026-01-02T00:00:00Z"), true, now)
            .expect("sixth attempt remains retryable");
        assert_eq!(next, "2026-01-01T04:00:00+00:00");
        assert!(next_retry_at_for_failure(6, Some("2025-12-31T23:59:59Z"), true, now,).is_none());
        assert!(next_retry_at_for_failure(6, Some("2026-01-01T04:00:00Z"), true, now,).is_none());
        assert_eq!(
            next_retry_at_for_failure(6, Some("2026-01-01T04:00:01Z"), true, now,),
            Some("2026-01-01T04:00:00+00:00".to_owned())
        );
    }
}
