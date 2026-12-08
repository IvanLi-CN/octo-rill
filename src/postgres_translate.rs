//! PostgreSQL smart-content executor.
//!
//! Polished reading ("smart") is the only content pipeline this module runs.
//! The `task_id` worker entry ([`translate_work_item_for_task`]) executes one
//! `translation.generate` work item enqueued by `/api/translate/requests` and
//! persists its attempt state, LLM audit evidence and terminal result.
//!
//! Model routing, audit recording and failure classification are shared with
//! the global content worker through [`complete_with_audit`].
#![allow(clippy::result_large_err)]

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, anyhow};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tracing::warn;

use crate::{config::AiConfig, local_id, translations::TranslationSourceBlock};

const TARGET_LANG: &str = "zh-CN";
/// Budget for the one retry of a response the request budget cut short.
const POLISH_LENGTH_RECOVERY_MAX_TOKENS: u32 = 6_000;
const POLISH_MAX_TOKENS: u32 = 4_000;
const LLM_CALL_TIMEOUT: Duration = Duration::from_secs(120);
const SMART_POLISH_SYSTEM: &str = "你是严谨的技术内容润色助手。只输出一个 JSON 对象，不要解释。JSON 顶层必须直接包含 target_slots 列出的字段；不要使用 output、result 或 data 包装，也不要输出 Markdown 代码围栏。基于 source_blocks 组织可直接阅读的中文版本，保留事实、链接、代码和 Markdown 结构；不要逐字翻译。";

// ---------------------------------------------------------------------------
// Polished reading kinds
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Release,
    Announcement,
    Notification,
}

impl TargetKind {
    /// Shared work item identity for polished reading.
    fn work_kind(self) -> &'static str {
        match self {
            Self::Release => "release_smart",
            Self::Announcement => "announcement_smart",
            Self::Notification => "notification_smart",
        }
    }
}

#[derive(Debug, Clone)]
struct Target {
    variant: String,
    source_blocks: Vec<TranslationSourceBlock>,
    target_slots: Vec<String>,
}

// ---------------------------------------------------------------------------
// Persisted smart-content attempt
// ---------------------------------------------------------------------------
struct RequestScope {
    /// Request that owns this attempt; absent only for work items without a
    /// persisted request row.
    request_id: Option<String>,
    work_item_id: String,
    variant: String,
    attempt_no: i32,
}

/// Open the next attempt on an existing smart-content work item.
///
/// The work item was persisted by the `task_id` enqueue, so this only records
/// the attempt events and flips the work item and its request to `running`.
#[allow(clippy::too_many_arguments)]
async fn start_attempt(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    work_item_id: &str,
    request_id: Option<&str>,
    user_id: &str,
    kind: TargetKind,
    variant: &str,
    entity_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    let attempt_no = sqlx::query_scalar::<_, i32>(
        "SELECT (COALESCE(MAX(attempt_no), 0) + 1)::integer FROM public.translation_attempt_events WHERE work_item_id = $1",
    )
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await?;
    insert_attempt_event(
        tx,
        work_item_id,
        request_id,
        user_id,
        kind,
        variant,
        entity_id,
        attempt_no,
        "attempt_queued",
        None,
        None,
        None,
        false,
        "[]",
        now,
    )
    .await?;
    sqlx::query(
        "UPDATE public.translation_work_items SET status = 'running', started_at = $1, updated_at = $1 WHERE id = $2",
    )
    .bind(now)
    .bind(work_item_id)
    .execute(&mut **tx)
    .await?;
    if let Some(request_id) = request_id {
        sqlx::query(
            "UPDATE public.translation_requests SET status = 'running', started_at = $1, updated_at = $1 WHERE id = $2",
        )
        .bind(now)
        .bind(request_id)
        .execute(&mut **tx)
        .await?;
    }
    insert_attempt_event(
        tx,
        work_item_id,
        request_id,
        user_id,
        kind,
        variant,
        entity_id,
        attempt_no,
        "attempt_started",
        None,
        None,
        None,
        false,
        "[]",
        now,
    )
    .await?;
    Ok(attempt_no)
}

#[allow(clippy::too_many_arguments)]
async fn insert_attempt_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    work_item_id: &str,
    request_id: Option<&str>,
    user_id: &str,
    kind: TargetKind,
    variant: &str,
    entity_id: &str,
    attempt_no: i32,
    event_type: &str,
    result_status: Option<&str>,
    error_code: Option<&str>,
    error_summary: Option<&str>,
    retry_eligible: bool,
    llm_call_ids_json: &str,
    now: chrono::DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let failure_class = if event_type == "attempt_completed" {
        error_code
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO public.translation_attempt_events (id, work_item_id, request_id, scope_user_id, kind, variant, entity_id, target_lang, attempt_no, trigger, event_type, result_status, error_code, error_summary, failure_class, retry_eligible, llm_call_ids_json, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'initial',$10,$11,$12,$13,$14,$15,$16,$17) ON CONFLICT (work_item_id, attempt_no, event_type) DO NOTHING",
    )
    .bind(local_id::generate_local_id())
    .bind(work_item_id)
    .bind(request_id)
    .bind(user_id)
    .bind(kind.work_kind())
    .bind(variant)
    .bind(entity_id)
    .bind(TARGET_LANG)
    .bind(attempt_no)
    .bind(event_type)
    .bind(result_status)
    .bind(error_code)
    .bind(error_summary)
    .bind(failure_class)
    .bind(i64::from(retry_eligible))
    .bind(llm_call_ids_json)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Terminal state persisted for one polished-reading attempt.
struct AttemptOutcome<'a> {
    result_status: &'a str,
    title: Option<&'a str>,
    summary: Option<&'a str>,
    error_code: Option<&'a str>,
    error_summary: Option<&'a str>,
    retry_eligible: bool,
}

/// Record a polish failure that happened before any attempt could start.
///
/// Without this the request stays `queued` forever: the task is finalized as
/// failed, nothing re-enqueues `translation.generate`, and retry only accepts
/// a terminal request.
async fn fail_request_before_attempt(
    pool: &PgPool,
    work_item_id: &str,
    request_id: Option<&str>,
    error_text: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await.context("begin pre-attempt failure")?;
    sqlx::query(
        "UPDATE public.translation_work_items SET status = 'failed', result_status = 'error', error_text = $1, finished_at = $2, updated_at = $2 WHERE id = $3 AND status NOT IN ('completed', 'failed')",
    )
    .bind(error_text)
    .bind(now)
    .bind(work_item_id)
    .execute(&mut *tx)
    .await
    .context("fail the translation work item before its attempt")?;
    if let Some(request_id) = request_id {
        sqlx::query(
            "UPDATE public.translation_requests SET status = 'failed', result_status = 'error', error_text = $1, finished_at = $2, updated_at = $2 WHERE id = $3 AND status NOT IN ('completed', 'failed')",
        )
        .bind(error_text)
        .bind(now)
        .bind(request_id)
        .execute(&mut *tx)
        .await
        .context("fail the translation request before its attempt")?;
    }
    tx.commit().await.context("commit pre-attempt failure")?;
    Ok(())
}

