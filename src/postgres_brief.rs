//! PostgreSQL-native daily brief engine.
//!
//! The brief *content* contract (V2 structure, canonical validation, polish
//! prompt) lives in [`crate::brief_content`]; the window, timezone and
//! visibility contract lives in [`crate::briefs`]. This module is the engine
//! that the `brief.*` task executors call:
//!
//! * resolves the target window from the task payload, the stored snapshot, or
//!   the user's preferences, in that order, and never invents a UTC window,
//! * reads the Releases the user may see from the shared `repo_releases` cache
//!   scoped by `user_release_visible_repos`,
//! * reuses the global Release reading projections (`polishing` pipeline) for
//!   the change bullets and submits missing work instead of calling a provider,
//! * aggregates the same window's star and follower events,
//! * writes the snapshot and its release memberships in one transaction,
//! * exposes the repair batches for `brief.refresh_content` and
//!   `brief.history_recompute`.
//!
//! Nothing here calls a provider: the whole-document polish is a global content
//! work item (`brief_polishing`), and this module only reads its ready
//! projection and falls back to the deterministic document.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{NaiveDate, NaiveTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::{
    brief_content::{
        self, BriefReleaseChange, BriefReleaseSummaryState, ReleaseRendered, RepoRendered,
        SocialActivityDigest,
    },
    briefs::{self, DailyBriefPreferences, DailyWindow, format_daily_brief_local_time},
    postgres_content,
    postgres_content_overlay::{self, OverlayState, PolishingStateKey},
    translation_types::ReleaseReadingResult,
};

/// Generation sources this engine writes. The vocabulary is defined once in
/// [`briefs::generation_source`]; this module never spells a literal twice.
use crate::briefs::generation_source::{
    CONTENT_REFRESH, CONTENT_REFRESH_FAILED, HISTORY_RECOMPUTE, HISTORY_RECOMPUTE_FAILED, LEGACY,
    MANUAL, SCHEDULED,
};

/// Upper bound on Releases admitted for reading work by one brief run, so a
/// cold window cannot burst provider calls from a scheduled task.
const SMART_ADMISSION_CAP: usize = 25;
/// Upper bound on snapshots one repair batch rewrites.
const REPAIR_BATCH: i64 = 25;
/// A repair batch scans a bounded candidate page before filtering in Rust.
const REPAIR_SCAN_FACTOR: i64 = 4;
const RELEASE_LIMIT: i64 = 300;

/// Task source the HTTP handler writes for an explicit user request.
///
/// It is the only signal that separates a manual brief from a scheduled one, so
/// the producer and this engine share the constant instead of the literal.
pub(crate) const API_GENERATE_TASK_SOURCE: &str = "api.briefs.generate";

/// Defaults resolved from the configuration at startup.
#[derive(Debug, Clone)]
pub(crate) struct BriefDefaults {
    pub(crate) time_zone: String,
    pub(crate) local_time: NaiveTime,
}

impl BriefDefaults {
    /// Defaults for the users who never set a brief time zone.
    pub(crate) fn from_config(config: &crate::config::AppConfig) -> Self {
        Self {
            time_zone: config.app_default_time_zone.clone(),
            local_time: briefs::default_daily_brief_local_time(config),
        }
    }
}

/// The caller-facing task fields this engine needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BriefTask<'a> {
    pub(crate) source: &'a str,
    pub(crate) payload: &'a Value,
}

#[derive(Debug, Clone)]
pub(crate) struct BriefOutcome {
    pub(crate) brief_id: String,
    pub(crate) key_date: String,
    pub(crate) releases: usize,
    pub(crate) social_events: usize,
    pub(crate) generation_source: &'static str,
}

impl BriefOutcome {
    pub(crate) fn to_json(&self, user_id: &str) -> String {
        json!({
            "brief_id": self.brief_id,
            "user_id": user_id,
            "date": self.key_date,
            "releases": self.releases,
            "social_events": self.social_events,
            "generation_source": self.generation_source,
        })
        .to_string()
    }
}

#[derive(Debug, sqlx::FromRow)]
struct BriefReleaseRow {
    release_id: i64,
    repo_id: i64,
    full_name: String,
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    html_url: String,
    published_at: Option<String>,
    is_prerelease: i64,
}

impl BriefReleaseRow {
    /// The title the content pipeline uses for this Release.
    fn title(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.tag_name.trim())
    }

    /// The body the content pipeline hashes and judges, normalized the same way.
    fn normalized_body(&self) -> String {
        self.body
            .as_deref()
            .unwrap_or_default()
            .replace("\r\n", "\n")
            .trim()
            .to_owned()
    }
}

#[derive(Debug, sqlx::FromRow)]
struct SocialEventRow {
    kind: String,
    repo_full_name: Option<String>,
    actor_github_user_id: i64,
    actor_login: String,
    actor_html_url: Option<String>,
    occurred_at: String,
}

#[derive(Debug, sqlx::FromRow)]
struct StoredBriefRow {
    id: String,
    user_id: String,
    date: String,
    effective_time_zone: Option<String>,
    content_markdown: String,
    created_at: String,
}

fn brief_id_for(user_id: &str, key_date: NaiveDate) -> String {
    format!("{user_id}:{key_date}")
}

async fn load_preferences(
    pool: &PgPool,
    defaults: &BriefDefaults,
    user_id: &str,
) -> Result<DailyBriefPreferences> {
    let row = sqlx::query(
        "SELECT COALESCE((SELECT daily_brief_schedule_local_time FROM public.admin_runtime_settings WHERE id = 1), $2) AS local_time, daily_brief_time_zone FROM public.users WHERE id = $1 AND is_disabled = 0",
    )
    .bind(user_id)
    .bind(format_daily_brief_local_time(defaults.local_time))
    .fetch_optional(pool)
    .await
    .context("load PostgreSQL daily brief preferences")?
    .ok_or_else(|| anyhow!("brief user {user_id} is missing or disabled"))?;
    let local_time: String = row.try_get("local_time")?;
    let user_time_zone: Option<String> = row.try_get("daily_brief_time_zone").ok().flatten();
    Ok(DailyBriefPreferences {
        local_time: briefs::parse_daily_brief_local_time(&local_time)
            .unwrap_or(defaults.local_time),
        time_zone: briefs::resolve_daily_brief_time_zone(
            defaults.time_zone.as_str(),
            user_time_zone.as_deref(),
        ),
    })
}

/// The natural-day window of one key date in one time zone.
///
/// The boundary is fixed by the daily-window contract, so the schedule time is
/// not an input here: `compute_daily_window_for_key_date` derives both ends from
/// the zone and the key date alone.
fn window_for(time_zone: &str, key_date: NaiveDate) -> Result<DailyWindow> {
    let preferences = DailyBriefPreferences {
        local_time: briefs::natural_day_daily_brief_boundary(),
        time_zone: time_zone.to_owned(),
    };
    briefs::compute_daily_window_for_key_date(&preferences, key_date)
}

fn parse_key_date(payload: &Value, key: &str) -> Option<NaiveDate> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .and_then(|raw| NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok())
}