/// Persist the terminal attempt state for the work item and its request.
#[allow(clippy::too_many_arguments)]
async fn finish_request(
    pool: &PgPool,
    user_id: &str,
    kind: TargetKind,
    entity_id: &str,
    scope: &RequestScope,
    outcome: AttemptOutcome<'_>,
    call_ids_json: &str,
    now: chrono::DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let summary_slot = outcome.summary.filter(|value| !value.trim().is_empty());
    let mut tx = pool.begin().await?;
    if outcome.result_status == "ready" {
        sqlx::query(
            "UPDATE public.translation_work_items SET status = 'completed', result_status = 'ready', title_zh = $1, summary_md = $2, body_md = $2, error_text = NULL, finished_at = $3, updated_at = $3 WHERE id = $4",
        )
        .bind(outcome.title)
        .bind(summary_slot)
        .bind(now)
        .bind(&scope.work_item_id)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "UPDATE public.translation_work_items SET status = 'failed', result_status = $1, error_text = $2, finished_at = $3, updated_at = $3 WHERE id = $4",
        )
        .bind(outcome.result_status)
        .bind(outcome.error_summary)
        .bind(now)
        .bind(&scope.work_item_id)
        .execute(&mut *tx)
        .await?;
    }
    if let Some(request_id) = scope.request_id.as_deref() {
        if outcome.result_status == "ready" {
            sqlx::query(
                "UPDATE public.translation_requests SET status = 'completed', result_status = 'ready', title_zh = $1, summary_md = $2, body_md = $2, error_text = NULL, finished_at = $3, updated_at = $3 WHERE id = $4",
            )
            .bind(outcome.title)
            .bind(summary_slot)
            .bind(now)
            .bind(request_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE public.translation_requests SET status = 'failed', result_status = $1, error_text = $2, finished_at = $3, updated_at = $3 WHERE id = $4",
            )
            .bind(outcome.result_status)
            .bind(outcome.error_summary)
            .bind(now)
            .bind(request_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    insert_attempt_event(
        &mut tx,
        &scope.work_item_id,
        scope.request_id.as_deref(),
        user_id,
        kind,
        &scope.variant,
        entity_id,
        scope.attempt_no,
        "attempt_completed",
        Some(outcome.result_status),
        outcome.error_code,
        outcome.error_summary,
        outcome.retry_eligible,
        call_ids_json,
        now,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
/// Close request rows whose work item already reached a terminal state.
///
/// A `translation_requests` row is only a view of its work item. An automatic
/// enqueue that re-created a request for a terminal work item, or a lost
/// finalization, leaves that view at `queued`/`running` after the work item is
/// `completed`/`failed`. Those rows can never be claimed, yet they inflate the
/// queue counters and the admin request list.
///
/// This repair is idempotent, performs no provider call, never rewrites attempt
/// or LLM history, and skips any work item that still has a queued or running
/// `translation.generate` task. Only polished-reading (`_smart`) request rows
/// are mirrored; retired translation kinds are never touched.
pub(crate) async fn reconcile_terminal_translation_requests(pool: &PgPool) -> anyhow::Result<u64> {
    let updated = sqlx::query(
        r#"
        UPDATE public.translation_requests AS request
        SET status = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN 'completed'
                ELSE 'failed'
            END,
            result_status = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN 'ready'
                WHEN work.result_status = 'ready' THEN 'error'
                ELSE COALESCE(work.result_status, 'error')
            END,
            title_zh = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN work.title_zh
                ELSE request.title_zh
            END,
            summary_md = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN work.summary_md
                ELSE request.summary_md
            END,
            body_md = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN work.body_md
                ELSE request.body_md
            END,
            error_text = CASE
                WHEN work.status = 'completed' AND work.result_status = 'ready' THEN NULL
                ELSE COALESCE(work.error_text, 'translation work reached a terminal state')
            END,
            finished_at = COALESCE(request.finished_at::timestamptz, now()),
            updated_at = now()
        FROM public.translation_work_items AS work
        WHERE request.work_item_id = work.id
          AND request.kind IN ('release_smart', 'announcement_smart', 'notification_smart')
          AND request.status IN ('queued', 'running')
          AND work.status IN ('completed', 'failed')
          AND NOT EXISTS (
            SELECT 1
            FROM public.job_tasks AS task
            WHERE task.task_type = 'translation.generate'
              AND task.status IN ('queued', 'running')
              AND pg_input_is_valid(task.payload_json, 'jsonb')
              AND task.payload_json::jsonb ->> 'work_item_id' = work.id
          )
        "#,
    )
    .execute(pool)
    .await
    .context("reconcile terminal PostgreSQL translation requests")?;
    Ok(updated.rows_affected())
}

/// Source blocks persisted on the work item when it was enqueued.
///
/// The persisted `source_blocks_json` is either the bare block array or a
/// snapshot object carrying a `source_blocks` array, the same shape the legacy
/// content-processing writer hashed into `source_hash`.
fn persisted_source_blocks(raw: &str) -> Option<Vec<TranslationSourceBlock>> {
    if let Ok(blocks) = serde_json::from_str::<Vec<TranslationSourceBlock>>(raw) {
        return (!blocks.is_empty()).then_some(blocks);
    }
    let value = serde_json::from_str::<Value>(raw).ok()?;
    let blocks =
        serde_json::from_value::<Vec<TranslationSourceBlock>>(value.get("source_blocks")?.clone())
            .ok()?;
    (!blocks.is_empty()).then_some(blocks)
}

/// Target slots persisted on the work item or request.
fn persisted_target_slots(raw: &str) -> Option<Vec<String>> {
    if let Ok(slots) = serde_json::from_str::<Vec<String>>(raw) {
        return (!slots.is_empty()).then_some(slots);
    }
    let value = serde_json::from_str::<Value>(raw).ok()?;
    let slots = serde_json::from_value::<Vec<String>>(value.get("target_slots")?.clone()).ok()?;
    (!slots.is_empty()).then_some(slots)
}

fn default_target_slots(_kind: TargetKind) -> Vec<String> {
    vec!["title_zh".to_owned(), "summary_md".to_owned()]
}

/// Execute one `translation.generate` work item enqueued by
/// `return_mode=task_id`.
///
/// The work item, its request and dedupe key are written when the task is
/// enqueued, so the worker opens a new attempt on that same work item instead
/// of creating a second request. The prompt is built from the work item's
/// persisted `source_blocks_json` (metadata, title, body_markdown), so content
/// edited after enqueue is still polished from the snapshot its `source_hash`
/// was computed for. Model calls flow through [`AuditRecorder`], which writes
/// the same `llm_calls`, `llm_call_events` and `translation_attempt_llm_calls`
/// rows as the global content worker.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn translate_work_item_for_task(
    pool: &PgPool,
    http: &Client,
    ai: &AiConfig,
    parent_task_id: &str,
    parent_task_type: &str,
    work_item_id: &str,
    request_id: Option<&str>,
    source: &str,
) -> anyhow::Result<TaskTranslationOutcome> {
    let row = sqlx::query(
        "SELECT scope_user_id, kind, variant, entity_id, status, source_blocks_json, target_slots_json FROM public.translation_work_items WHERE id = $1",
    )
    .bind(work_item_id)
    .fetch_optional(pool)
    .await
    .context("load PostgreSQL content work item")?
    .ok_or_else(|| anyhow!("content work item is missing or already finished"))?;
    let status: String = row.try_get("status")?;
    if status != "queued" && status != "running" {
        return Err(anyhow!("content work item is missing or already finished"));
    }
    let user_id: String = row.try_get("scope_user_id")?;
    let work_kind: String = row.try_get("kind")?;
    let work_kind = work_kind.trim().to_owned();
    let variant: String = row.try_get("variant")?;
    let entity_id: String = row.try_get("entity_id")?;
    let source_blocks_json: String = row.try_get("source_blocks_json")?;
    let target_slots_json: String = row.try_get("target_slots_json")?;

    // Prefer the request written by the enqueue, falling back to the newest
    // request of the work item when the payload carries no usable id.
    let request_row = sqlx::query(
        "SELECT id, kind FROM public.translation_requests WHERE work_item_id = $1 ORDER BY (id = $2) DESC NULLS LAST, created_at DESC, id DESC LIMIT 1",
    )
    .bind(work_item_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .context("load PostgreSQL content request")?;
    let (request_id, request_kind) = match request_row {
        Some(row) => (
            Some(row.try_get::<String, _>("id")?),
            Some(row.try_get::<String, _>("kind")?.trim().to_owned()),
        ),
        None => (None, None),
    };
    let Some(smart_kind) = task_target_kind(&work_kind, request_kind.as_deref()) else {
        return Err(anyhow!("unsupported content work kind: {work_kind}"));
    };
    let target = smart_target_from_persisted(
        &source_blocks_json,
        &target_slots_json,
        &variant,
        smart_kind,
    );
    let now = Utc::now();
    let models = match route_models(pool, ai.model.as_str()).await {
        Ok(models) => models,
        Err(failure) => {
            fail_request_before_attempt(
                pool,
                work_item_id,
                request_id.as_deref(),
                &failure.message,
                now,
            )
            .await?;
            return Err(anyhow!("{}", failure.message));
        }
    };
    // No configured model at all is a configuration failure, not something to
    // wait for: parking would hide the misconfiguration behind a backoff.
    if models.is_empty() {
        let message = "no model is configured for polishing";
        fail_request_before_attempt(pool, work_item_id, request_id.as_deref(), message, now)
            .await?;
        return Err(anyhow!("{message}"));
    }
    let candidates = match session_candidates_from(pool, &models, now).await {
        Ok(candidates) => candidates,
        Err(error) => {
            fail_request_before_attempt(
                pool,
                work_item_id,
                request_id.as_deref(),
                &error.to_string(),
                now,
            )
            .await?;
            return Err(error);
        }
    };
    let owner = crate::postgres_llm_sessions::SessionOwner::task(parent_task_id, work_item_id);
    let session = match crate::postgres_llm_sessions::acquire(pool, &candidates, owner, now).await {
        Ok(session) => session,
        Err(error) => {
            fail_request_before_attempt(
                pool,
                work_item_id,
                request_id.as_deref(),
                &error.to_string(),
                now,
            )
            .await?;
            return Err(error);
        }
    };
    let Some(session) = session else {
        return Err(crate::postgres_worker::AwaitingSession {
            retry_after: chrono::Duration::seconds(
                crate::postgres_llm_sessions::SESSION_WAIT_BACKOFF_SECONDS,
            ),
        }
        .into());
    };
    // A failure before the attempt starts must still release the slot: nothing
    // else rewrites a running session row.
    let scope = match async {
        let mut tx = pool.begin().await.context("begin PostgreSQL polishing")?;
        let attempt_no = start_attempt(
            &mut tx,
            work_item_id,
            request_id.as_deref(),
            &user_id,
            smart_kind,
            &target.variant,
            &entity_id,
            now,
        )
        .await
        .context("start PostgreSQL polishing attempt")?;
        tx.commit().await.context("commit PostgreSQL polishing")?;
        Ok::<_, anyhow::Error>(RequestScope {
            request_id: request_id.clone(),
            work_item_id: work_item_id.to_owned(),
            variant: target.variant.clone(),
            attempt_no,
        })
    }
    .await
    {
        Ok(scope) => scope,
        Err(error) => {
            // Closing is best effort here: the attempt never started, and the
            // close error must not replace the failure that caused it.
            if let Err(close_error) =
                crate::postgres_llm_sessions::finish(pool, &session.id, "failed", Utc::now()).await
            {
                tracing::warn!(%close_error, session_id = %session.id, "closing the polishing session failed");
            }
            return Err(error);
        }
    };
    let mut audit = audit_recorder(
        pool,
        http,
        ai,
        source,
        &user_id,
        work_item_id,
        scope.attempt_no,
        Some((parent_task_id, parent_task_type)),
        session.clone(),
    );
    let result = run_polish(&mut audit, &target).await;
    let call_ids_json = serde_json::to_string(&audit.call_ids).unwrap_or_else(|_| "[]".to_owned());
    let now = Utc::now();
    // One close point for every exit below, so a failed attempt cannot leak its
    // slot into the next one. The close is best effort: a transient error here
    // must not discard a produced result or strand the request in `running`,
    // which nothing reconciles afterwards.
    if let Err(error) = crate::postgres_llm_sessions::finish(
        pool,
        &session.id,
        if result.is_ok() {
            "succeeded"
        } else {
            "failed"
        },
        now,
    )
    .await
    {
        tracing::warn!(%error, session_id = %session.id, "closing the polishing session failed");
    }
    match result {
        Ok((title, summary)) => {
            finish_request(
                pool,
                &user_id,
                smart_kind,
                &entity_id,
                &scope,
                AttemptOutcome {
                    result_status: "ready",
                    title: title.as_deref(),
                    summary: summary.as_deref(),
                    error_code: None,
                    error_summary: None,
                    retry_eligible: false,
                },
                &call_ids_json,
                now,
            )
            .await
            .context("persist PostgreSQL polishing result")?;
            Ok(TaskTranslationOutcome {
                status: "ready",
                error: None,
            })
        }
        Err(failure) => {
            // A response the request budget cut short is a truncation, not an
            // empty answer: record the outcome the content worker uses instead
            // of the provider's `empty_content` class.
            let truncated = failure.is_length_truncated();
            let error_summary = if truncated {
                "polish output was truncated".to_owned()
            } else {
                failure.message.clone()
            };
            finish_request(
                pool,
                &user_id,
                smart_kind,
                &entity_id,
                &scope,
                AttemptOutcome {
                    result_status: "error",
                    title: None,
                    summary: None,
                    error_code: Some(polish_failure_code(&failure)),
                    error_summary: Some(error_summary.as_str()),
                    retry_eligible: failure.class.is_recoverable(),
                },
                &call_ids_json,
                now,
            )
            .await
            .context("persist PostgreSQL polishing failure")?;
            Ok(TaskTranslationOutcome {
                status: "error",
                error: Some(failure.message),
            })
        }
    }
}
/// Terminal result of [`translate_work_item_for_task`].
#[derive(Debug, Clone)]
pub(crate) struct TaskTranslationOutcome {
    /// `ready` when the work item holds a polished result, otherwise `error`.
    pub status: &'static str,
    /// Failure text for any status other than `ready`.
    pub error: Option<String>,
}

/// Map a persisted smart work item back to the kind that enqueued it.
///
/// The work item kind is authoritative; the request kind covers callers that
/// only preserved the route-level spelling.
fn task_target_kind(work_kind: &str, request_kind: Option<&str>) -> Option<TargetKind> {
    smart_target_kind(work_kind).or_else(|| request_kind.and_then(smart_target_kind))
}

fn smart_target_kind(kind: &str) -> Option<TargetKind> {
    match kind {
        "release_smart" => Some(TargetKind::Release),
        "announcement_smart" => Some(TargetKind::Announcement),
        "notification_smart" => Some(TargetKind::Notification),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Polishing prompt
// ---------------------------------------------------------------------------

fn smart_target_from_persisted(
    source_blocks_json: &str,
    target_slots_json: &str,
    variant: &str,
    kind: TargetKind,
) -> Target {
    let blocks = persisted_source_blocks(source_blocks_json).unwrap_or_default();
    let target_slots =
        persisted_target_slots(target_slots_json).unwrap_or_else(|| default_target_slots(kind));
    Target {
        variant: variant.to_owned(),
        source_blocks: blocks,
        target_slots,
    }
}

/// The error code one failed polish attempt records.
///
/// A response the request budget cut short is a truncation rather than an empty
/// answer, so it carries the outcome name the content worker already uses
/// instead of the provider's `empty_content` class.
fn polish_failure_code(failure: &LlmFailure) -> &'static str {
    if failure.is_length_truncated() {
        "output_truncated"
    } else {
        failure.class.as_str()
    }
}

async fn run_polish(
    audit: &mut AuditRecorder<'_>,
    target: &Target,
) -> Result<(Option<String>, Option<String>), LlmFailure> {
    let wants_title = target.target_slots.iter().any(|slot| slot == "title_zh");
    let wants_body = target
        .target_slots
        .iter()
        .any(|slot| slot == "body_md" || slot == "summary_md");
    if !wants_title && !wants_body {
        return Err(LlmFailure::empty_content());
    }
    let prompt = serde_json::json!({
        "source_blocks": target.source_blocks,
        "target_slots": target.target_slots,
        "instruction": "polish the source into a readable Chinese version; preserve facts, links, code, and Markdown structure; do not translate literally",
    })
    .to_string();
    let raw = match audit
        .complete("primary", SMART_POLISH_SYSTEM, &prompt, POLISH_MAX_TOKENS)
        .await
    {
        Ok(raw) => raw,
        // A response the request budget cut short is a capacity problem, not a
        // model defect: retry once at the larger budget before reporting an
        // empty answer, the same way the content walk does.
        Err(failure) if failure.is_length_truncated() => {
            audit
                .complete(
                    "length_recovery",
                    SMART_POLISH_SYSTEM,
                    &prompt,
                    POLISH_LENGTH_RECOVERY_MAX_TOKENS,
                )
                .await?
        }
        Err(failure) => return Err(failure),
    };
    let (title, summary) = parse_json_translation(&raw);
    let title = title
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let summary = summary
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let source_has_body = target
        .source_blocks
        .iter()
        .any(|block| block.slot == "body_markdown" && !block.text.trim().is_empty());
    let title_missing = wants_title && title.is_none();
    let body_missing = wants_body && source_has_body && summary.is_none();
    if title_missing || body_missing || (title.is_none() && summary.is_none()) {
        return Err(LlmFailure::empty_content());
    }
    Ok((
        wants_title.then_some(title).flatten(),
        wants_body.then_some(summary).flatten(),
    ))
}

/// Parse the model JSON contract, tolerating fenced code blocks and prose.
fn parse_json_translation(raw: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    let candidate = if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let after = after.trim_start_matches(|ch: char| ch.is_ascii_alphabetic());
        after.split("```").next().map(str::trim).unwrap_or(trimmed)
    } else {
        trimmed
    };
    let slice = match (candidate.find('{'), candidate.rfind('}')) {
        (Some(start), Some(end)) if end > start => &candidate[start..=end],
        _ => return (None, None),
    };
    let Ok(value) = serde_json::from_str::<Value>(slice) else {
        return (None, None);
    };
    let string_field = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .find_map(|name| value.get(*name).and_then(Value::as_str))
            .map(|field| field.replace("\\n", "\n"))
    };
    (
        string_field(&["title_zh", "title", "title_cn"]),
        string_field(&["summary_md", "summary", "body_md", "body", "summary_zh"]),
    )
}

// ---------------------------------------------------------------------------
// Audited LLM calls
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct LlmFailure {
    pub(crate) class: crate::llm_contract::LlmFailureClass,
    pub(crate) message: String,
    /// Why the upstream refused, when the raw body says something the failure
    /// class cannot: `quota` and `credential` both land in the configuration
    /// class, and only the credential one parks a model. The worker records this
    /// on the attempt event so a later sweep can tell them apart; it is not part
    /// of the class mapping.
    pub(crate) disposition: Option<&'static str>,
    /// The upstream `finish_reason` of a response that carried no usable
    /// content. `length` means the provider stopped at the request budget
    /// before writing content, which is truncation rather than an empty answer.
    pub(crate) finish_reason: Option<String>,
}

impl LlmFailure {
    /// Whether the provider stopped at the request budget before emitting
    /// content, which the content worker recovers as truncation.
    pub(crate) fn is_length_truncated(&self) -> bool {
        self.finish_reason.as_deref() == Some("length")
    }

    fn empty_content() -> Self {
        let class = crate::llm_contract::LlmFailureClass::EmptyContent;
        Self {
            class,
            message: class.safe_message().to_owned(),
            disposition: None,
            finish_reason: None,
        }
    }

    fn transient() -> Self {
        let class = crate::llm_contract::LlmFailureClass::Transient;
        Self {
            class,
            message: class.safe_message().to_owned(),
            disposition: None,
            finish_reason: None,
        }
    }

    fn configuration() -> Self {
        let class = crate::llm_contract::LlmFailureClass::Configuration;
        Self {
            class,
            message: class.safe_message().to_owned(),
            disposition: None,
            finish_reason: None,
        }
    }
}

/// Build the failure for a provider response that carried no usable content.
///
/// The upstream `finish_reason` is retained: `length` means the provider stopped
/// at the request budget (reasoning models spend it before writing content), and
/// the content worker must treat that as truncation instead of an empty answer.
fn missing_content_failure(body: &Value) -> LlmFailure {
    LlmFailure {
        finish_reason: body
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
        ..LlmFailure::empty_content()
    }
}

impl std::fmt::Display for LlmFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LlmFailure {}

/// Routing bounds mirrored from `ai::LlmScheduler`: one logical call tries at
/// most eight upstream requests, each candidate twice for transient or
/// rate-limited failures, and a failing candidate rests on a per-model
/// exponential backoff.
const ROUTE_MAX_UPSTREAM_ATTEMPTS: usize = 8;
const ROUTE_ATTEMPTS_PER_MODEL: usize = 2;
/// The first three consecutive failures rest for ten seconds each; after that
/// the delay doubles from one minute, capped at half an hour.
const MODEL_BACKOFF_FAST_SECONDS: i64 = 10;
const MODEL_BACKOFF_FAST_FAILURES: i64 = 3;
const MODEL_BACKOFF_SLOW_BASE_SECONDS: i64 = 60;
const MODEL_BACKOFF_MAX_SECONDS: i64 = 30 * 60;

fn model_backoff_seconds(consecutive_failures: i64) -> i64 {
    if consecutive_failures <= MODEL_BACKOFF_FAST_FAILURES {
        return MODEL_BACKOFF_FAST_SECONDS;
    }
    let doublings = (consecutive_failures - MODEL_BACKOFF_FAST_FAILURES - 1).min(20);
    MODEL_BACKOFF_SLOW_BASE_SECONDS
        .saturating_mul(1_i64 << doublings)
        .min(MODEL_BACKOFF_MAX_SECONDS)
}

/// Old releases wrote a 24-hour credential park. Clamp any future cooldown to
/// the current policy cap when health is loaded, so an upgrade cannot keep a
/// model out of routing for a day.
pub(crate) fn clamp_model_cooldown(until: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    until.min(now + chrono::Duration::seconds(MODEL_BACKOFF_MAX_SECONDS))
}

#[derive(Debug, Clone, Default)]
struct ModelRouteHealth {
    cooldown_until: Option<DateTime<Utc>>,
}

/// Read the administrator-ordered model list. `AI_MODEL` is retained only as
/// the runtime fallback when the persisted list is empty.
async fn route_models(pool: &PgPool, fallback_model: &str) -> Result<Vec<String>, LlmFailure> {
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT llm_models_json FROM public.admin_runtime_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "failed to read PostgreSQL LLM routing settings");
        LlmFailure::transient()
    })?;
    let parsed = match raw {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<Vec<String>>(&raw).map_err(|error| {
                tracing::warn!(%error, "failed to parse PostgreSQL LLM routing settings");
                LlmFailure::configuration()
            })?
        }
        Some(_) => Vec::new(),
        None => {
            tracing::warn!("PostgreSQL LLM routing settings row is missing");
            return Err(LlmFailure::configuration());
        }
    };
    let mut models = crate::admin_runtime::normalize_llm_models(parsed);
    if models.is_empty() {
        let fallback = fallback_model.trim();
        if !fallback.is_empty() {
            models.push(fallback.to_owned());
        }
    }
    Ok(models)
}