fn payload_time_zone(payload: &Value) -> Option<&str> {
    payload
        .get("time_zone")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The window a stored snapshot replays.
///
/// The window is derived, not read back from the stored timestamps: every
/// snapshot is the natural day of its key date in its effective time zone. A
/// legacy row that recorded a non-natural boundary is thereby migrated to the
/// natural-day window, which is what `brief.history_recompute` exists for.
fn stored_window(stored: &StoredBriefRow) -> Option<DailyWindow> {
    let key_date = NaiveDate::parse_from_str(stored.date.trim(), "%Y-%m-%d").ok()?;
    let time_zone = stored
        .effective_time_zone
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    window_for(time_zone, key_date).ok()
}

async fn load_stored_brief(pool: &PgPool, brief_id: &str) -> Result<Option<StoredBriefRow>> {
    sqlx::query_as::<_, StoredBriefRow>(
        "SELECT id, user_id, date, effective_time_zone, content_markdown, created_at::text AS created_at FROM public.briefs WHERE id = $1",
    )
    .bind(brief_id)
    .fetch_optional(pool)
    .await
    .context("load PostgreSQL brief snapshot")
}

/// Resolve the window for one generation.
///
/// Order: the task payload (the scheduler already computed it for a due slot),
/// then the stored snapshot (retry and repair lanes replay an existing window),
/// then the user's preferences for "yesterday's natural day".
async fn resolve_window(
    pool: &PgPool,
    defaults: &BriefDefaults,
    user_id: &str,
    payload: &Value,
) -> Result<(StoredBriefRowWindow, DailyWindow)> {
    if let (Some(key_date), Some(time_zone)) = (
        parse_key_date(payload, "key_date"),
        payload_time_zone(payload),
    ) {
        let window = window_for(time_zone, key_date)
            .with_context(|| format!("resolve brief window for {key_date} in {time_zone}"))?;
        return Ok((StoredBriefRowWindow::Payload, window));
    }

    if let Some(brief_id) = payload
        .get("brief_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && let Some(stored) = load_stored_brief(pool, brief_id).await?
        && let Some(window) = stored_window(&stored)
    {
        return Ok((StoredBriefRowWindow::Stored(stored), window));
    }

    let preferences = load_preferences(pool, defaults, user_id).await?;
    let window = briefs::compute_current_daily_window(&preferences, Utc::now())
        .context("resolve the current natural-day brief window")?;
    Ok((StoredBriefRowWindow::Payload, window))
}

/// Which source the window came from; only the stored case carries a row.
enum StoredBriefRowWindow {
    Payload,
    Stored(StoredBriefRow),
}

async fn load_window_releases(
    pool: &PgPool,
    user_id: &str,
    window: &DailyWindow,
) -> Result<Vec<BriefReleaseRow>> {
    let rows = sqlx::query_as::<_, BriefReleaseRow>(
        r#"
        SELECT
            r.release_id,
            r.repo_id,
            sr.full_name,
            r.tag_name,
            r.name,
            r.body,
            r.html_url,
            COALESCE(r.published_at, r.created_at, r.updated_at) AS published_at,
            r.is_prerelease
        FROM public.repo_releases r
        JOIN public.user_release_visible_repos sr
          ON sr.user_id = $1 AND sr.repo_id = r.repo_id
        WHERE r.is_draft = 0
          AND pg_input_is_valid(COALESCE(r.published_at, r.created_at, r.updated_at), 'timestamptz')
          AND COALESCE(r.published_at, r.created_at, r.updated_at)::timestamptz >= $2
          AND COALESCE(r.published_at, r.created_at, r.updated_at)::timestamptz < $3
        ORDER BY
            COALESCE(r.published_at, r.created_at, r.updated_at)::timestamptz DESC,
            r.release_id DESC
        LIMIT $4
        "#,
    )
    .bind(user_id)
    .bind(window.start_utc)
    .bind(window.end_utc)
    .bind(RELEASE_LIMIT)
    .fetch_all(pool)
    .await
    .context("load PostgreSQL window releases for brief")?;
    // The visibility view unions followed, starred and own-published sources; a
    // repository that appears in more than one of them would duplicate its
    // releases and break the membership primary key.
    let mut seen = HashSet::with_capacity(rows.len());
    Ok(rows
        .into_iter()
        .filter(|row| seen.insert(row.release_id))
        .collect())
}

async fn load_window_social(
    pool: &PgPool,
    user_id: &str,
    window: &DailyWindow,
) -> Result<Vec<SocialActivityDigest>> {
    let rows = sqlx::query_as::<_, SocialEventRow>(
        r#"
        SELECT kind, repo_full_name, actor_github_user_id, actor_login, actor_html_url, occurred_at
        FROM public.social_activity_events
        WHERE user_id = $1
          AND pg_input_is_valid(occurred_at, 'timestamptz')
          AND occurred_at::timestamptz >= $2
          AND occurred_at::timestamptz < $3
          AND kind IN ('repo_star_received', 'follower_received')
        ORDER BY occurred_at::timestamptz DESC, id DESC
        "#,
    )
    .bind(user_id)
    .bind(window.start_utc)
    .bind(window.end_utc)
    .fetch_all(pool)
    .await
    .context("load PostgreSQL social activity for brief")?;
    Ok(rows
        .into_iter()
        .map(|row| SocialActivityDigest {
            kind: row.kind,
            repo_full_name: row.repo_full_name,
            actor_github_user_id: row.actor_github_user_id,
            actor_login: row.actor_login,
            actor_html_url: row.actor_html_url,
            occurred_at: row.occurred_at,
        })
        .collect())
}

fn summary_state_from_projection(
    state: Option<&postgres_content_overlay::PolishingState>,
) -> BriefReleaseSummaryState {
    let Some(state) = state else {
        return BriefReleaseSummaryState::Unavailable;
    };
    match state.status.as_str() {
        "ready" => {
            let projection = state.as_projection();
            let (outcome, incompatible) =
                postgres_content_overlay::reading_state(&projection.payload);
            if incompatible {
                return BriefReleaseSummaryState::Incompatible;
            }
            if outcome.as_deref() != Some("changes") {
                return match outcome.as_deref() {
                    Some("insufficient") => BriefReleaseSummaryState::NoValue,
                    _ => BriefReleaseSummaryState::Incompatible,
                };
            }
            let Some(raw_reading) = projection.payload.get("reading").cloned() else {
                return BriefReleaseSummaryState::Incompatible;
            };
            let Ok(reading) = serde_json::from_value::<ReleaseReadingResult>(raw_reading) else {
                return BriefReleaseSummaryState::Incompatible;
            };
            if !reading.is_changes() {
                return BriefReleaseSummaryState::Incompatible;
            }
            let changes = brief_content::brief_release_changes_from_reading(&reading);
            if changes.is_empty() {
                return BriefReleaseSummaryState::Incompatible;
            }
            BriefReleaseSummaryState::Ready {
                version: reading.version,
                changes,
            }
        }
        "queued" | "awaiting_session" | "running" | "deferred_provider" | "blocked_config" => {
            BriefReleaseSummaryState::Pending
        }
        "failed" | "cancelled" | "superseded" => BriefReleaseSummaryState::Failed,
        _ => BriefReleaseSummaryState::Incompatible,
    }
}

/// Content state of one Release, resolved from the projection and the text.
///
/// Reading work is admitted only for a Release whose published text states a
/// change, so a Release that states none has no reading result at all. The
/// answer the content contract asks for on it is "no valuable change" — the
/// compact release record without bullets — and not a processing label. A Release
/// whose text does state a change keeps the real state of its result.
fn summary_state_for(
    release: &BriefReleaseRow,
    state: Option<&postgres_content_overlay::PolishingState>,
) -> BriefReleaseSummaryState {
    let mapped = summary_state_from_projection(state);
    if matches!(
        mapped,
        BriefReleaseSummaryState::Unavailable | BriefReleaseSummaryState::Incompatible
    ) && !postgres_content::published_release_states_a_change(
        release.title(),
        &release.normalized_body(),
    ) {
        return BriefReleaseSummaryState::NoValue;
    }
    mapped
}

/// Resolve the reading state of every Release in one window.
///
/// Each Release is read through the same ordered audience variant set the feed
/// and the release detail use, so a brief owner resolves the reading variant
/// their audience may see instead of falling back to the retired `smart`
/// summary.
async fn load_summary_states(
    pool: &PgPool,
    user_id: &str,
    releases: &[BriefReleaseRow],
    fallback_model: &str,
) -> Result<HashMap<i64, BriefReleaseSummaryState>> {
    if releases.is_empty() {
        return Ok(HashMap::new());
    }
    let overlay = OverlayState::load(pool).await;

    // One audience lookup per repository, not per release. The variant set comes
    // from the reading contract instead of being re-derived here.
    let mut variants = HashMap::<i64, &'static [&'static str]>::new();
    for repo_id in releases
        .iter()
        .map(|release| release.repo_id)
        .collect::<HashSet<_>>()
    {
        let audience = postgres_content_overlay::release_audience(pool, user_id, repo_id)
            .await
            .with_context(|| format!("resolve release audience for repo {repo_id}"))?;
        variants.insert(repo_id, audience.polishing_variants());
    }

    let specs = releases
        .iter()
        .filter_map(|release| {
            variants
                .get(&release.repo_id)
                .map(|set| (release.release_id, *set))
        })
        .flat_map(|(release_id, set)| {
            set.iter()
                .map(move |variant| (release_id, (*variant).to_owned()))
        })
        .collect::<Vec<_>>();
    let hashes = postgres_content::load_release_smart_requests(pool, &specs)
        .await
        .context("load Release reading source hashes for brief")?;
    let state_specs = specs
        .iter()
        .filter_map(|(release_id, variant)| {
            hashes.get(&(*release_id, variant.clone())).map(|hash| {
                (release_id.to_string(), variant.clone(), hash.clone()) as PolishingStateKey
            })
        })
        .collect::<Vec<_>>();
    let states =
        postgres_content_overlay::read_polishing_states(pool, overlay, "release", &state_specs)
            .await
            .context("read Release reading states for brief")?;
    let ready_state =
        |release_id: i64, variant: &str| -> Option<&postgres_content_overlay::PolishingState> {
            let hash = hashes.get(&(release_id, variant.to_owned()))?;
            states.get(&(release_id.to_string(), variant.to_owned(), hash.clone()))
        };

    // Only a Release whose whole variant set answers with nothing is asked for
    // work, and then only for its primary variant: a retained older variant is
    // content this reading contract cannot consume, not a request for a provider
    // call. A submission is reported as pending for this run; the next run
    // consumes the ready projection.
    let mut pending_hashes = HashMap::<(i64, String), String>::new();
    let mut admitted = 0usize;
    for release in releases {
        let Some(set) = variants.get(&release.repo_id) else {
            continue;
        };
        if set
            .iter()
            .any(|variant| ready_state(release.release_id, variant).is_some())
        {
            continue;
        }
        if admitted >= SMART_ADMISSION_CAP {
            continue;
        }
        let Some(primary) = set.first() else {
            continue;
        };
        if let Some(admitted_hash) = postgres_content::admit_release_smart_request(
            pool,
            release.release_id,
            primary,
            fallback_model,
        )
        .await
        .with_context(|| format!("admit Release reading work for {}", release.release_id))?
        {
            pending_hashes.insert((release.release_id, (*primary).to_owned()), admitted_hash);
            admitted += 1;
        }
    }
    let mut pending_states = HashMap::new();
    if !pending_hashes.is_empty() {
        let pending_specs = pending_hashes
            .iter()
            .map(|((release_id, variant), hash)| {
                (release_id.to_string(), variant.clone(), hash.clone())
            })
            .collect::<Vec<_>>();
        pending_states = postgres_content_overlay::read_polishing_states(
            pool,
            overlay,
            "release",
            &pending_specs,
        )
        .await
        .context("re-read admitted Release reading states for brief")?;
    }

    let mut summary_states = HashMap::new();
    for release in releases {
        let mut summary = None;
        for variant in variants.get(&release.repo_id).copied().unwrap_or(&[]) {
            if let Some(state) = ready_state(release.release_id, variant) {
                summary = Some(summary_state_for(release, Some(state)));
                break;
            }
            let pending = pending_hashes
                .get(&(release.release_id, (*variant).to_owned()))
                .and_then(|hash| {
                    pending_states.get(&(
                        release.release_id.to_string(),
                        (*variant).to_owned(),
                        hash.clone(),
                    ))
                });
            if let Some(state) = pending {
                summary = Some(summary_state_for(release, Some(state)));
                break;
            }
        }
        let state = summary.unwrap_or_else(|| {
            if pending_hashes
                .keys()
                .any(|(release_id, _)| *release_id == release.release_id)
            {
                BriefReleaseSummaryState::Pending
            } else {
                // Nothing is stored for this Release at all; the published text
                // decides whether that means "handled, no change" or "not ready".
                summary_state_for(release, None)
            }
        });
        summary_states.insert(release.release_id, state);
    }
    Ok(summary_states)
}

fn build_repos(
    releases: &[BriefReleaseRow],
    summary_states: &HashMap<i64, BriefReleaseSummaryState>,
) -> Vec<RepoRendered> {
    let mut grouped = std::collections::BTreeMap::<String, Vec<&BriefReleaseRow>>::new();
    for release in releases {
        grouped
            .entry(release.full_name.clone())
            .or_default()
            .push(release);
    }
    grouped
        .into_iter()
        .map(|(full_name, rows)| {
            let releases = rows
                .into_iter()
                .map(|release| {
                    let state = summary_states
                        .get(&release.release_id)
                        .cloned()
                        .unwrap_or(BriefReleaseSummaryState::Unavailable);
                    let (reading_version, bullets) = match &state {
                        BriefReleaseSummaryState::Ready { version, changes } => {
                            (Some(version.clone()), changes.clone())
                        }
                        _ => (None, Vec::<BriefReleaseChange>::new()),
                    };
                    ReleaseRendered {
                        release_id: release.release_id,
                        title: release.title().to_owned(),
                        html_url: release.html_url.clone(),
                        published_at: release.published_at.clone().unwrap_or_default(),
                        is_prerelease: release.is_prerelease != 0,
                        reading_version,
                        bullets,
                        status_label: brief_content::brief_release_state_label(&state),
                    }
                })
                .collect::<Vec<_>>();
            RepoRendered {
                full_name,
                releases,
            }
        })
        .collect()
}

fn has_processing_states(repos: &[RepoRendered]) -> bool {
    repos
        .iter()
        .flat_map(|repo| repo.releases.iter())
        .any(|release| release.status_label.is_some())
}

/// Accept a polished document only when it keeps the canonical shape and the
/// release and social structure of the deterministic document it replaced.
fn polish_is_acceptable(deterministic: &str, polished: &str) -> bool {
    let stripped = brief_content::strip_outer_markdown_fence(polished);
    let sanitized = brief_content::sanitize_markdown_links(stripped);
    brief_content::brief_content_is_canonical(&sanitized)
        && brief_content::preserves_release_link_sequence(deterministic, &sanitized)
        && brief_content::preserves_release_detail_presence(deterministic, &sanitized)
        && brief_content::preserves_social_summary_items(deterministic, &sanitized)
        && !brief_content::brief_has_trivial_release_publish_summaries(&sanitized)
}

async fn polish_document(
    pool: &PgPool,
    brief_id: &str,
    deterministic: &str,
    fallback_model: &str,
) -> Result<Option<String>> {
    let source_hash = postgres_content::brief_polish_source_hash(brief_id, deterministic);
    if let Some(document) =
        postgres_content::read_brief_polish_document(pool, brief_id, &source_hash)
            .await
            .context("read polished brief document")?
    {
        if polish_is_acceptable(deterministic, &document) {
            return Ok(Some(document));
        }
        return Ok(None);
    }
    let _ =
        postgres_content::admit_brief_polish_request(pool, brief_id, deterministic, fallback_model)
            .await
            .context("admit brief document polishing work")?;
    Ok(None)
}

async fn store_snapshot(
    pool: &PgPool,
    user_id: &str,
    window: &DailyWindow,
    generation_source: &str,
    markdown: &str,
    releases: &[BriefReleaseRow],
) -> Result<String> {
    let brief_id = brief_id_for(user_id, window.key_date);
    let key_date = window.key_date.to_string();
    let now = Utc::now();
    let mut tx = pool
        .begin()
        .await
        .context("begin PostgreSQL brief snapshot transaction")?;
    // The derived id names the row this engine inserts, but an existing
    // snapshot keeps its own: `id` is deliberately absent from the conflict
    // update, so an imported or placeholder row is refreshed in place. The
    // stored id is what memberships have to reference, otherwise the foreign
    // key rejects the whole transaction on exactly the rows the repair lanes
    // exist for.
    let stored_id: String = sqlx::query_scalar(
        r#"
        INSERT INTO public.briefs (
            id, user_id, date, window_start_utc, window_end_utc,
            effective_time_zone, effective_local_boundary, generation_source,
            content_markdown, created_at, updated_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
        ON CONFLICT (user_id, date) DO UPDATE SET
            window_start_utc = EXCLUDED.window_start_utc,
            window_end_utc = EXCLUDED.window_end_utc,
            effective_time_zone = EXCLUDED.effective_time_zone,
            effective_local_boundary = EXCLUDED.effective_local_boundary,
            generation_source = EXCLUDED.generation_source,
            content_markdown = EXCLUDED.content_markdown,
            updated_at = EXCLUDED.updated_at
        RETURNING id
        "#,
    )
    .bind(&brief_id)
    .bind(user_id)
    .bind(&key_date)
    .bind(window.start_utc)
    .bind(window.end_utc)
    .bind(&window.effective_time_zone)
    .bind(&window.effective_local_boundary)
    .bind(generation_source)
    .bind(markdown)
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .context("upsert PostgreSQL brief snapshot")?;

    // Memberships are the only stable brief-to-release projection: the
    // dashboard fold, release detail visibility and the brief card all read
    // them, so they are replaced in the same transaction as the snapshot.
    sqlx::query("DELETE FROM public.brief_release_memberships WHERE brief_id = $1")
        .bind(&stored_id)
        .execute(&mut *tx)
        .await
        .context("clear PostgreSQL brief memberships")?;
    for (ordinal, release) in releases.iter().enumerate() {
        sqlx::query(
            r#"
            INSERT INTO public.brief_release_memberships (brief_id, release_id, release_ts_utc, ordinal, created_at)
            VALUES ($1, $2, CASE WHEN pg_input_is_valid($3, 'timestamptz') THEN $3::timestamptz ELSE $4 END, $5, $4)
            "#,
        )
        .bind(&stored_id)
        .bind(release.release_id)
        .bind(release.published_at.as_deref().unwrap_or_default())
        .bind(now)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await
        .with_context(|| format!("insert PostgreSQL brief membership for {}", release.release_id))?;
    }
    tx.commit()
        .await
        .context("commit PostgreSQL brief snapshot")?;
    Ok(stored_id)
}

async fn generate_for_window(
    pool: &PgPool,
    user_id: &str,
    window: &DailyWindow,
    generation_source: &'static str,
    fallback_model: &str,
) -> Result<BriefOutcome> {
    if !briefs::daily_brief_window_is_closed(window, Utc::now()) {
        bail!(
            "brief window {} .. {} is not closed yet",
            window.start_utc,
            window.end_utc
        );
    }
    let summary_releases = load_window_releases(pool, user_id, window).await?;
    let social = load_window_social(pool, user_id, window).await?;
    let summary_states =
        load_summary_states(pool, user_id, &summary_releases, fallback_model).await?;
    let repos = build_repos(&summary_releases, &summary_states);
    let social_summary = brief_content::build_social_summary(&social);
    let deterministic = brief_content::sanitize_markdown_links(
        &brief_content::build_brief_markdown(&repos, &social_summary),
    );
    let brief_id = brief_id_for(user_id, window.key_date);

    let markdown = if summary_releases.is_empty() || has_processing_states(&repos) {
        deterministic
    } else {
        polish_document(pool, &brief_id, &deterministic, fallback_model)
            .await?
            .unwrap_or(deterministic)
    };

    let stored = store_snapshot(
        pool,
        user_id,
        window,
        generation_source,
        &markdown,
        &summary_releases,
    )
    .await?;
    Ok(BriefOutcome {
        brief_id: stored,
        key_date: window.key_date.to_string(),
        releases: summary_releases.len(),
        social_events: social.len(),
        generation_source,
    })
}

/// Body of `brief.generate` and `brief.daily_slot`.
pub(crate) async fn generate_from_task(
    pool: &PgPool,
    task: BriefTask<'_>,
    defaults: &BriefDefaults,
    user_id: &str,
    fallback_model: &str,
) -> Result<BriefOutcome> {
    let (window_source, window) = resolve_window(pool, defaults, user_id, task.payload).await?;
    let generation_source = if task.source == API_GENERATE_TASK_SOURCE {
        MANUAL
    } else {
        SCHEDULED
    };
    let outcome = match generate_for_window(
        pool,
        user_id,
        &window,
        generation_source,
        fallback_model,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            // Record the failure on an existing snapshot so the retry lane can
            // pick the window up again instead of losing it silently.
            if let StoredBriefRowWindow::Stored(stored) = &window_source {
                mark_refresh_failure(pool, &stored.id, CONTENT_REFRESH_FAILED).await?;
            }
            return Err(error);
        }
    };
    Ok(outcome)
}

async fn mark_refresh_failure(
    pool: &PgPool,
    brief_id: &str,
    generation_source: &str,
) -> Result<()> {
    sqlx::query("UPDATE public.briefs SET generation_source = $2, updated_at = $3 WHERE id = $1")
        .bind(brief_id)
        .bind(generation_source)
        .bind(Utc::now())
        .execute(pool)
        .await
        .context("mark PostgreSQL brief refresh failure")?;
    Ok(())
}

/// Rewrite one stored snapshot from its own key date.
///
/// The effective time zone comes from the snapshot; a legacy row that never had
/// one falls back to the user's current preference, which is the only window
/// information such a row carries.
async fn regenerate_stored(
    pool: &PgPool,
    defaults: &BriefDefaults,
    stored: &StoredBriefRow,
    generation_source: &'static str,
    failure_source: &str,
    fallback_model: &str,
) -> Result<bool> {
    let window = match stored_window(stored) {
        Some(window) => Some(window),
        None => match NaiveDate::parse_from_str(stored.date.trim(), "%Y-%m-%d") {
            Ok(key_date) => load_preferences(pool, defaults, &stored.user_id)
                .await
                .ok()
                .and_then(|preferences| window_for(&preferences.time_zone, key_date).ok()),
            Err(_) => None,
        },
    };
    let Some(window) = window else {
        mark_refresh_failure(pool, &stored.id, failure_source).await?;
        return Ok(false);
    };
    match generate_for_window(
        pool,
        &stored.user_id,
        &window,
        generation_source,
        fallback_model,
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(error) => {
            mark_refresh_failure(pool, &stored.id, failure_source).await?;
            // The marker says a row failed; only this says why. A systemic
            // failure would otherwise mark every candidate and still report a
            // green batch with nothing to distinguish it from an idle sweep.
            tracing::warn!(
                brief_id = %stored.id,
                user_id = %stored.user_id,
                %error,
                "stored brief rebuild failed"
            );
            Ok(false)
        }
    }
}

/// One page of the history recompute sweep.
///
/// Its candidate set shrinks as rows are processed, so ordering by `updated_at`
/// is enough for progress and no cursor is needed.
fn history_candidates_query(predicate: &str) -> String {
    format!(
        r#"
        SELECT id, user_id, date, effective_time_zone, content_markdown,
               created_at::text AS created_at
        FROM public.briefs
        WHERE {predicate}
        ORDER BY updated_at ASC, id ASC
        LIMIT $1
        "#
    )
}

/// One page of the refresh sweep, ordered by the cursor.
///
/// `created_at` is the progress key because it never changes: a repaired snapshot
/// keeps it, so the work a page triggers cannot invalidate the cursor. The value
/// and the comparison both go through text, so a migrated schema and an imported
/// one whose brief timestamps are text behave the same.
fn refresh_candidates_query(predicate: &str) -> String {
    format!(
        r#"
        SELECT id, user_id, date, effective_time_zone, content_markdown,
               created_at::text AS created_at
        FROM public.briefs
        WHERE {predicate}
          AND pg_input_is_valid(created_at::text, 'timestamptz')
          AND ($1::text IS NULL OR (created_at::text::timestamptz, id) > ($1::text::timestamptz, $2))
        ORDER BY created_at::text::timestamptz ASC, id ASC
        LIMIT $3
        "#
    )
}

async fn load_refresh_cursor(pool: &PgPool) -> Result<(Option<String>, String)> {
    let row = sqlx::query_as::<_, (Option<String>, String)>(
        "SELECT last_created_at, last_brief_id FROM public.brief_refresh_cursor WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .context("read PostgreSQL brief refresh cursor")?;
    Ok(row.unwrap_or((None, String::new())))
}

async fn store_refresh_cursor(pool: &PgPool, cursor: Option<&(String, String)>) -> Result<()> {
    let (created_at, brief_id) = match cursor {
        Some((created_at, brief_id)) => (Some(created_at.as_str()), brief_id.as_str()),
        None => (None, ""),
    };
    sqlx::query(
        "INSERT INTO public.brief_refresh_cursor (id, last_created_at, last_brief_id, last_run_at, updated_at) VALUES (1, $1, $2, now(), now()) ON CONFLICT (id) DO UPDATE SET last_created_at = EXCLUDED.last_created_at, last_brief_id = EXCLUDED.last_brief_id, last_run_at = EXCLUDED.last_run_at, updated_at = EXCLUDED.updated_at",
    )
    .bind(created_at)
    .bind(brief_id)
    .execute(pool)
    .await
    .context("store PostgreSQL brief refresh cursor")?;
    Ok(())
}

/// Cursor to store after one page.
///
/// `None` restarts the pass from the oldest row. The cursor only advances past
/// rows this run finished with, so a page cut short by the repair budget leaves
/// its remaining rows to the next run instead of skipping them.
fn next_refresh_cursor(
    examined: usize,
    page_limit: i64,
    stopped_at_batch: bool,
    last_examined: Option<(String, String)>,
) -> Option<(String, String)> {
    if examined == 0 {
        return None;
    }
    if stopped_at_batch || examined as i64 == page_limit {
        return last_examined;
    }
    None
}

/// `brief.refresh_content`: regenerate stored snapshots whose body no longer
/// satisfies the V2 content contract.
///
/// The candidate predicate cannot shrink as rows are examined — "needs refresh"
/// is the Rust-side V2 canonical contract — so the lane walks the table behind a
/// cursor instead of re-reading its oldest page every run. A pass that reaches the
/// end of the table restarts from the oldest row on the next run.
pub(crate) async fn refresh_content_batch(
    pool: &PgPool,
    defaults: &BriefDefaults,
    fallback_model: &str,
) -> Result<usize> {
    let predicate = format!(
        "generation_source NOT IN ('{LEGACY}', '{HISTORY_RECOMPUTE_FAILED}', '{CONTENT_REFRESH_FAILED}') AND content_markdown <> ''"
    );
    let page_limit = REPAIR_BATCH * REPAIR_SCAN_FACTOR;
    let (after_created_at, after_id) = load_refresh_cursor(pool).await?;
    let candidates = sqlx::query_as::<_, StoredBriefRow>(&refresh_candidates_query(&predicate))
        .bind(after_created_at.as_deref())
        .bind(after_id.as_str())
        .bind(page_limit)
        .fetch_all(pool)
        .await
        .context("load PostgreSQL brief refresh candidates")?;
    let examined = candidates.len();
    let mut repaired = 0usize;
    let mut last_examined: Option<(String, String)> = None;
    let mut stopped_at_batch = false;
    for stored in candidates {
        if repaired as i64 >= REPAIR_BATCH {
            stopped_at_batch = true;
            break;
        }
        if brief_content::brief_content_needs_refresh(&stored.content_markdown)
            && regenerate_stored(
                pool,
                defaults,
                &stored,
                CONTENT_REFRESH,
                CONTENT_REFRESH_FAILED,
                fallback_model,
            )
            .await?
        {
            repaired += 1;
        }
        last_examined = Some((stored.created_at.clone(), stored.id.clone()));
    }
    let cursor = next_refresh_cursor(examined, page_limit, stopped_at_batch, last_examined);
    store_refresh_cursor(pool, cursor.as_ref()).await?;
    Ok(repaired)
}

/// `brief.history_recompute`: give imported briefs a real window and their
/// memberships, or record that they cannot be rebuilt.
pub(crate) async fn recompute_history_batch(
    pool: &PgPool,
    defaults: &BriefDefaults,
    fallback_model: &str,
) -> Result<usize> {
    let predicate = format!(
        "(generation_source IN ('{LEGACY}', '{HISTORY_RECOMPUTE_FAILED}') OR window_start_utc IS NULL OR window_end_utc IS NULL OR effective_time_zone IS NULL OR effective_local_boundary IS NULL)"
    );
    let candidates = sqlx::query_as::<_, StoredBriefRow>(&history_candidates_query(&predicate))
        .bind(REPAIR_BATCH * REPAIR_SCAN_FACTOR)
        .fetch_all(pool)
        .await
        .context("load PostgreSQL brief history recompute candidates")?;
    let mut recomputed = 0usize;
    for stored in candidates {
        if recomputed as i64 >= REPAIR_BATCH {
            break;
        }
        if regenerate_stored(
            pool,
            defaults,
            &stored,
            HISTORY_RECOMPUTE,
            HISTORY_RECOMPUTE_FAILED,
            fallback_model,
        )
        .await?
        {
            recomputed += 1;
        }
    }
    Ok(recomputed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    fn defaults() -> BriefDefaults {
        BriefDefaults {
            time_zone: "UTC".to_owned(),
            local_time: NaiveTime::from_hms_opt(6, 0, 0).expect("06:00 is valid"),
        }
    }

    fn key_date(raw: &str) -> NaiveDate {
        NaiveDate::parse_from_str(raw, "%Y-%m-%d").expect("valid key date")
    }

    #[test]
    fn brief_id_is_stable_per_user_and_key_date() {
        assert_eq!(
            brief_id_for("user-a", key_date("2026-12-05")),
            "user-a:2026-12-05"
        );
    }

    #[test]
    fn the_refresh_cursor_advances_only_past_finished_rows() {
        let last = Some((
            "2026-12-05 00:00:00+00".to_owned(),
            "user-a:2026-12-05".to_owned(),
        ));
        // A pass that reached the end of the table starts over from the oldest
        // row instead of remembering where it stopped.
        assert!(next_refresh_cursor(0, 100, false, None).is_none());
        assert!(next_refresh_cursor(30, 100, false, last.clone()).is_none());
        // A full page, or a page cut short by the repair budget, resumes after
        // the last row this run finished with.
        assert_eq!(next_refresh_cursor(100, 100, false, last.clone()), last);
        assert_eq!(next_refresh_cursor(30, 100, true, last.clone()), last);
        assert!(next_refresh_cursor(30, 100, true, None).is_none());
    }

    #[test]
    fn the_window_is_the_natural_day_of_the_key_date_in_the_user_zone() {
        let window =
            window_for("Asia/Shanghai", key_date("2026-12-05")).expect("natural-day window");
        assert_eq!(window.start_utc.to_rfc3339(), "2026-12-04T16:00:00+00:00");
        assert_eq!(window.end_utc.to_rfc3339(), "2026-12-05T16:00:00+00:00");
        assert_eq!(window.effective_time_zone, "Asia/Shanghai");
        assert_eq!(window.effective_local_boundary, "00:00");
    }

    #[test]
    fn a_polished_document_must_keep_the_canonical_structure() {
        let deterministic = "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/acme/rocket/releases/tag/v1.0.0?from=briefs) · 2026-12-05T02:00:00Z\n  - 修复：重试不再丢弃队列。\n\n## 获星与关注\n\n- 本时间窗口内没有新的获星或关注动态。\n";
        assert!(brief_content::brief_content_is_canonical(deterministic));
        assert!(polish_is_acceptable(deterministic, deterministic));

        // Keeping the structure while rewriting the bullet is the whole point of
        // the polish stage.
        let polished =
            deterministic.replace("修复：重试不再丢弃队列。", "修复重试时丢失队列项的问题。");
        assert!(polish_is_acceptable(deterministic, &polished));

        // An outer fence is stripped before the comparison, so it survives.
        let fenced = format!("```markdown\n{deterministic}```");
        assert!(polish_is_acceptable(deterministic, &fenced));

        // Losing the social section, turning the sub-bullet into a paragraph, or
        // dropping the release main line must be rejected.
        let without_social = deterministic.replace("## 获星与关注\n", "");
        assert!(!polish_is_acceptable(deterministic, &without_social));
        let paragraph =
            deterministic.replace("  - 修复：重试不再丢弃队列。", "修复：重试不再丢弃队列。");
        assert!(!polish_is_acceptable(deterministic, &paragraph));
        let dropped_release = deterministic.replace(
            "- [v1.0.0](/acme/rocket/releases/tag/v1.0.0?from=briefs) · 2026-12-05T02:00:00Z\n  - 修复：重试不再丢弃队列。\n",
            "",
        );
        assert!(!polish_is_acceptable(deterministic, &dropped_release));

        // Real social activity must survive the polish: swapping the items for
        // the empty state is the loss this check exists for.
        let with_activity = concat!(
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
        assert!(brief_content::brief_content_is_canonical(with_activity));
        assert!(polish_is_acceptable(with_activity, with_activity));
        let emptied = with_activity.replace(
            "### 获星\n\n- [acme/rocket](https://github.com/acme/rocket)：@alice、@bob\n\n### 关注\n\n- @carol\n",
            "- 本时间窗口内没有新的获星或关注动态。\n",
        );
        assert_ne!(emptied, with_activity, "the social items are the point");
        assert!(!polish_is_acceptable(with_activity, &emptied));
    }

    /// One generation end to end: window, release selection, social section,
    /// snapshot fields, memberships and the repair batches.
    #[tokio::test]
    #[ignore = "requires TEST_PG_TASKS_URL pointing at an isolated PostgreSQL 18 cluster"]
    async fn postgres_brief_generation_writes_window_social_and_memberships() -> anyhow::Result<()>
    {
        let admin_url = std::env::var("TEST_PG_TASKS_URL")?;
        let admin = PgPool::connect(&admin_url).await?;
        let database = format!("brief_engine_{}", crate::local_id::generate_local_id());
        sqlx::query(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await?;
        let mut url = url::Url::parse(&admin_url)?;
        url.set_path(&database);
        let pool = PgPool::connect(url.as_str()).await?;
        let result = async {
            create_brief_schema(&pool).await?;
            seed_brief_user(&pool).await?;

            // A Release whose published text states no change keeps only the
            // retained summary projection, seeded here through the same source
            // hash the pipeline computes.
            let legacy_hash = crate::postgres_content::load_release_smart_requests(
                &pool,
                &[(9003_i64, "smart".to_owned())],
            )
            .await?
            .remove(&(9003_i64, "smart".to_owned()))
            .expect("the retained summary identity has a source hash");
            sqlx::query(
                "INSERT INTO public.content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, payload_json, updated_at) VALUES ('p-legacy', 'release', '9003', 'polishing', 'smart', 'zh-CN', $1, $2, $3, now())",
            )
            .bind(&legacy_hash)
            .bind(crate::content_processing::GLOBAL_PROTOCOL_VERSION)
            .bind(json!({"title_zh": "v9.0.0", "summary_md": "- 旧摘要"}).to_string())
            .execute(&pool)
            .await?;

            // A changed Release in the same authorised repository is the case
            // the retirement decides: were the retired summary still readable,
            // its payload would be rendered instead of a processing state.
            sqlx::query(
                "INSERT INTO public.repo_releases (id, repo_id, release_id, tag_name, name, body, html_url, published_at, is_prerelease, is_draft, updated_at) VALUES ('rel-9004', 43, 9004, 'v9.1.0', 'v9.1.0', 'feat: 新增润色流水线', 'https://github.com/acme/legacy/releases/tag/v9.1.0', '2026-12-05T06:00:00Z', 0, 0, '2026-12-05T06:00:00Z')",
            )
            .execute(&pool)
            .await?;
            let changed_hash = crate::postgres_content::load_release_smart_requests(
                &pool,
                &[(9004_i64, "smart".to_owned())],
            )
            .await?
            .remove(&(9004_i64, "smart".to_owned()))
            .expect("the retired summary identity of a changed Release has a source hash");
            sqlx::query(
                "INSERT INTO public.content_result_projections (id, canonical_resource_type, canonical_resource_id, pipeline, variant, target_lang, source_hash, protocol_version, payload_json, updated_at) VALUES ('p-retired-changed', 'release', '9004', 'polishing', 'smart', 'zh-CN', $1, $2, $3, now())",
            )
            .bind(&changed_hash)
            .bind(crate::content_processing::GLOBAL_PROTOCOL_VERSION)
            .bind(json!({"title_zh": "v9.1.0", "summary_md": "- 旧摘要不得外泄"}).to_string())
            .execute(&pool)
            .await?;

            let payload = json!({
                "user_id": "user-brief",
                "key_date": "2026-12-05",
                "time_zone": "Asia/Shanghai",
                "effective_local_boundary": "00:00",
                "trigger": "schedule",
            });
            let outcome = generate_from_task(
                &pool,
                BriefTask {
                    source: "scheduler",
                    payload: &payload,
                },
                &defaults(),
                "user-brief",
                "",
            )
            .await?;
            assert_eq!(outcome.key_date, "2026-12-05");
            assert_eq!(outcome.releases, 3, "every in-window release is briefed");
            assert_eq!(outcome.generation_source, SCHEDULED);

            let (date, start, end, zone, boundary, source, markdown): (
                String,
                String,
                String,
                String,
                String,
                String,
                String,
            ) = sqlx::query_as(
                "SELECT date, window_start_utc::text, window_end_utc::text, effective_time_zone, effective_local_boundary, generation_source, content_markdown FROM public.briefs WHERE id = $1",
            )
            .bind(&outcome.brief_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(date, "2026-12-05");
            assert_eq!(start, "2026-12-04 16:00:00+00");
            assert_eq!(end, "2026-12-05 16:00:00+00");
            assert_eq!(zone, "Asia/Shanghai");
            assert_eq!(boundary, "00:00");
            assert_eq!(source, SCHEDULED);
            assert!(markdown.starts_with("## 项目更新"), "V2 body, no h1: {markdown}");
            assert!(markdown.contains("### [acme/rocket](https://github.com/acme/rocket)"));
            assert!(
                markdown.contains("/acme/rocket/releases/tag/v1.0.0?from=briefs"),
                "the release main line must be the internal brief link: {markdown}"
            );
            assert!(
                markdown.contains("### 获星") && markdown.contains("@alice"),
                "stars in the window must reach the social section: {markdown}"
            );
            assert!(brief_content::brief_content_is_canonical(&markdown));

            let memberships: Vec<i64> = sqlx::query_scalar(
                "SELECT release_id FROM public.brief_release_memberships WHERE brief_id = $1 ORDER BY ordinal ASC",
            )
            .bind(&outcome.brief_id)
            .fetch_all(&pool)
            .await?;
            assert_eq!(memberships, vec![9004, 9003, 9001], "newest first");

            // A Release with no valuable change keeps its compact record: the
            // retained summary is neither turned into bullets nor reported as a
            // contract incompatibility, and it appears on the line as a plain
            // release link.
            let retained_line = markdown
                .lines()
                .find(|line| line.contains("/acme/legacy/releases/tag/v9.0.0"))
                .expect("a no-change Release keeps its main line");
            assert!(
                !retained_line.contains("阅读内容"),
                "a no-change Release carries no processing label: {retained_line}"
            );
            // The retired summary variant must not be read: were it still in the
            // audience set, its payload (which carries no `reading`) would raise
            // an incompatible state instead of an unavailable one. Asserting on
            // the label is what makes this observable — the summary text itself
            // is never rendered into the brief.
            let changed_line = markdown
                .lines()
                .find(|line| line.contains("/acme/legacy/releases/tag/v9.1.0"))
                .expect("a changed Release keeps its main line");
            assert!(
                changed_line.contains("阅读内容暂不可用"),
                "a changed Release with no current reading is unavailable: {changed_line}"
            );
            assert!(
                !changed_line.contains("阅读内容格式不兼容"),
                "the retired summary variant must not be read: {changed_line}"
            );

            // The same window rewritten in place keeps the snapshot identity.
            let created_at: String = sqlx::query_scalar(
                "SELECT created_at::text FROM public.briefs WHERE id = $1",
            )
            .bind(&outcome.brief_id)
            .fetch_one(&pool)
            .await?;
            let repeat = generate_from_task(
                &pool,
                BriefTask {
                    source: "scheduler",
                    payload: &payload,
                },
                &defaults(),
                "user-brief",
                "",
            )
            .await?;
            assert_eq!(repeat.brief_id, outcome.brief_id);
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.briefs")
                .fetch_one(&pool)
                .await?;
            assert_eq!(rows, 1, "one snapshot per user and key date");
            let created_after: String = sqlx::query_scalar(
                "SELECT created_at::text FROM public.briefs WHERE id = $1",
            )
            .bind(&outcome.brief_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(created_after, created_at);

            // The scheduler payload is the engine's input contract: seed the due
            // hour slot, enqueue through the real lane, then feed the enqueued
            // payload straight back in.
            sqlx::query(
                "INSERT INTO public.daily_brief_hour_slots (hour_utc, enabled, updated_at) VALUES (22, 1, '2026-12-05T00:00:00Z')",
            )
            .execute(&pool)
            .await?;
            let lane_now =
                chrono::DateTime::parse_from_rfc3339("2026-12-05T22:30:00Z")?.with_timezone(&Utc);
            let lane_defaults = crate::postgres_scheduler::SchedulerDefaults {
                time_zone: "UTC".to_owned(),
                local_time: NaiveTime::from_hms_opt(6, 0, 0).expect("06:00 is valid"),
            };
            assert_eq!(
                crate::postgres_scheduler::enqueue_daily_brief_slot_if_due(
                    &pool,
                    &lane_defaults,
                    lane_now,
                )
                .await?
                .len(),
                1,
                "the due local hour enqueues exactly one daily slot"
            );
            assert!(
                crate::postgres_scheduler::enqueue_daily_brief_slot_if_due(
                    &pool,
                    &lane_defaults,
                    lane_now,
                )
                .await?
                .is_empty(),
                "a claimed hour slot is not dispatched twice"
            );
            let enqueued: Value = serde_json::from_str(
                &sqlx::query_scalar::<_, String>(
                    "SELECT payload_json FROM public.job_tasks WHERE task_type = 'brief.daily_slot'",
                )
                .fetch_one(&pool)
                .await?,
            )?;
            assert_eq!(enqueued["key_date"], json!("2026-12-05"));
            assert_eq!(enqueued["time_zone"], json!("Asia/Shanghai"));
            assert_eq!(
                enqueued["window_start_utc"],
                json!("2026-12-04T16:00:00+00:00")
            );
            let from_lane = generate_from_task(
                &pool,
                BriefTask {
                    source: "scheduler",
                    payload: &enqueued,
                },
                &defaults(),
                "user-brief",
                "",
            )
            .await?;
            assert_eq!(from_lane.key_date, "2026-12-05");
            assert_eq!(from_lane.brief_id, outcome.brief_id);

            // No social activity in the window still emits the section with its
            // empty state; the brief never silently drops a required chapter.
            sqlx::query("DELETE FROM public.social_activity_events")
                .execute(&pool)
                .await?;
            let quiet = generate_from_task(
                &pool,
                BriefTask {
                    source: "scheduler",
                    payload: &payload,
                },
                &defaults(),
                "user-brief",
                "",
            )
            .await?;
            assert_eq!(quiet.social_events, 0);
            let quiet_markdown: String =
                sqlx::query_scalar("SELECT content_markdown FROM public.briefs WHERE id = $1")
                    .bind(&quiet.brief_id)
                    .fetch_one(&pool)
                    .await?;
            assert!(
                quiet_markdown.contains(&format!(
                    "## 获星与关注\n\n{}\n",
                    brief_content::EMPTY_SOCIAL_ACTIVITY
                )),
                "an empty window still emits the social section: {quiet_markdown}"
            );

            // A legacy-format body in the same window is repaired in place.
            sqlx::query(
                "UPDATE public.briefs SET content_markdown = '## 项目更新\n', generation_source = $2 WHERE id = $1",
            )
            .bind(&outcome.brief_id)
            .bind(SCHEDULED)
            .execute(&pool)
            .await?;
            assert_eq!(refresh_content_batch(&pool, &defaults(), "").await?, 1);
            let repaired: String =
                sqlx::query_scalar("SELECT content_markdown FROM public.briefs WHERE id = $1")
                    .bind(&outcome.brief_id)
                    .fetch_one(&pool)
                    .await?;
            assert!(brief_content::brief_content_is_canonical(&repaired));

            // An imported snapshot keeps the id the SQLite runtime gave it, so
            // the memberships the repair writes must reference that row and not
            // the id this engine would have derived.
            sqlx::query(
                "INSERT INTO public.briefs (id, user_id, date, generation_source, content_markdown, created_at, updated_at) VALUES ('k3m1mportedSnapshot', 'user-brief', '2026-12-03', 'legacy', '## 项目更新\n', now(), now())",
            )
            .execute(&pool)
            .await?;
            // A second imported snapshot whose window does hold a Release is the
            // case the foreign key used to reject outright.
            sqlx::query(
                "INSERT INTO public.users (id, daily_brief_time_zone) VALUES ('user-imported', 'Asia/Shanghai')",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.test_visible_repos (user_id, repo_id, full_name) VALUES ('user-imported', 42, 'acme/rocket')",
            )
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO public.briefs (id, user_id, date, generation_source, content_markdown, created_at, updated_at) VALUES ('m1mportedWithWindow', 'user-imported', '2026-12-05', 'legacy', '## 项目更新\n', now(), now())",
            )
            .execute(&pool)
            .await?;
            assert_eq!(recompute_history_batch(&pool, &defaults(), "").await?, 2);
            let (zone, boundary, source): (String, String, String) = sqlx::query_as(
                "SELECT effective_time_zone, effective_local_boundary, generation_source FROM public.briefs WHERE id = 'k3m1mportedSnapshot'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(zone, "Asia/Shanghai");
            assert_eq!(boundary, "00:00");
            assert_eq!(source, HISTORY_RECOMPUTE);
            let memberships: Vec<i64> = sqlx::query_scalar(
                "SELECT release_id FROM public.brief_release_memberships WHERE brief_id = 'm1mportedWithWindow' ORDER BY ordinal ASC",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(
                memberships,
                vec![9001],
                "the imported window is projected under its stored id"
            );
            let derived_rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.briefs WHERE id IN ('user-brief:2026-12-03', 'user-imported:2026-12-05')",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(derived_rows, 0, "the derived names never become rows");
            let derived_memberships: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM public.brief_release_memberships WHERE brief_id IN ('user-brief:2026-12-03', 'user-imported:2026-12-05')",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                derived_memberships, 0,
                "memberships never key on the derived name"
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

    async fn seed_brief_user(pool: &PgPool) -> anyhow::Result<()> {
        sqlx::raw_sql(
            r#"
            INSERT INTO public.users (id, daily_brief_time_zone) VALUES ('user-brief', 'Asia/Shanghai');
            INSERT INTO public.admin_runtime_settings (id, daily_brief_schedule_local_time, llm_models_json) VALUES (1, '06:00', '');
            INSERT INTO public.test_visible_repos (user_id, repo_id, full_name) VALUES ('user-brief', 42, 'acme/rocket');
            INSERT INTO public.test_visible_repos (user_id, repo_id, full_name, is_private) VALUES ('user-brief', 43, 'acme/legacy', 1);
            INSERT INTO public.repo_releases (id, repo_id, release_id, tag_name, name, body, html_url, published_at, is_prerelease, is_draft, updated_at) VALUES
                ('rel-9001', 42, 9001, 'v1.0.0', 'v1.0.0', 'fix: retry keeps the queue', 'https://github.com/acme/rocket/releases/tag/v1.0.0', '2026-12-05T02:00:00Z', 0, 0, '2026-12-05T02:00:00Z'),
                ('rel-9002', 42, 9002, 'v1.1.0', 'v1.1.0', 'next window', 'https://github.com/acme/rocket/releases/tag/v1.1.0', '2026-12-06T02:00:00Z', 0, 0, '2026-12-06T02:00:00Z'),
                ('rel-9003', 43, 9003, 'v9.0.0', 'v9.0.0', '完整变更日志', 'https://github.com/acme/legacy/releases/tag/v9.0.0', '2026-12-05T04:00:00Z', 0, 0, '2026-12-05T04:00:00Z');
            INSERT INTO public.social_activity_events (id, user_id, kind, repo_id, repo_full_name, actor_github_user_id, actor_login, occurred_at, created_at) VALUES
                ('star-1', 'user-brief', 'repo_star_received', 42, 'acme/rocket', 7, 'alice', '2026-12-05T03:00:00Z', '2026-12-05T03:00:00Z');
            "#,
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    /// The minimum schema the engine reads, so the test exercises the real SQL
    /// shape without a full migrated database.
    async fn create_brief_schema(pool: &PgPool) -> anyhow::Result<()> {
        sqlx::raw_sql(
            r#"
            CREATE TABLE public.users (
                id text PRIMARY KEY,
                is_disabled bigint NOT NULL DEFAULT 0,
                paused_at text,
                daily_brief_time_zone text,
                include_own_releases bigint NOT NULL DEFAULT 0
            );
            CREATE TABLE public.admin_runtime_settings (
                id bigint PRIMARY KEY,
                daily_brief_schedule_local_time text NOT NULL DEFAULT '06:00',
                llm_models_json text NOT NULL DEFAULT '',
                sync_auto_fetch_interval_minutes bigint,
                sync_auto_fetch_effective_at text,
                star_sync_delta_interval_minutes bigint,
                retry_recent_failures_interval_minutes bigint,
                webhook_push_audit_interval_days bigint
            );
            CREATE TABLE public.daily_brief_hour_slots (
                hour_utc bigint PRIMARY KEY CHECK (hour_utc >= 0 AND hour_utc <= 23),
                enabled bigint NOT NULL DEFAULT 1,
                last_dispatch_at text,
                updated_at text NOT NULL
            );
            CREATE TABLE public.job_tasks (
                id text PRIMARY KEY,
                task_type text NOT NULL,
                status text NOT NULL,
                source text NOT NULL,
                requested_by text,
                payload_json text NOT NULL,
                cancel_requested bigint NOT NULL DEFAULT 0,
                created_at timestamptz NOT NULL,
                updated_at timestamptz NOT NULL
            );
            CREATE TABLE public.job_task_events (
                id text PRIMARY KEY,
                task_id text NOT NULL REFERENCES public.job_tasks(id) ON DELETE CASCADE,
                event_type text NOT NULL,
                payload_json text NOT NULL,
                created_at timestamptz NOT NULL
            );
            CREATE TABLE public.repo_releases (
                id text PRIMARY KEY,
                repo_id bigint NOT NULL,
                release_id bigint NOT NULL UNIQUE,
                tag_name text NOT NULL,
                name text,
                body text,
                html_url text NOT NULL,
                published_at text,
                created_at text,
                is_prerelease bigint NOT NULL DEFAULT 0,
                is_draft bigint NOT NULL DEFAULT 0,
                updated_at text NOT NULL,
                detected_at text
            );
            CREATE TABLE public.test_visible_repos (
                user_id text NOT NULL,
                repo_id bigint NOT NULL,
                full_name text NOT NULL,
                is_private bigint
            );
            CREATE VIEW public.user_release_visible_repos AS
                SELECT user_id, repo_id, full_name, is_private FROM public.test_visible_repos;
            CREATE TABLE public.public_repo_release_usage (
                repo_id bigint NOT NULL,
                access_kind text,
                last_sync_status text
            );
            CREATE TABLE public.social_activity_events (
                id text PRIMARY KEY,
                user_id text NOT NULL,
                kind text NOT NULL,
                repo_id bigint,
                repo_full_name text,
                actor_github_user_id bigint NOT NULL,
                actor_login text NOT NULL,
                actor_html_url text,
                occurred_at text NOT NULL,
                created_at text NOT NULL
            );
            CREATE TABLE public.briefs (
                id text PRIMARY KEY,
                user_id text NOT NULL,
                date text NOT NULL,
                window_start_utc timestamptz,
                window_end_utc timestamptz,
                effective_time_zone text,
                effective_local_boundary text,
                generation_source text NOT NULL DEFAULT 'legacy',
                content_markdown text NOT NULL,
                created_at timestamptz NOT NULL,
                updated_at timestamptz NOT NULL
            );
            CREATE UNIQUE INDEX idx_briefs_user_date_unique ON public.briefs (user_id, date);
            CREATE TABLE public.brief_release_memberships (
                brief_id text NOT NULL REFERENCES public.briefs(id) ON DELETE CASCADE,
                release_id bigint NOT NULL,
                release_ts_utc timestamptz NOT NULL,
                ordinal integer NOT NULL,
                created_at timestamptz NOT NULL,
                PRIMARY KEY (brief_id, release_id)
            );
            CREATE TABLE public.brief_refresh_cursor (
                id bigint PRIMARY KEY CHECK (id = 1),
                last_created_at text,
                last_brief_id text NOT NULL DEFAULT '',
                last_run_at timestamptz,
                updated_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE public.content_result_projections (
                id text,
                canonical_resource_type text,
                canonical_resource_id text,
                pipeline text,
                variant text,
                target_lang text,
                source_hash text,
                protocol_version text,
                payload_json text,
                updated_at timestamptz
            );
            CREATE TABLE public.content_work_items (
                id text,
                canonical_resource_type text,
                canonical_resource_id text,
                pipeline text,
                variant text,
                target_lang text,
                source_hash text,
                protocol_version text,
                status text,
                failure_class text,
                updated_at timestamptz
            );
            CREATE TABLE public.content_current_result_projections (
                identity_id text PRIMARY KEY,
                payload_json text
            );
            "#,
        )
        .execute(pool)
        .await?;
        Ok(())
    }
}