async fn load_route_health(pool: &PgPool) -> Result<HashMap<String, ModelRouteHealth>, LlmFailure> {
    let rows = sqlx::query("SELECT model, cooldown_until FROM public.llm_model_health")
        .fetch_all(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "failed to read PostgreSQL LLM model health");
            LlmFailure::transient()
        })?;
    let mut health = HashMap::new();
    for row in rows {
        let model = row.try_get::<String, _>("model").map_err(|error| {
            tracing::warn!(%error, "failed to decode PostgreSQL LLM model health");
            LlmFailure::transient()
        })?;
        let cooldown_until = row
            .try_get::<Option<DateTime<Utc>>, _>("cooldown_until")
            .map_err(|error| {
                tracing::warn!(%error, "failed to decode PostgreSQL LLM model health");
                LlmFailure::transient()
            })?;
        let cooldown_until = cooldown_until.map(|until| clamp_model_cooldown(until, Utc::now()));
        health.insert(model, ModelRouteHealth { cooldown_until });
    }
    Ok(health)
}

fn health_for_model<'a>(
    health: &'a HashMap<String, ModelRouteHealth>,
    model: &str,
) -> Option<&'a ModelRouteHealth> {
    let normalized = model.trim().to_ascii_lowercase();
    health
        .get(model)
        .or_else(|| health.get(normalized.as_str()))
}

/// Models a new session may be granted on, in administrator order.
///
/// Shared by both session owners: the route being attempted, minus the models
/// the health gate is holding back. "Which model may I use" is decided in one
/// place, so a session only falls through to a later model when the earlier
/// ones are cooling down.
pub(crate) async fn session_candidates_from(
    pool: &PgPool,
    models: &[String],
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<String>> {
    let health = load_route_health(pool)
        .await
        .map_err(|failure| anyhow!("{}", failure.message))?;
    Ok(route_candidates(models, &health, now))
}

/// Order candidates by administrator order.
///
/// A model in a future backoff is not a candidate, not even as a last resort:
/// backoff is a hard gate, and an empty result means a provider request must
/// not be issued until the earliest backoff expires.
fn route_candidates(
    models: &[String],
    health: &HashMap<String, ModelRouteHealth>,
    now: DateTime<Utc>,
) -> Vec<String> {
    models
        .iter()
        .filter(|model| {
            health_for_model(health, model)
                .and_then(|state| state.cooldown_until)
                .is_none_or(|until| until <= now)
        })
        .cloned()
        .collect()
}

/// Size chunks for the smallest context among the currently usable candidates
/// so a fallback model cannot receive a request larger than its input limit.
async fn record_model_failure(
    pool: &PgPool,
    model: &str,
    class: crate::llm_contract::LlmFailureClass,
) {
    record_model_health(pool, model, class).await;
}

/// Read the administrator-ordered model list for a caller outside this module.
pub(crate) async fn route_models_for_runtime(
    pool: &PgPool,
    fallback_model: &str,
) -> Result<Vec<String>, LlmFailure> {
    route_models(pool, fallback_model).await
}

/// The route a fresh attempt would take, and the models that can serve it now.
///
/// The persisted route is what an attempt snapshots and fingerprints. The
/// callable subset applies the same health view the execution path uses
/// ([`route_candidates`]), so a caller can tell "the administrator configured
/// models" apart from "an attempt right now can reach a provider". Per-model
/// backoff lives only in `llm_model_health`, so reading the persisted list alone
/// cannot answer the second question.
pub(crate) struct AttemptRoute {
    /// The administrator-ordered persisted route, including the runtime model
    /// fallback. This is the route an attempt is bound to.
    pub(crate) models: Vec<String>,
    /// The models a fresh attempt could call now: routed models outside their
    /// backoff. Empty means every routed model is backing off, so an attempt
    /// would fail without issuing any provider request.
    pub(crate) callable: Vec<String>,
}

/// Read the route a fresh attempt would use together with its callable models.
pub(crate) async fn attempt_route_for_runtime(
    pool: &PgPool,
    fallback_model: &str,
) -> Result<AttemptRoute, LlmFailure> {
    let models = route_models(pool, fallback_model).await?;
    let health = load_route_health(pool).await?;
    let callable = route_candidates(&models, &health, Utc::now());
    Ok(AttemptRoute { models, callable })
}

async fn record_model_health(
    pool: &PgPool,
    model: &str,
    class: crate::llm_contract::LlmFailureClass,
) {
    if model.trim().is_empty() {
        return;
    }
    let now = Utc::now();
    let result = async {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO public.llm_model_health (model, relevant_failure_count, created_at, updated_at) VALUES ($1, 0, $2, $2) ON CONFLICT (model) DO NOTHING",
        )
        .bind(model)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(
            "SELECT relevant_failure_count::bigint FROM public.llm_model_health WHERE model = $1 FOR UPDATE",
        )
        .bind(model)
        .fetch_one(&mut *tx)
        .await?;
        let previous_count = row.try_get::<i64, _>("relevant_failure_count").unwrap_or(0);
        let count = previous_count.saturating_add(1);
        let cooldown_until = now + chrono::Duration::seconds(model_backoff_seconds(count));
        sqlx::query(
            "UPDATE public.llm_model_health SET relevant_failure_count = $2, window_started_at = NULL, cooldown_until = $3, last_failure_class = $4, last_failure_at = $5, updated_at = $5 WHERE model = $1",
        )
        .bind(model)
        .bind(count)
        .bind(cooldown_until)
        .bind(class.as_str())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, model, "failed to persist PostgreSQL model route health");
    }
}

/// A model success ends its consecutive-failure run and clears its backoff.
async fn record_model_success(pool: &PgPool, model: &str) {
    if model.trim().is_empty() {
        return;
    }
    let result = sqlx::query(
        "UPDATE public.llm_model_health SET relevant_failure_count = 0, window_started_at = NULL, cooldown_until = NULL, updated_at = $2 WHERE model = $1",
    )
    .bind(model)
    .bind(Utc::now())
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, model, "failed to persist PostgreSQL model route success");
    }
}

struct AuditRecorder<'a> {
    pool: &'a PgPool,
    http: &'a Client,
    ai: &'a AiConfig,
    source: &'a str,
    requested_by: &'a str,
    work_item_id: &'a str,
    attempt_no: i32,
    parent_task_id: Option<String>,
    parent_task_type: Option<String>,
    session: crate::postgres_llm_sessions::SessionGrant,
    call_ids: Vec<String>,
    ordinal: i64,
}

/// Build an audit recorder for one translation attempt.
#[allow(clippy::too_many_arguments)]
fn audit_recorder<'a>(
    pool: &'a PgPool,
    http: &'a Client,
    ai: &'a AiConfig,
    source: &'a str,
    requested_by: &'a str,
    work_item_id: &'a str,
    attempt_no: i32,
    parent: Option<(&str, &str)>,
    session: crate::postgres_llm_sessions::SessionGrant,
) -> AuditRecorder<'a> {
    AuditRecorder {
        pool,
        http,
        ai,
        source,
        requested_by,
        work_item_id,
        attempt_no,
        parent_task_id: parent.map(|(task_id, _)| task_id.to_owned()),
        parent_task_type: parent.map(|(_, task_type)| task_type.to_owned()),
        session,
        call_ids: Vec::new(),
        ordinal: 0,
    }
}

struct CallAudit {
    status: &'static str,
    model: String,
    provider_request_id: Option<String>,
    provider_http_status: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    total_tokens: Option<i64>,
    finish_reason: Option<String>,
    failure_class: Option<&'static str>,
    error_text: Option<String>,
    response_text: Option<String>,
    duration_ms: i64,
}

impl AuditRecorder<'_> {
    async fn complete(
        &mut self,
        stage: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<String, LlmFailure> {
        // The session fixed the model when it was granted. An attempt never
        // changes model, not even to a configured fallback: the whole
        // conversation has to come from one model for its audit to be
        // attributable.
        let models = vec![self.session.model.clone()];
        let candidates = models.clone();
        let mut remaining = ROUTE_MAX_UPSTREAM_ATTEMPTS;
        let mut last_failure: Option<LlmFailure> = None;
        for (candidate_index, model) in candidates.into_iter().enumerate() {
            let fallback_count = i64::try_from(candidate_index).unwrap_or(i64::MAX);
            let mut retry_class: Option<crate::llm_contract::LlmFailureClass> = None;
            for model_attempt in 0..ROUTE_ATTEMPTS_PER_MODEL {
                if remaining == 0 {
                    break;
                }
                remaining -= 1;
                let call_id = local_id::generate_local_id();
                let ordinal = self.ordinal;
                self.ordinal += 1;
                let prompt_text = truncate_chars(&format!("{system}\n\n{user}"), 8_000);
                let inserted = insert_call(
                    self.pool,
                    &call_id,
                    self.source,
                    model.as_str(),
                    Some(self.requested_by),
                    self.parent_task_id.as_deref(),
                    self.parent_task_type.as_deref(),
                    Some(self.session.id.as_str()),
                    max_tokens,
                    &prompt_text,
                    &json!([
                        {"role": "system", "content": system},
                        {"role": "user", "content": user},
                    ])
                    .to_string(),
                )
                .await;
                if inserted {
                    self.call_ids.push(call_id.clone());
                    let _ = mark_call_running(self.pool, &call_id).await;
                }

                let started = std::time::Instant::now();
                let outcome = self.invoke(model.as_str(), system, user, max_tokens).await;
                let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);

                let audit = match &outcome {
                    Ok(response) => CallAudit {
                        status: "succeeded",
                        model: response.model.clone(),
                        provider_request_id: response.provider_request_id.clone(),
                        provider_http_status: response.provider_http_status,
                        input_tokens: response.input_tokens,
                        output_tokens: response.output_tokens,
                        total_tokens: response.total_tokens,
                        finish_reason: response.finish_reason.clone(),
                        failure_class: None,
                        error_text: None,
                        response_text: Some(truncate_chars(&response.content, 8_000)),
                        duration_ms,
                    },
                    Err(failure) => CallAudit {
                        status: "failed",
                        model: model.clone(),
                        provider_request_id: None,
                        provider_http_status: failure.http_status,
                        input_tokens: None,
                        output_tokens: None,
                        total_tokens: None,
                        finish_reason: failure.error.finish_reason.clone(),
                        failure_class: Some(failure.error.class.as_str()),
                        error_text: Some(failure.detail.clone()),
                        response_text: None,
                        duration_ms,
                    },
                };
                if inserted {
                    let _ = finalize_call(self.pool, &call_id, &audit, fallback_count).await;
                    let _ = link_attempt_call(
                        self.pool,
                        self.work_item_id,
                        self.attempt_no,
                        &call_id,
                        stage,
                        ordinal,
                    )
                    .await;
                }

                match outcome {
                    Ok(response) => {
                        record_model_success(self.pool, model.as_str()).await;
                        return Ok(response.content);
                    }
                    Err(failure) => {
                        let class = failure.error.class;
                        let http_status = failure.http_status;
                        last_failure = Some(failure.error);
                        if class == crate::llm_contract::LlmFailureClass::Configuration {
                            if is_credential_rejection(http_status) {
                                record_model_failure(self.pool, model.as_str(), class).await;
                            }
                            break;
                        }
                        if class == crate::llm_contract::LlmFailureClass::EmptyContent {
                            retry_class = Some(class);
                            break;
                        }
                        if model_attempt + 1 == ROUTE_ATTEMPTS_PER_MODEL || remaining == 0 {
                            retry_class = Some(class);
                            break;
                        }
                    }
                }
            }
            if let Some(class) = retry_class {
                // A response the request budget cut short is not a model defect:
                // the same model answers when the caller retries at the recovery
                // budget, and a cooldown here would gate that retry out of every
                // model this walk just tried.
                if !last_failure
                    .as_ref()
                    .is_some_and(LlmFailure::is_length_truncated)
                {
                    record_model_failure(self.pool, model.as_str(), class).await;
                }
            }
            if remaining == 0 {
                break;
            }
        }
        Err(last_failure.unwrap_or_else(LlmFailure::transient))
    }

    async fn invoke(
        &self,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<CallResponse, CallFailure> {
        let endpoint = self
            .ai
            .base_url
            .join("chat/completions")
            .map_err(|_| CallFailure {
                error: LlmFailure::configuration(),
                detail: "invalid AI base URL".to_owned(),
                http_status: None,
            })?;
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.ai.api_key)
            .timeout(LLM_CALL_TIMEOUT)
            .json(&json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
                "max_tokens": max_tokens,
                "temperature": 0,
                "stream": false,
            }))
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                return Err(CallFailure {
                    error: LlmFailure::transient(),
                    detail: truncate_chars(&error.to_string(), 200),
                    http_status: None,
                });
            }
        };
        let status = response.status();
        let body_text = response.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);
        if !status.is_success() {
            let detail = body_text.trim();
            let detail = if detail.is_empty() {
                format!("upstream status {}", status.as_u16())
            } else {
                truncate_chars(detail, 200)
            };
            let (class, disposition) =
                classify_upstream_failure_with_reason(status.as_u16(), detail.as_str());
            return Err(CallFailure {
                error: LlmFailure {
                    class,
                    message: class.safe_message().to_owned(),
                    disposition,
                    finish_reason: None,
                },
                detail,
                http_status: Some(i64::from(status.as_u16())),
            });
        }
        let content = body
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let content = match content {
            Some(content) if !content.trim().is_empty() => content,
            _ => {
                return Err(CallFailure {
                    error: missing_content_failure(&body),
                    detail: "ai response missing content".to_owned(),
                    http_status: Some(i64::from(status.as_u16())),
                });
            }
        };
        Ok(CallResponse {
            content,
            model: body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(model)
                .to_owned(),
            provider_request_id: body.get("id").and_then(Value::as_str).map(str::to_owned),
            provider_http_status: Some(i64::from(status.as_u16())),
            input_tokens: body.pointer("/usage/prompt_tokens").and_then(Value::as_i64),
            output_tokens: body
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_i64),
            total_tokens: body.pointer("/usage/total_tokens").and_then(Value::as_i64),
            finish_reason: body
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

struct CallResponse {
    content: String,
    model: String,
    provider_request_id: Option<String>,
    provider_http_status: Option<i64>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    total_tokens: Option<i64>,
    finish_reason: Option<String>,
}

struct CallFailure {
    error: LlmFailure,
    detail: String,
    http_status: Option<i64>,
}

/// Class-only view of the classifier, kept for the class-mapping tests.
#[cfg(test)]
fn classify_upstream_failure(status: u16, detail: &str) -> crate::llm_contract::LlmFailureClass {
    classify_upstream_failure_with_reason(status, detail).0
}

/// The failure class plus why the upstream refused, when the body names a cause
/// the class cannot express.
///
/// `quota` and `credential` both map to the configuration class, but they mean
/// opposite things to recovery: a credential rejection parks the model until an
/// operator saves configuration, while a quota rejection only waits for the
/// allowance to be restored. The class mapping is unchanged; the reason is
/// carried alongside it so the attempt event can record it.
pub(crate) fn classify_upstream_failure_with_reason(
    status: u16,
    detail: &str,
) -> (crate::llm_contract::LlmFailureClass, Option<&'static str>) {
    let lowered = detail.to_ascii_lowercase();
    let model_rejected = lowered.contains("model not found")
        || lowered.contains("invalid_model_error")
        || lowered.contains("insufficient_quota")
        || lowered.contains("model_not_found");
    // Several providers answer an exhausted allowance with 429 rather than 402
    // or a 4xx quota body, so the body is checked before the status.
    let quota = lowered.contains("insufficient_quota")
        || lowered.contains("exceeds tpm/rpm")
        || lowered.contains("quota");
    if status == 429 {
        return (
            crate::llm_contract::LlmFailureClass::RateLimited,
            quota.then_some("quota"),
        );
    }
    if model_rejected || matches!(status, 400..=499) {
        let disposition = if quota {
            Some("quota")
        } else if is_credential_rejection(Some(i64::from(status))) {
            Some("credential")
        } else {
            None
        };
        return (
            crate::llm_contract::LlmFailureClass::Configuration,
            disposition,
        );
    }
    (
        crate::llm_contract::LlmFailureClass::Transient,
        quota.then_some("quota"),
    )
}

fn is_credential_rejection(status: Option<i64>) -> bool {
    matches!(status, Some(401) | Some(403))
}

#[allow(clippy::too_many_arguments)]
async fn insert_call(
    pool: &PgPool,
    call_id: &str,
    source: &str,
    model: &str,
    requested_by: Option<&str>,
    parent_task_id: Option<&str>,
    parent_task_type: Option<&str>,
    session_id: Option<&str>,
    max_tokens: u32,
    prompt_text: &str,
    input_messages_json: &str,
) -> bool {
    let now = Utc::now().to_rfc3339();
    let result = sqlx::query(
        "INSERT INTO public.llm_calls (id, status, source, model, requested_by, parent_task_id, parent_task_type, session_id, max_tokens, attempt_count, scheduler_wait_ms, prompt_text, input_messages_json, created_at, updated_at) VALUES ($1, 'queued', $2, $3, $4, $5, $6, $7, $8, 1, 0, $9, $10, $11, $11)",
    )
    .bind(call_id)
    .bind(source)
    .bind(model)
    .bind(requested_by)
    .bind(parent_task_id)
    .bind(parent_task_type)
    .bind(session_id)
    .bind(i64::from(max_tokens))
    .bind(prompt_text)
    .bind(input_messages_json)
    .bind(&now)
    .execute(pool)
    .await;
    match result {
        Ok(_) => {
            let _ =
                insert_call_event(pool, call_id, "llm.queued", "queued", model, None, &now).await;
            true
        }
        Err(error) => {
            warn!(
                %error,
                call_id,
                source,
                requested_by = requested_by.unwrap_or("none"),
                "PostgreSQL LLM call audit insert failed"
            );
            false
        }
    }
}

async fn mark_call_running(pool: &PgPool, call_id: &str) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339();
    sqlx::query("UPDATE public.llm_calls SET status = 'running', started_at = $1, updated_at = $1 WHERE id = $2")
        .bind(&now)
        .bind(call_id)
        .execute(pool)
        .await?;
    let model = sqlx::query_scalar::<_, String>("SELECT model FROM public.llm_calls WHERE id = $1")
        .bind(call_id)
        .fetch_optional(pool)
        .await?
        .unwrap_or_default();
    insert_call_event(pool, call_id, "llm.running", "running", &model, None, &now).await?;
    Ok(())
}

async fn finalize_call(
    pool: &PgPool,
    call_id: &str,
    audit: &CallAudit,
    fallback_count: i64,
) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE public.llm_calls SET status = $1, model = $2, final_model = $2, provider_request_id = $3, provider_http_status = $4, input_tokens = $5, output_tokens = $6, total_tokens = $7, finish_reason = $8, failure_class = $9, error_text = $10, response_text = $11, duration_ms = $12, fallback_count = $13, recovery_attempt_count = 0, finished_at = $14, updated_at = $14, runtime_owner_id = NULL, lease_heartbeat_at = NULL WHERE id = $15",
    )
    .bind(audit.status)
    .bind(&audit.model)
    .bind(audit.provider_request_id.as_deref())
    .bind(audit.provider_http_status)
    .bind(audit.input_tokens)
    .bind(audit.output_tokens)
    .bind(audit.total_tokens)
    .bind(audit.finish_reason.as_deref())
    .bind(audit.failure_class)
    .bind(audit.error_text.as_deref())
    .bind(audit.response_text.as_deref())
    .bind(audit.duration_ms)
    .bind(fallback_count)
    .bind(&now)
    .bind(call_id)
    .execute(pool)
    .await?;
    let event_type = if audit.status == "succeeded" {
        "llm.succeeded"
    } else {
        "llm.failed"
    };
    insert_call_event(
        pool,
        call_id,
        event_type,
        audit.status,
        &audit.model,
        audit.failure_class,
        &now,
    )
    .await?;
    Ok(())
}

async fn insert_call_event(
    pool: &PgPool,
    call_id: &str,
    event_type: &str,
    status: &str,
    model: &str,
    failure_class: Option<&str>,
    now: &str,
) -> Result<(), sqlx::Error> {
    // Project the audit context from the call row so the event keeps the
    // non-null source/requester fields the LLM audit read model expects.
    sqlx::query(
        "INSERT INTO public.llm_call_events (id, call_id, event_type, status, source, requested_by, parent_task_id, failure_class, model, attempt, payload_json, created_at) SELECT $1, id, $2, $3, source, requested_by, parent_task_id, $4, $5, 1, '{}', $6 FROM public.llm_calls WHERE id = $7",
    )
    .bind(local_id::generate_local_id())
    .bind(event_type)
    .bind(status)
    .bind(failure_class)
    .bind(model)
    .bind(now)
    .bind(call_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn link_attempt_call(
    pool: &PgPool,
    work_item_id: &str,
    attempt_no: i32,
    call_id: &str,
    stage: &str,
    ordinal: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.translation_attempt_llm_calls (id, work_item_id, attempt_no, llm_call_id, stage, ordinal, relation_role, evidence_availability, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, 'available', $8) ON CONFLICT DO NOTHING",
    )
    .bind(local_id::generate_local_id())
    .bind(work_item_id)
    .bind(attempt_no)
    .bind(call_id)
    .bind(stage)
    .bind(ordinal)
    .bind(call_relation_role(stage))
    .bind(Utc::now())
    .execute(pool)
    .await?;
    Ok(())
}

/// The relation role the attempt audit records for one call of this path.
///
/// The polish worker labels its truncation recovery by stage, so the recovery
/// keeps the audit vocabulary the content path already uses instead of passing
/// as the attempt's primary call.
fn call_relation_role(stage: &str) -> &'static str {
    if stage == "length_recovery" {
        "length_recovery"
    } else {
        "primary"
    }
}

/// One logical provider completion with its persisted audit identity.
///
/// Shared by the PostgreSQL translation path and the global content worker so
/// both route models, record `llm_calls` facts and honour model health through
/// the same code instead of a second drifting implementation.
pub(crate) struct AuditedCompletion {
    pub content: String,
    pub call_id: Option<String>,
    pub model: String,
    pub provider_request_id: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub duration_ms: Option<i64>,
    pub finish_reason: Option<String>,
    /// Provider requests issued by this call, so a follow-up call can continue
    /// the admission ordinal sequence instead of colliding with it.
    pub attempts_used: i64,
}

/// Why one audited completion did not produce content.
///
/// Keeping lease loss separate from a provider verdict prevents the worker from
/// recording a provider failure (and spending retry budget) on work another
/// runtime now owns.
#[derive(Debug)]
pub(crate) enum CompletionFailure {
    Provider {
        failure: LlmFailure,
        /// Provider requests this invocation already admitted, so a caller that
        /// issues another call inside the same attempt continues the ordinal
        /// sequence instead of colliding with an admission it already wrote.
        attempts_used: i64,
    },
    LeaseLost,
}

impl CompletionFailure {
    fn from_admission(error: anyhow::Error, attempts_used: i64) -> Self {
        Self::Provider {
            failure: LlmFailure {
                class: crate::llm_contract::LlmFailureClass::Transient,
                message: format!("provider admission failed: {error}"),
                disposition: None,
                finish_reason: None,
            },
            attempts_used,
        }
    }
}

impl std::fmt::Display for CompletionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider { failure, .. } => formatter.write_str(&failure.message),
            Self::LeaseLost => formatter.write_str("content work lease is no longer owned"),
        }
    }
}

impl std::error::Error for CompletionFailure {}

/// Provider admission boundary for a content work attempt.
///
/// Every provider request must renew the live lease and append an admission
/// fact before the upstream call, so an expired or stolen claim cannot issue a
/// new request and the audit graph stays attributable.
pub(crate) struct ContentProviderAdmission<'a> {
    pub pool: &'a PgPool,
    pub work_item_id: &'a str,
    pub attempt_event_id: &'a str,
    pub attempt_no: i64,
    pub lease_owner: &'a str,
    pub source_hash: &'a str,
    pub source_revision_json: &'a str,
    /// First ordinal this admission sequence may use. A second provider call
    /// inside the same attempt (length recovery) continues after the first.
    pub call_ordinal_base: i64,
}

impl ContentProviderAdmission<'_> {
    pub(crate) async fn admit(
        &self,
        call_ordinal: i64,
        relation_role: &str,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let renewed = sqlx::query_scalar::<_, String>(
            "UPDATE public.content_work_items SET lease_expires_at = now() + interval '300 seconds', updated_at = now() WHERE id = $1 AND status = 'running' AND attempt_count = $2 AND lease_owner = $3 AND lease_expires_at::timestamptz > now() RETURNING id",
        )
        .bind(self.work_item_id)
        .bind(i32::try_from(self.attempt_no).unwrap_or(i32::MAX))
        .bind(self.lease_owner)
        .fetch_optional(&mut *tx)
        .await?;
        if renewed.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO public.content_attempt_provider_admissions (id, attempt_event_id, work_item_id, attempt_no, call_ordinal, relation_role, source_hash, source_revision_json, admitted_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now()) ON CONFLICT (attempt_event_id, call_ordinal) DO NOTHING",
        )
        .bind(local_id::generate_local_id())
        .bind(self.attempt_event_id)
        .bind(self.work_item_id)
        .bind(self.attempt_no)
        .bind(call_ordinal)
        .bind(relation_role)
        .bind(self.source_hash)
        .bind(self.source_revision_json)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }
}

/// Run one routed completion and persist every attempt in `llm_calls`.
///
/// Unlike [`AuditRecorder::complete`] this does not link the call into
/// `translation_attempt_llm_calls`; the global content worker owns its own
/// `content_attempt_llm_calls` link so the two work models stay separate.
///
/// Inputs for one audited completion request.
pub(crate) struct CompletionRequest<'a> {
    pub source: &'a str,
    pub requested_by: Option<&'a str>,
    pub parent_task: Option<(&'a str, &'a str)>,
    pub system: &'a str,
    pub user: &'a str,
    pub max_tokens: u32,
    /// The attempt's frozen route. `None` reads the current persisted route.
    pub route_snapshot: Option<&'a [String]>,
    /// Session this call belongs to. The session fixes the model, so a caller
    /// that passes one pins the route it passes as well.
    pub session_id: Option<&'a str>,
    /// Relation role for admission. Contract fallback calls use `fallback`.
    pub role: Option<&'a str>,
}

pub(crate) async fn complete_with_audit(
    pool: &PgPool,
    http: &Client,
    ai: &AiConfig,
    request: CompletionRequest<'_>,
    admission: Option<&ContentProviderAdmission<'_>>,
) -> Result<AuditedCompletion, CompletionFailure> {
    let CompletionRequest {
        source,
        requested_by,
        parent_task: parent,
        system,
        user,
        max_tokens,
        route_snapshot,
        session_id,
        role: role_override,
    } = request;
    // A session fixes its model: when one is supplied its model is the only
    // candidate, whatever route the caller passed.
    let models = match session_id {
        Some(session_id) => {
            let model = sqlx::query_scalar::<_, String>(
                "SELECT model FROM public.llm_sessions WHERE id = $1",
            )
            .bind(session_id)
            .fetch_optional(pool)
            .await
            .map_err(|_| CompletionFailure::Provider {
                failure: LlmFailure::transient(),
                attempts_used: 0,
            })?
            .ok_or_else(|| CompletionFailure::Provider {
                failure: LlmFailure::configuration(),
                attempts_used: 0,
            })?;
            vec![model]
        }
        None => match route_snapshot {
            Some(models) => models.to_vec(),
            None => route_models(pool, ai.model.as_str())
                .await
                .map_err(|failure| CompletionFailure::Provider {
                    failure,
                    attempts_used: 0,
                })?,
        },
    };
    // A granted session already passed the health check; re-filtering it would
    // turn a mid-session cooldown into a configuration failure and park work
    // that `AuditRecorder::complete` would still run on the pinned model.
    let candidates = match session_id {
        Some(_) => models.clone(),
        None => {
            let health =
                load_route_health(pool)
                    .await
                    .map_err(|failure| CompletionFailure::Provider {
                        failure,
                        attempts_used: 0,
                    })?;
            route_candidates(&models, &health, Utc::now())
        }
    };
    if candidates.is_empty() {
        return Err(CompletionFailure::Provider {
            failure: LlmFailure::configuration(),
            attempts_used: 0,
        });
    }
    let parent_task_id = parent.map(|(task_id, _)| task_id);
    let parent_task_type = parent.map(|(_, task_type)| task_type);
    let mut remaining = ROUTE_MAX_UPSTREAM_ATTEMPTS;
    let mut last_failure: Option<LlmFailure> = None;
    let mut call_ordinal = 0_i64;
    for (candidate_index, model) in candidates.into_iter().enumerate() {
        // The configured primary keeps its role even when health filtering
        // promotes another model to the first candidate position.
        let role = role_override.unwrap_or_else(|| {
            if models.first() == Some(&model) {
                "primary"
            } else {
                "fallback"
            }
        });
        let fallback_count = i64::try_from(candidate_index).unwrap_or(i64::MAX);
        let mut retry_class: Option<crate::llm_contract::LlmFailureClass> = None;
        for model_attempt in 0..ROUTE_ATTEMPTS_PER_MODEL {
            if remaining == 0 {
                break;
            }
            remaining -= 1;
            if let Some(admission) = admission {
                let ordinal = admission.call_ordinal_base + call_ordinal;
                if !admission
                    .admit(ordinal, role)
                    .await
                    .map_err(|error| CompletionFailure::from_admission(error, call_ordinal))?
                {
                    return Err(CompletionFailure::LeaseLost);
                }
                call_ordinal += 1;
            }
            let call_id = local_id::generate_local_id();
            let prompt_text = truncate_chars(&format!("{system}\n\n{user}"), 8_000);
            let inserted = insert_call(
                pool,
                &call_id,
                source,
                model.as_str(),
                requested_by,
                parent_task_id,
                parent_task_type,
                session_id,
                max_tokens,
                &prompt_text,
                &json!([
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ])
                .to_string(),
            )
            .await;
            if inserted {
                let _ = mark_call_running(pool, &call_id).await;
            }
            let started = std::time::Instant::now();
            let outcome = invoke_model(http, ai, model.as_str(), system, user, max_tokens).await;
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            let audit = match &outcome {
                Ok(response) => CallAudit {
                    status: "succeeded",
                    model: response.model.clone(),
                    provider_request_id: response.provider_request_id.clone(),
                    provider_http_status: response.provider_http_status,
                    input_tokens: response.input_tokens,
                    output_tokens: response.output_tokens,
                    total_tokens: response.total_tokens,
                    finish_reason: response.finish_reason.clone(),
                    failure_class: None,
                    error_text: None,
                    response_text: Some(truncate_chars(&response.content, 8_000)),
                    duration_ms,
                },
                Err(failure) => CallAudit {
                    status: "failed",
                    model: model.clone(),
                    provider_request_id: None,
                    provider_http_status: failure.http_status,
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                    finish_reason: failure.error.finish_reason.clone(),
                    failure_class: Some(failure.error.class.as_str()),
                    error_text: Some(failure.detail.clone()),
                    response_text: None,
                    duration_ms,
                },
            };
            if inserted {
                let _ = finalize_call(pool, &call_id, &audit, fallback_count).await;
            }
            match outcome {
                Ok(response) => {
                    record_model_success(pool, model.as_str()).await;
                    return Ok(AuditedCompletion {
                        content: response.content,
                        call_id: inserted.then_some(call_id),
                        model: response.model,
                        provider_request_id: response.provider_request_id,
                        input_tokens: response.input_tokens,
                        output_tokens: response.output_tokens,
                        duration_ms: Some(duration_ms),
                        finish_reason: response.finish_reason,
                        attempts_used: call_ordinal,
                    });
                }
                Err(failure) => {
                    let class = failure.error.class;
                    let http_status = failure.http_status;
                    last_failure = Some(failure.error);
                    if class == crate::llm_contract::LlmFailureClass::Configuration {
                        if is_credential_rejection(http_status) {
                            record_model_failure(pool, model.as_str(), class).await;
                        }
                        break;
                    }
                    if class == crate::llm_contract::LlmFailureClass::EmptyContent {
                        retry_class = Some(class);
                        break;
                    }
                    if model_attempt + 1 == ROUTE_ATTEMPTS_PER_MODEL || remaining == 0 {
                        retry_class = Some(class);
                        break;
                    }
                }
            }
        }
        if let Some(class) = retry_class {
            // A response the request budget cut short is not a model defect: the
            // same model answers when the content worker retries at the recovery
            // budget, and a cooldown here would gate that retry out of every model
            // this walk just tried.
            if !last_failure
                .as_ref()
                .is_some_and(LlmFailure::is_length_truncated)
            {
                record_model_failure(pool, model.as_str(), class).await;
            }
        }
        if remaining == 0 {
            break;
        }
    }
    Err(CompletionFailure::Provider {
        failure: last_failure.unwrap_or_else(LlmFailure::transient),
        attempts_used: call_ordinal,
    })
}

async fn invoke_model(
    http: &Client,
    ai: &AiConfig,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> Result<CallResponse, CallFailure> {
    let endpoint = ai
        .base_url
        .join("chat/completions")
        .map_err(|_| CallFailure {
            error: LlmFailure::configuration(),
            detail: "invalid AI base URL".to_owned(),
            http_status: None,
        })?;
    let response = http
        .post(endpoint)
        .bearer_auth(&ai.api_key)
        .timeout(LLM_CALL_TIMEOUT)
        .json(&json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "max_tokens": max_tokens,
            "temperature": 0,
            "stream": false,
        }))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return Err(CallFailure {
                error: LlmFailure::transient(),
                detail: truncate_chars(&error.to_string(), 200),
                http_status: None,
            });
        }
    };
    let status = response.status();
    let body_text = response.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);
    if !status.is_success() {
        let detail = body_text.trim();
        let detail = if detail.is_empty() {
            format!("upstream status {}", status.as_u16())
        } else {
            truncate_chars(detail, 200)
        };
        let (class, disposition) =
            classify_upstream_failure_with_reason(status.as_u16(), detail.as_str());
        return Err(CallFailure {
            error: LlmFailure {
                class,
                message: class.safe_message().to_owned(),
                disposition,
                finish_reason: None,
            },
            detail,
            http_status: Some(i64::from(status.as_u16())),
        });
    }
    let content = body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let content = match content {
        Some(content) if !content.trim().is_empty() => content,
        _ => {
            return Err(CallFailure {
                error: missing_content_failure(&body),
                detail: "ai response missing content".to_owned(),
                http_status: Some(i64::from(status.as_u16())),
            });
        }
    };
    Ok(CallResponse {
        content,
        model: body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(model)
            .to_owned(),
        provider_request_id: body.get("id").and_then(Value::as_str).map(str::to_owned),
        provider_http_status: Some(i64::from(status.as_u16())),
        input_tokens: body.pointer("/usage/prompt_tokens").and_then(Value::as_i64),
        output_tokens: body
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_i64),
        total_tokens: body.pointer("/usage/total_tokens").and_then(Value::as_i64),
        finish_reason: body
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    raw.chars().take(max_chars).collect()
}

// ---------------------------------------------------------------------------
// Validation and responses
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{
        AuditRecorder, ModelRouteHealth, TargetKind, audit_recorder, classify_upstream_failure,
        is_credential_rejection, load_route_health, model_backoff_seconds, record_model_failure,
        record_model_success, route_candidates, route_models, run_polish,
        smart_target_from_persisted, start_attempt, task_target_kind,
    };

    /// A polish failure before any attempt exists must still land on the
    /// request and work item: otherwise the request stays `queued` and cannot
    /// be retried.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_pre_attempt_failure_fails_the_request() -> anyhow::Result<()> {
        let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
        let admin = sqlx::PgPool::connect(&admin_url).await?;
        let database = format!("pre_attempt_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = sqlx::PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.translation_work_items(id text PRIMARY KEY, status text NOT NULL, result_status text, error_text text, finished_at timestamptz, updated_at timestamptz);
                CREATE TABLE public.translation_requests(id text PRIMARY KEY, status text NOT NULL, result_status text, error_text text, finished_at timestamptz, updated_at timestamptz);
                INSERT INTO public.translation_work_items(id, status) VALUES ('w1', 'queued'), ('w2', 'completed');
                INSERT INTO public.translation_requests(id, status) VALUES ('r1', 'queued'), ('r2', 'completed');
                "#,
            )
            .execute(&pool)
            .await?;
            let now = chrono::Utc::now();
            super::fail_request_before_attempt(&pool, "w1", Some("r1"), "no model", now).await?;
            super::fail_request_before_attempt(&pool, "w2", Some("r2"), "late", now).await?;
            let states = sqlx::query_as::<_, (String, Option<String>, String, Option<String>)>(
                "SELECT w.status, w.error_text, r.status, r.error_text FROM public.translation_work_items w JOIN public.translation_requests r ON r.id = CASE w.id WHEN 'w1' THEN 'r1' ELSE 'r2' END ORDER BY w.id",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                states[0],
                ("failed".to_owned(), Some("no model".to_owned()), "failed".to_owned(), Some("no model".to_owned()))
            );
            assert_eq!(
                states[1],
                ("completed".to_owned(), None, "completed".to_owned(), None),
                "a terminal row keeps its state"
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
    fn polish_failure_code_labels_a_budget_truncation() {
        let truncated = super::LlmFailure {
            class: crate::llm_contract::LlmFailureClass::EmptyContent,
            message: crate::llm_contract::AI_RESPONSE_MISSING_CONTENT_ERROR.to_owned(),
            disposition: None,
            finish_reason: Some("length".to_owned()),
        };
        assert_eq!(
            super::polish_failure_code(&truncated),
            "output_truncated",
            "a response the budget cut short is a truncation, not an empty answer"
        );
        let stopped = super::LlmFailure {
            class: crate::llm_contract::LlmFailureClass::EmptyContent,
            message: crate::llm_contract::AI_RESPONSE_MISSING_CONTENT_ERROR.to_owned(),
            disposition: None,
            finish_reason: Some("stop".to_owned()),
        };
        assert_eq!(super::polish_failure_code(&stopped), "empty_content");
    }

    #[test]
    fn missing_content_failure_carries_the_upstream_finish_reason() {
        let truncated = serde_json::json!({
            "choices": [{"message": {"content": ""}, "finish_reason": "length"}]
        });
        let failure = super::missing_content_failure(&truncated);
        assert!(failure.is_length_truncated());
        assert_eq!(failure.finish_reason.as_deref(), Some("length"));

        let stopped = serde_json::json!({
            "choices": [{"message": {"content": ""}, "finish_reason": "stop"}]
        });
        assert!(!super::missing_content_failure(&stopped).is_length_truncated());
    }

    type LlmCallAuditRow = (
        String,
        String,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
    );

    /// One audited call reduced to the fields the session assertions compare:
    /// status, model, fallback count, failure class and owning session.
    type AuditedCallSummary = (String, String, i64, Option<String>, Option<String>);

    #[test]
    fn smart_kinds_route_to_the_polish_target() {
        assert_eq!(
            task_target_kind("release_smart", Some("release_smart")),
            Some(TargetKind::Release)
        );
        assert_eq!(
            task_target_kind("announcement_smart", Some("announcement_smart")),
            Some(TargetKind::Announcement)
        );
        assert_eq!(
            task_target_kind("notification_smart", None),
            Some(TargetKind::Notification)
        );
        assert_eq!(
            task_target_kind("release_detail", Some("release_detail")),
            None
        );
    }

    #[test]
    fn smart_target_uses_persisted_source_blocks() {
        let blocks = serde_json::json!([
            {"slot": "metadata", "text": "acme/rocket\nv1.0.0"},
            {"slot": "title", "text": "v1.0.0"},
            {"slot": "body_markdown", "text": "## Changes\n- faster"}
        ])
        .to_string();
        let target = smart_target_from_persisted(
            &blocks,
            &serde_json::json!(["title_zh", "summary_md"]).to_string(),
            "feed_card",
            TargetKind::Release,
        );
        assert_eq!(target.variant, "feed_card");
        assert_eq!(target.source_blocks.len(), 3);
        assert_eq!(target.target_slots, vec!["title_zh", "summary_md"]);
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_start_attempt_accepts_imported_text_timestamps_and_bigint_attempt_no()
    -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("translate_attempt_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE translation_work_items(id text PRIMARY KEY,status text NOT NULL,started_at text,updated_at text NOT NULL);
                CREATE TABLE translation_requests(id text PRIMARY KEY,status text NOT NULL,started_at text,updated_at text NOT NULL);
                CREATE TABLE translation_attempt_events(id text PRIMARY KEY,work_item_id text NOT NULL,request_id text,scope_user_id text NOT NULL,kind text NOT NULL,variant text NOT NULL,entity_id text NOT NULL,target_lang text NOT NULL,attempt_no bigint NOT NULL,trigger text NOT NULL,event_type text NOT NULL,result_status text,error_code text,error_summary text,failure_class text,retry_eligible bigint NOT NULL DEFAULT 0,next_retry_at text,llm_call_ids_json text NOT NULL DEFAULT '[]',created_at text NOT NULL,UNIQUE(work_item_id,attempt_no,event_type));
                "#,
            )
            .execute(&pool)
            .await?;
            let now = chrono::Utc::now();
            sqlx::query(
                "INSERT INTO translation_work_items(id,status,started_at,updated_at) VALUES('work-a','queued',NULL,$1)",
            )
            .bind(now)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO translation_requests(id,status,started_at,updated_at) VALUES('request-a','queued',NULL,$1)",
            )
            .bind(now)
            .execute(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            let attempt_no = start_attempt(
                &mut tx,
                "work-a",
                Some("request-a"),
                "user-a",
                TargetKind::Release,
                "smart",
                "release-a",
                now,
            )
            .await?;
            tx.commit().await?;
            assert_eq!(attempt_no, 1);
            let events: Vec<(String, String)> = sqlx::query_as(
                "SELECT event_type,id FROM translation_attempt_events WHERE work_item_id='work-a' ORDER BY event_type",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].0, "attempt_queued");
            assert_eq!(events[1].0, "attempt_started");
            assert!(events.iter().all(|(_, id)| !id.is_empty()));
            let work_status: String =
                sqlx::query_scalar("SELECT status FROM translation_work_items WHERE id='work-a'")
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(work_status, "running");
            let request_status: String =
                sqlx::query_scalar("SELECT status FROM translation_requests WHERE id='request-a'")
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(request_status, "running");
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

    #[test]
    fn model_backoff_schedule_uses_fast_retries_then_exponential_cap() {
        assert_eq!(model_backoff_seconds(1), 10);
        assert_eq!(model_backoff_seconds(2), 10);
        assert_eq!(model_backoff_seconds(3), 10);
        assert_eq!(model_backoff_seconds(4), 60);
        assert_eq!(model_backoff_seconds(5), 120);
        assert_eq!(model_backoff_seconds(6), 240);
        assert_eq!(model_backoff_seconds(7), 480);
        assert_eq!(model_backoff_seconds(8), 960);
        assert_eq!(model_backoff_seconds(9), 1_800);
        assert_eq!(model_backoff_seconds(50), 1_800);
    }

    #[test]
    fn clamp_model_cooldown_caps_legacy_park() {
        let now = chrono::Utc::now();
        assert_eq!(
            super::clamp_model_cooldown(now + chrono::Duration::hours(24), now),
            now + chrono::Duration::seconds(1_800)
        );
        let short = now + chrono::Duration::minutes(5);
        assert_eq!(super::clamp_model_cooldown(short, now), short);
    }

    #[test]
    fn route_candidates_excludes_models_in_backoff() {
        let now = chrono::Utc::now();
        let models = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let mut health = std::collections::HashMap::new();
        health.insert(
            "a".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(5)),
            },
        );
        health.insert(
            "c".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(1)),
            },
        );
        assert_eq!(
            route_candidates(&models, &health, now),
            vec!["b".to_owned()]
        );
    }

    #[test]
    fn route_candidates_returns_empty_when_every_model_is_backing_off() {
        let now = chrono::Utc::now();
        let models = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let mut health = std::collections::HashMap::new();
        health.insert(
            "a".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(5)),
            },
        );
        health.insert(
            "b".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(2)),
            },
        );
        health.insert(
            "c".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(1)),
            },
        );
        assert!(route_candidates(&models, &health, now).is_empty());
    }

    #[test]
    fn route_candidates_matches_normalized_health_keys() {
        let now = chrono::Utc::now();
        let models = vec!["Model-A".to_owned(), "ready".to_owned()];
        let mut health = std::collections::HashMap::new();
        health.insert(
            "model-a".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now + chrono::Duration::minutes(5)),
            },
        );
        assert_eq!(
            route_candidates(&models, &health, now),
            vec!["ready".to_owned()]
        );
    }

    #[test]
    fn route_candidates_treats_expired_backoff_as_ready() {
        let now = chrono::Utc::now();
        let models = vec!["cleared".to_owned()];
        let mut health = std::collections::HashMap::new();
        health.insert(
            "cleared".to_owned(),
            ModelRouteHealth {
                cooldown_until: Some(now - chrono::Duration::seconds(1)),
            },
        );
        assert_eq!(
            route_candidates(&models, &health, now),
            vec!["cleared".to_owned()]
        );
    }

    #[test]
    fn credential_rejection_and_upstream_classes_are_distinct() {
        assert!(is_credential_rejection(Some(401)));
        assert!(is_credential_rejection(Some(403)));
        assert!(!is_credential_rejection(Some(400)));
        assert_eq!(
            classify_upstream_failure(429, "rate limited"),
            crate::llm_contract::LlmFailureClass::RateLimited
        );
        assert_eq!(
            classify_upstream_failure(401, "unauthorized"),
            crate::llm_contract::LlmFailureClass::Configuration
        );
        assert_eq!(
            classify_upstream_failure(500, "upstream error"),
            crate::llm_contract::LlmFailureClass::Transient
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_model_health_backs_off_and_success_resets() -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("translate_health_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at timestamptz, cooldown_until timestamptz, last_failure_class text, last_failure_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
                "#,
            )
            .execute(&pool)
            .await?;
            record_model_failure(
                &pool,
                "model-a",
                crate::llm_contract::LlmFailureClass::RateLimited,
            )
            .await;
            record_model_failure(
                &pool,
                "model-a",
                crate::llm_contract::LlmFailureClass::RateLimited,
            )
            .await;
            let (count, cooldown, class): (
                i64,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT relevant_failure_count::bigint, cooldown_until, last_failure_class FROM public.llm_model_health WHERE model = 'model-a'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 2);
            let cooldown = cooldown.expect("a failure sets a per-model backoff");
            assert!(
                cooldown > chrono::Utc::now()
                    && cooldown <= chrono::Utc::now() + chrono::Duration::seconds(10)
            );
            assert_eq!(class.as_deref(), Some("rate_limited"));
            record_model_failure(
                &pool,
                "model-a",
                crate::llm_contract::LlmFailureClass::RateLimited,
            )
            .await;
            record_model_failure(
                &pool,
                "model-a",
                crate::llm_contract::LlmFailureClass::RateLimited,
            )
            .await;
            let (count, cooldown): (i64, Option<chrono::DateTime<chrono::Utc>>) =
                sqlx::query_as(
                    "SELECT relevant_failure_count::bigint, cooldown_until FROM public.llm_model_health WHERE model = 'model-a'",
                )
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 4, "every consecutive failure advances the backoff");
            assert!(
                cooldown.expect("the fourth failure doubles to a minute")
                    > chrono::Utc::now() + chrono::Duration::seconds(55)
            );
            record_model_success(&pool, "model-a").await;
            let (count, cooldown): (i64, Option<chrono::DateTime<chrono::Utc>>) =
                sqlx::query_as(
                    "SELECT relevant_failure_count::bigint, cooldown_until FROM public.llm_model_health WHERE model = 'model-a'",
                )
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 0, "success ends the consecutive-failure run");
            assert!(cooldown.is_none());
            record_model_failure(
                &pool,
                "model-b",
                crate::llm_contract::LlmFailureClass::Configuration,
            )
            .await;
            let (count, cooldown, class): (
                i64,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT relevant_failure_count::bigint, cooldown_until, last_failure_class FROM public.llm_model_health WHERE model = 'model-b'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1);
            assert_eq!(class.as_deref(), Some("configuration"));
            assert!(
                cooldown.expect("a credential rejection backs the model off")
                    <= chrono::Utc::now() + chrono::Duration::seconds(10)
            );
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
    async fn postgres_route_models_falls_back_only_when_persisted_list_is_empty()
    -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("translate_routes_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                "CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY, llm_models_json text NOT NULL);",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '[]')",
            )
            .execute(&pool)
            .await?;
            assert_eq!(
                route_models(&pool, "fallback").await?,
                vec!["fallback".to_owned()]
            );
            sqlx::query("DELETE FROM public.admin_runtime_settings WHERE id = 1")
                .execute(&pool)
                .await?;
            let missing_error = route_models(&pool, "fallback")
                .await
                .expect_err("a missing routing settings row must fail closed");
            assert_eq!(
                missing_error.class,
                crate::llm_contract::LlmFailureClass::Configuration
            );
            sqlx::query(
                "INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '[]')",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "UPDATE public.admin_runtime_settings SET llm_models_json = '[\"alpha\", \"beta\"]' WHERE id = 1",
            )
            .execute(&pool)
            .await?;
            assert_eq!(
                route_models(&pool, "fallback").await?,
                vec!["alpha".to_owned(), "beta".to_owned()]
            );
            sqlx::query(
                "UPDATE public.admin_runtime_settings SET llm_models_json = 'not-json' WHERE id = 1",
            )
            .execute(&pool)
            .await?;
            let parse_error = route_models(&pool, "fallback")
                .await
                .expect_err("malformed routing settings must fail closed");
            assert_eq!(
                parse_error.class,
                crate::llm_contract::LlmFailureClass::Configuration
            );
            sqlx::query("DROP TABLE public.admin_runtime_settings")
                .execute(&pool)
                .await?;
            let read_error = route_models(&pool, "fallback")
                .await
                .expect_err("unreadable routing settings must fail closed");
            assert_eq!(read_error.class, crate::llm_contract::LlmFailureClass::Transient);
            sqlx::raw_sql(
                "CREATE TABLE public.llm_model_health(model text PRIMARY KEY, cooldown_until timestamptz, last_failure_class text);",
            )
            .execute(&pool)
            .await?;
            sqlx::query("DROP TABLE public.llm_model_health")
                .execute(&pool)
                .await?;
            let health_error = load_route_health(&pool)
                .await
                .expect_err("unreadable health must fail closed");
            assert_eq!(health_error.class, crate::llm_contract::LlmFailureClass::Transient);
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
    async fn postgres_translate_complete_pins_the_session_model_and_audits_calls()
    -> anyhow::Result<()> {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use sqlx::PgPool;

        /// Build a recorder the way the worker does once `acquire` granted the
        /// session: the grant fixes the model of every call it writes, so the
        /// provider answer is chosen by that model alone.
        fn session_recorder<'a>(
            pool: &'a PgPool,
            http: &'a reqwest::Client,
            ai: &'a crate::config::AiConfig,
            session_id: &str,
            model: &str,
            attempt_no: i32,
        ) -> AuditRecorder<'a> {
            audit_recorder(
                pool,
                http,
                ai,
                "test.source",
                "user-a",
                "work-a",
                attempt_no,
                None,
                crate::postgres_llm_sessions::SessionGrant {
                    id: session_id.to_owned(),
                    model: model.to_owned(),
                },
            )
        }
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!(
            "translate_pinned_session_{}",
            crate::local_id::generate_local_id()
        );
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let observed = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let recorder = observed.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(payload): Json<serde_json::Value>| {
                let recorder = recorder.clone();
                async move {
                    let model = payload["model"].as_str().unwrap_or_default().to_owned();
                    recorder.lock().await.push(model.clone());
                    // The provider keys on the requested model, so the
                    // session's pinned model decides the answer.
                    let status = if model == "model-a" {
                        StatusCode::TOO_MANY_REQUESTS
                    } else if model == "park-401" {
                        StatusCode::UNAUTHORIZED
                    } else if model == "bad-400" {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::OK
                    };
                    if status != StatusCode::OK {
                        return (
                            status,
                            Json(serde_json::json!({"error": {"message": "upstream rejected"}})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "req-1",
                            "model": model,
                            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test ai app");
        });
        let ai = crate::config::AiConfig {
            base_url: url::Url::parse(&format!("http://{addr}/"))?,
            model: "fallback".to_owned(),
            api_key: "test-key".to_owned(),
        };
        let http = reqwest::Client::new();
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY, llm_models_json text NOT NULL);
                INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '["model-a", "model-b"]');
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at timestamptz, cooldown_until timestamptz, last_failure_class text, last_failure_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
                CREATE TABLE public.llm_calls(id text PRIMARY KEY, status text NOT NULL, source text NOT NULL, model text NOT NULL, requested_by text NOT NULL, parent_task_id text, parent_task_type text, session_id text, max_tokens bigint, attempt_count bigint, scheduler_wait_ms bigint, prompt_text text, input_messages_json text, created_at text NOT NULL, updated_at text NOT NULL, started_at text, final_model text, provider_request_id text, provider_http_status bigint, input_tokens bigint, output_tokens bigint, total_tokens bigint, finish_reason text, failure_class text, error_text text, response_text text, duration_ms bigint, fallback_count bigint, recovery_attempt_count bigint, finished_at text, runtime_owner_id text, lease_heartbeat_at text);
                CREATE TABLE public.llm_call_events(id text PRIMARY KEY, call_id text NOT NULL, event_type text NOT NULL, status text NOT NULL, source text NOT NULL, requested_by text NOT NULL, parent_task_id text, failure_class text, model text NOT NULL, attempt bigint NOT NULL, payload_json text NOT NULL, created_at text NOT NULL);
                CREATE TABLE public.translation_attempt_llm_calls(id text PRIMARY KEY, work_item_id text NOT NULL, attempt_no bigint NOT NULL, llm_call_id text NOT NULL, stage text NOT NULL, ordinal bigint NOT NULL, relation_role text NOT NULL, evidence_availability text NOT NULL, created_at timestamptz NOT NULL);
                "#,
            )
            .execute(&pool)
            .await?;
            // 1. Pin across attempts: the session fixed model-a, so both attempts
            // the recorder allows go to model-a and the failure is never handed to
            // another model.
            let mut audit = session_recorder(&pool, &http, &ai, "session-a", "model-a", 1);
            let failure = audit
                .complete("body", "system", "user", 64)
                .await
                .expect_err("a pinned session never falls over to another model");
            assert_eq!(
                failure.class,
                crate::llm_contract::LlmFailureClass::RateLimited,
                "the last upstream failure class is what surfaces"
            );
            assert_eq!(
                observed.lock().await.clone(),
                vec!["model-a".to_owned(), "model-a".to_owned()],
                "the pinned model gets both attempts and no other model is called"
            );
            let pinned: Vec<LlmCallAuditRow> = sqlx::query_as(
                    "SELECT c.status, c.model, c.final_model, c.fallback_count, c.failure_class, c.session_id FROM public.llm_calls c JOIN public.translation_attempt_llm_calls l ON l.llm_call_id = c.id WHERE c.session_id = 'session-a' ORDER BY l.ordinal",
                )
                .fetch_all(&pool)
                .await?;
            assert_eq!(
                pinned.len(),
                2,
                "two attempts on the pinned model, never a model switch"
            );
            for (index, row) in pinned.iter().enumerate() {
                assert_eq!(row.0, "failed", "attempt {index} failed on the pinned model");
                assert_eq!(row.1, "model-a", "attempt {index} kept the session model");
                assert_eq!(
                    row.2.as_deref(),
                    Some("model-a"),
                    "attempt {index} finished on the session model"
                );
                assert_eq!(
                    row.3, 0,
                    "attempt {index} is not a fallback: a session never switches model"
                );
                assert_eq!(
                    row.4.as_deref(),
                    Some("rate_limited"),
                    "attempt {index} carries the upstream failure class"
                );
                assert_eq!(
                    row.5.as_deref(),
                    Some("session-a"),
                    "attempt {index} is attributed to the session that wrote it"
                );
            }
            // 3. One logical model failure per session: two attempts record one
            // failure with the short backoff, not one per attempt.
            let (count, cooldown, class): (
                i64,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT relevant_failure_count::bigint, cooldown_until, last_failure_class FROM public.llm_model_health WHERE model = 'model-a'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1, "one logical model failure, not one per attempt");
            let cooldown = cooldown.expect("a model failure sets its backoff");
            assert!(
                cooldown > chrono::Utc::now()
                    && cooldown <= chrono::Utc::now() + chrono::Duration::seconds(10),
                "the first failure backs the model off for the short window"
            );
            assert_eq!(class.as_deref(), Some("rate_limited"));
            // 4. A route change does not move the pinned model: this session was
            // granted on model-b, the administrator then replaced the route, and
            // its call still goes to model-b.
            let mut audit = session_recorder(&pool, &http, &ai, "session-b", "model-b", 2);
            sqlx::query(
                "UPDATE public.admin_runtime_settings SET llm_models_json = '[\"f1\", \"f2\"]' WHERE id = 1",
            )
            .execute(&pool)
            .await?;
            let route = route_models(&pool, "fallback")
                .await
                .map_err(|failure| anyhow::anyhow!("{}", failure.message))?;
            assert_eq!(
                route,
                vec!["f1".to_owned(), "f2".to_owned()],
                "the administrator's edit really replaced the persisted route"
            );
            let content = audit.complete("body", "system", "user", 64).await?;
            assert_eq!(content, "ok");
            let moved: (String, Option<String>, i64, Option<String>) = sqlx::query_as(
                    "SELECT model, final_model, fallback_count, session_id FROM public.llm_calls WHERE session_id = 'session-b'",
                )
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                moved.0, "model-b",
                "the call keeps the session model, not the new route"
            );
            assert_eq!(moved.1.as_deref(), Some("model-b"));
            assert_eq!(moved.2, 0, "no model switch means no fallback");
            assert_eq!(moved.3.as_deref(), Some("session-b"));
            assert_eq!(
                observed.lock().await.clone(),
                vec![
                    "model-a".to_owned(),
                    "model-a".to_owned(),
                    "model-b".to_owned()
                ],
                "the replaced route's models are never called"
            );
            // 5. A credential rejection parks its model once: 401 is a
            // configuration failure, so the session makes one attempt and records
            // one short backoff.
            let mut audit = session_recorder(&pool, &http, &ai, "session-c", "park-401", 3);
            let failure = audit
                .complete("body", "system", "user", 64)
                .await
                .expect_err("a credential rejection is not handed to another model");
            assert_eq!(
                failure.class,
                crate::llm_contract::LlmFailureClass::Configuration
            );
            let parked: LlmCallAuditRow = sqlx::query_as(
                    "SELECT c.status, c.model, c.final_model, c.fallback_count, c.failure_class, c.session_id FROM public.llm_calls c JOIN public.translation_attempt_llm_calls l ON l.llm_call_id = c.id WHERE c.session_id = 'session-c'",
                )
                .fetch_one(&pool)
                .await?;
            assert_eq!(parked.0, "failed");
            assert_eq!(parked.1, "park-401");
            assert_eq!(parked.3, 0);
            assert_eq!(parked.4.as_deref(), Some("configuration"));
            assert_eq!(parked.5.as_deref(), Some("session-c"));
            let attempts: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.llm_calls WHERE session_id = 'session-c'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                attempts, 1,
                "a credential rejection is one attempt, never a second one"
            );
            let (count, cooldown, class): (
                i64,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT relevant_failure_count::bigint, cooldown_until, last_failure_class FROM public.llm_model_health WHERE model = 'park-401'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(count, 1, "one credential park per session, not one per attempt");
            let cooldown = cooldown.expect("a credential rejection backs the model off");
            assert!(
                cooldown > chrono::Utc::now()
                    && cooldown <= chrono::Utc::now() + chrono::Duration::seconds(10),
                "a credential rejection parks on the short window"
            );
            assert_eq!(class.as_deref(), Some("configuration"));
            // A request-level 4xx is the request's fault, not the model's: the
            // session fails without cooling the model.
            let mut audit = session_recorder(&pool, &http, &ai, "session-d", "bad-400", 4);
            let failure = audit
                .complete("body", "system", "user", 64)
                .await
                .expect_err("a rejected request is not retried on another model");
            assert_eq!(
                failure.class,
                crate::llm_contract::LlmFailureClass::Configuration
            );
            let bad_health: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.llm_model_health WHERE model = 'bad-400'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(bad_health, 0, "request-level 4xx must not cool models");
            // 6. Recovery: a later session on a healthy model succeeds.
            let mut audit = session_recorder(&pool, &http, &ai, "session-e", "after-park", 5);
            let content = audit.complete("body", "system", "user", 64).await?;
            assert_eq!(content, "ok", "a healthy pinned model answers the session");
            assert_eq!(
                observed.lock().await.clone(),
                vec![
                    "model-a".to_owned(),
                    "model-a".to_owned(),
                    "model-b".to_owned(),
                    "park-401".to_owned(),
                    "bad-400".to_owned(),
                    "after-park".to_owned()
                ],
                "every session calls its own pinned model only"
            );
            // 2. Attribution: every audited call links to its attempt and carries
            // the session it was written under, in attempt order.
            let rows: Vec<LlmCallAuditRow> = sqlx::query_as(
                    "SELECT c.status, c.model, c.final_model, c.fallback_count, c.failure_class, c.session_id FROM public.llm_calls c JOIN public.translation_attempt_llm_calls l ON l.llm_call_id = c.id ORDER BY l.attempt_no, l.ordinal",
                )
                .fetch_all(&pool)
                .await?;
            let summary: Vec<AuditedCallSummary> = rows
                .iter()
                .map(|row| {
                    (
                        row.0.clone(),
                        row.1.clone(),
                        row.3,
                        row.4.clone(),
                        row.5.clone(),
                    )
                })
                .collect();
            assert_eq!(
                summary,
                vec![
                    (
                        "failed".to_owned(),
                        "model-a".to_owned(),
                        0,
                        Some("rate_limited".to_owned()),
                        Some("session-a".to_owned())
                    ),
                    (
                        "failed".to_owned(),
                        "model-a".to_owned(),
                        0,
                        Some("rate_limited".to_owned()),
                        Some("session-a".to_owned())
                    ),
                    (
                        "succeeded".to_owned(),
                        "model-b".to_owned(),
                        0,
                        None,
                        Some("session-b".to_owned())
                    ),
                    (
                        "failed".to_owned(),
                        "park-401".to_owned(),
                        0,
                        Some("configuration".to_owned()),
                        Some("session-c".to_owned())
                    ),
                    (
                        "failed".to_owned(),
                        "bad-400".to_owned(),
                        0,
                        Some("configuration".to_owned()),
                        Some("session-d".to_owned())
                    ),
                    (
                        "succeeded".to_owned(),
                        "after-park".to_owned(),
                        0,
                        None,
                        Some("session-e".to_owned())
                    )
                ],
                "each attempt is audited once under the session that made it"
            );
            let calls: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_calls")
                .fetch_one(&pool)
                .await?;
            assert_eq!(calls, 6, "only the pinned attempts were issued");
            let unlinked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.llm_calls c WHERE NOT EXISTS (SELECT 1 FROM public.translation_attempt_llm_calls l WHERE l.llm_call_id = c.id)",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(unlinked, 0, "every audited call links back to its attempt");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_call_events")
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                events, 18,
                "queued, running and terminal events for all six calls"
            );
            let health: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_model_health")
                .fetch_one(&pool)
                .await?;
            assert_eq!(health, 2, "only the two failed models have health rows");
            let healthy: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.llm_model_health WHERE model IN ('model-b', 'after-park')",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(healthy, 0, "a success writes no health row");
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
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_polish_spends_one_recovery_on_a_truncated_response() -> anyhow::Result<()> {
        use axum::{Json, Router, routing::post};
        use sqlx::PgPool;
        use std::sync::atomic::{AtomicBool, Ordering};
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!(
            "translate_truncated_{}",
            crate::local_id::generate_local_id()
        );
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let budgets = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<u64>::new()));
        let always = std::sync::Arc::new(AtomicBool::new(false));
        let recorder = budgets.clone();
        let handler_always = always.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(payload): Json<serde_json::Value>| {
                let recorder = recorder.clone();
                let handler_always = handler_always.clone();
                async move {
                    let budget = payload["max_tokens"].as_u64().unwrap_or_default();
                    recorder.lock().await.push(budget);
                    // A model that answers nothing at the request budget stops with
                    // `finish_reason=length`; only the recovery budget gets content.
                    let cut_short = handler_always.load(Ordering::SeqCst) || budget < 6_000;
                    let content = if cut_short {
                        String::new()
                    } else {
                        r#"{"title_zh":"标题","summary_md":"- 变更"}"#.to_owned()
                    };
                    (
                        axum::http::StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "req-1",
                            "model": "model-a",
                            "choices": [{
                                "message": {"content": content},
                                "finish_reason": if cut_short { "length" } else { "stop" }
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test ai app");
        });
        let ai = crate::config::AiConfig {
            base_url: url::Url::parse(&format!("http://{addr}/"))?,
            model: "model-a".to_owned(),
            api_key: "test-key".to_owned(),
        };
        let http = reqwest::Client::new();
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.admin_runtime_settings(id integer PRIMARY KEY, llm_models_json text NOT NULL);
                INSERT INTO public.admin_runtime_settings(id, llm_models_json) VALUES (1, '["model-a"]');
                CREATE TABLE public.llm_model_health(model text PRIMARY KEY, relevant_failure_count integer NOT NULL DEFAULT 0, window_started_at timestamptz, cooldown_until timestamptz, last_failure_class text, last_failure_at timestamptz, created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL);
                CREATE TABLE public.llm_calls(id text PRIMARY KEY, status text NOT NULL, source text NOT NULL, model text NOT NULL, requested_by text NOT NULL, parent_task_id text, parent_task_type text, session_id text, max_tokens bigint, attempt_count bigint, scheduler_wait_ms bigint, prompt_text text, input_messages_json text, created_at text NOT NULL, updated_at text NOT NULL, started_at text, final_model text, provider_request_id text, provider_http_status bigint, input_tokens bigint, output_tokens bigint, total_tokens bigint, finish_reason text, failure_class text, error_text text, response_text text, duration_ms bigint, fallback_count bigint, recovery_attempt_count bigint, finished_at text, runtime_owner_id text, lease_heartbeat_at text);
                CREATE TABLE public.llm_call_events(id text PRIMARY KEY, call_id text NOT NULL, event_type text NOT NULL, status text NOT NULL, source text NOT NULL, requested_by text NOT NULL, parent_task_id text, failure_class text, model text NOT NULL, attempt bigint NOT NULL, payload_json text NOT NULL, created_at text NOT NULL);
                CREATE TABLE public.translation_attempt_llm_calls(id text PRIMARY KEY, work_item_id text NOT NULL, attempt_no bigint NOT NULL, llm_call_id text NOT NULL, stage text NOT NULL, ordinal bigint NOT NULL, relation_role text NOT NULL, evidence_availability text NOT NULL, created_at timestamptz NOT NULL);
                "#,
            )
            .execute(&pool)
            .await?;
            let target = smart_target_from_persisted(
                &serde_json::json!([
                    {"slot": "metadata", "text": "acme/demo\nv1"},
                    {"slot": "body_markdown", "text": "Long release notes body"}
                ])
                .to_string(),
                &serde_json::json!(["title_zh", "summary_md"]).to_string(),
                "smart",
                TargetKind::Release,
            );
            let mut audit = audit_recorder(
                &pool,
                &http,
                &ai,
                "test.source",
                "user-a",
                "work-a",
                1,
                None,
                crate::postgres_llm_sessions::SessionGrant {
                    id: "session-recovery".to_owned(),
                    model: "model-a".to_owned(),
                },
            );
            let (title, summary) = run_polish(&mut audit, &target)
                .await
                .expect("a truncated response is recovered at the larger budget");
            assert_eq!(title.as_deref(), Some("标题"));
            assert_eq!(summary.as_deref(), Some("- 变更"));
            assert_eq!(
                budgets.lock().await.clone(),
                vec![4_000, 6_000],
                "the recovery retries the same model at the larger budget"
            );
            let failed: (String, String, Option<String>) = sqlx::query_as(
                "SELECT status, model, finish_reason FROM public.llm_calls WHERE status = 'failed'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(failed.0, "failed");
            assert_eq!(failed.1, "model-a");
            assert_eq!(
                failed.2.as_deref(),
                Some("length"),
                "the failed call keeps the upstream finish_reason"
            );
            let ordinals: Vec<i64> = sqlx::query_scalar(
                "SELECT ordinal FROM public.translation_attempt_llm_calls ORDER BY ordinal",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                ordinals,
                vec![0, 1],
                "the recovery continues this attempt's ordinal sequence"
            );
            let roles: Vec<String> = sqlx::query_scalar(
                "SELECT relation_role FROM public.translation_attempt_llm_calls ORDER BY ordinal",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                roles,
                vec!["primary".to_owned(), "length_recovery".to_owned()],
                "the recovery keeps the audit vocabulary the content path uses"
            );
            let health: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_model_health")
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                health, 0,
                "a budget truncation is not a model failure: a cooldown would gate the recovery out"
            );

            always.store(true, Ordering::SeqCst);
            budgets.lock().await.clear();
            let failure = run_polish(&mut audit, &target)
                .await
                .expect_err("a model that truncates at both budgets fails the attempt");
            assert!(failure.is_length_truncated());
            assert_eq!(budgets.lock().await.clone(), vec![4_000, 6_000]);
            let health: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_model_health")
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                health, 0,
                "even a recovery that truncates leaves model health untouched"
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

    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_reconciliation_closes_only_terminal_requests() -> anyhow::Result<()> {
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!(
            "translate_reconcile_{}",
            crate::local_id::generate_local_id()
        );
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            sqlx::raw_sql(
                r#"
                CREATE TABLE public.translation_work_items(id text PRIMARY KEY, status text NOT NULL, result_status text, title_zh text, summary_md text, body_md text, error_text text);
                CREATE TABLE public.translation_requests(id text PRIMARY KEY, work_item_id text, kind text NOT NULL, status text NOT NULL, result_status text, title_zh text, summary_md text, body_md text, error_text text, finished_at timestamptz, updated_at timestamptz NOT NULL);
                CREATE TABLE public.job_tasks(id text PRIMARY KEY, task_type text NOT NULL, status text NOT NULL, payload_json text NOT NULL);
                INSERT INTO public.translation_work_items(id,status,result_status,title_zh,summary_md,body_md,error_text) VALUES
                  ('wf','failed','error',NULL,NULL,NULL,'LLM upstream rate limited'),
                  ('wc','completed','ready','标题','- 变更','- 变更',NULL),
                  ('wq','queued',NULL,NULL,NULL,NULL,NULL),
                  ('wl','failed','error',NULL,NULL,NULL,'LLM upstream rate limited'),
                  ('wr','failed','error',NULL,NULL,NULL,'AI response missing content');
                INSERT INTO public.translation_requests(id,work_item_id,kind,status,updated_at) VALUES
                  ('rf','wf','release_smart','queued',now()),
                  ('rc','wc','release_smart','queued',now()),
                  ('rq','wq','announcement_smart','queued',now()),
                  ('rl','wl','notification_smart','queued',now()),
                  ('rr','wr','release_smart','running',now()),
                  ('rretired','wf','release_detail','queued',now());
                INSERT INTO public.job_tasks(id,task_type,status,payload_json) VALUES
                  ('task-l','translation.generate','queued','{"work_item_id":"wl"}');
                "#,
            )
            .execute(&pool)
            .await?;
            let closed = super::reconcile_terminal_translation_requests(&pool).await?;
            assert_eq!(closed, 3, "failed, completed and orphaned-running rows");
            let status = |id: &'static str| {
                let pool = pool.clone();
                async move {
                    let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                        "SELECT status, result_status, title_zh, error_text FROM public.translation_requests WHERE id=$1",
                    )
                    .bind(id)
                    .fetch_one(&pool)
                    .await?;
                    Ok::<_, sqlx::Error>(row)
                }
            };
            let failed = status("rf").await?;
            assert_eq!(failed.0, "failed");
            assert_eq!(failed.1.as_deref(), Some("error"));
            assert_eq!(failed.3.as_deref(), Some("LLM upstream rate limited"));
            let completed = status("rc").await?;
            assert_eq!(completed.0, "completed");
            assert_eq!(completed.1.as_deref(), Some("ready"));
            assert_eq!(completed.2.as_deref(), Some("标题"));
            assert_eq!(completed.3, None);
            let orphaned_running = status("rr").await?;
            assert_eq!(orphaned_running.0, "failed");
            let still_queued = status("rq").await?;
            assert_eq!(still_queued.0, "queued", "active work stays queued");
            let with_live_task = status("rl").await?;
            assert_eq!(with_live_task.0, "queued", "a live task keeps the request active");
            let retired = status("rretired").await?;
            assert_eq!(
                retired.0, "queued",
                "retired translation kinds are not mirrored"
            );
            let second = super::reconcile_terminal_translation_requests(&pool).await?;
            assert_eq!(second, 0, "reconciliation is idempotent");

            // Imported production tables store these columns as text; the repair
            // must still match and write typed values.
            sqlx::raw_sql(
                r#"
                ALTER TABLE public.translation_requests
                    ALTER COLUMN finished_at TYPE text USING finished_at::text,
                    ALTER COLUMN updated_at TYPE text USING updated_at::text;
                INSERT INTO public.translation_work_items(id,status,result_status,error_text)
                  VALUES ('wtext','failed','error','provider exploded');
                INSERT INTO public.translation_requests(id,work_item_id,kind,status,updated_at)
                  VALUES ('rtext','wtext','release_smart','queued', now()::text);
                "#,
            )
            .execute(&pool)
            .await?;
            let closed_text = super::reconcile_terminal_translation_requests(&pool).await?;
            assert_eq!(closed_text, 1, "text-schema request is closed too");
            let text_row: (String, Option<String>) = sqlx::query_as(
                "SELECT status, error_text FROM public.translation_requests WHERE id='rtext'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(text_row.0, "failed");
            assert_eq!(text_row.1.as_deref(), Some("provider exploded"));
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

    /// REQ-RTR-008 regression: global content work has no requesting user, so
    /// its audit row must carry SQL NULL in `requested_by`. That column is a
    /// foreign key into `users`, and the empty string is never a user id, so
    /// binding `""` made every content-processing call fail its `llm_calls`
    /// insert and disappear from the admin LLM scheduler view while the
    /// upstream request itself still succeeded.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TRANSLATE_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_audit_records_a_userless_call_with_null_requested_by() -> anyhow::Result<()> {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use sqlx::PgPool;
        let admin_url = std::env::var("TEST_PG_TRANSLATE_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!(
            "translate_audit_null_{}",
            crate::local_id::generate_local_id()
        );
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        // The real schema is the point of this test: only the migrated tables
        // carry the `llm_calls_requested_by_fkey` constraint the bug tripped.
        crate::postgres_database_migrations::run(&pool).await?;
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "id": "req-1",
                        "model": "m1",
                        "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve stub provider");
        });
        let ai = crate::config::AiConfig {
            base_url: url::Url::parse(&format!("http://{addr}/"))?,
            model: "m1".to_owned(),
            api_key: "test-key".to_owned(),
        };
        let http = reqwest::Client::new();
        let result = async {
            sqlx::raw_sql(
                r#"
                INSERT INTO public.admin_runtime_settings (id, llm_max_concurrency, translation_general_worker_concurrency, translation_dedicated_worker_concurrency, created_at, updated_at, llm_models_json)
                VALUES (1, 6, 1, 1, now()::text, now()::text, '["m1"]')
                ON CONFLICT (id) DO UPDATE SET llm_models_json = EXCLUDED.llm_models_json;
                "#,
            )
            .execute(&pool)
            .await?;
            let completion = super::complete_with_audit(
                &pool,
                &http,
                &ai,
                super::CompletionRequest {
                    source: "content_processing.global.translation",
                    requested_by: None,
                    parent_task: None,
                    system: "system",
                    user: "user",
                    max_tokens: 64,
                    route_snapshot: None,
                    session_id: None,
                    role: None,
                },
                None,
            )
            .await
            .map_err(|failure| anyhow::anyhow!("audited completion failed: {failure}"))?;
            assert_eq!(completion.content, "ok");
            assert!(
                completion.call_id.is_some(),
                "the audit row must exist for a userless call"
            );
            let (requested_by, status): (Option<String>, String) = sqlx::query_as(
                "SELECT requested_by, status FROM public.llm_calls WHERE id = $1",
            )
            .bind(completion.call_id.as_deref().unwrap_or_default())
            .fetch_one(&pool)
            .await?;
            assert_eq!(requested_by, None, "no user means SQL NULL, not ''");
            assert_eq!(status, "succeeded");
            let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.llm_call_events")
                .fetch_one(&pool)
                .await?;
            assert_eq!(events, 3, "queued, running and terminal events are recorded");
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
}
