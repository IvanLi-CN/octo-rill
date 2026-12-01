//! Public metrics runtime for the anonymous repository governance endpoint.
//!
//! One aggregate pass over [`postgres_repo_governance`] produces the current
//! values, the hourly sample and the 5 minute cache entry. The route owns its
//! own state, CORS policy and per-IP limiter so it never touches the session
//! cookie layer or the credential CORS policy of the authenticated API.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::{
    sync::{Mutex, RwLock},
    time,
};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::warn;

use crate::postgres_repo_governance;

/// Route served by the isolated public router.
pub(crate) const PUBLIC_ROUTE: &str = "/api/public/metrics/v1/octo-rill";

/// Serialized snapshots are reused for five minutes.
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// Upper bound of one refresh, covering the aggregate query and the sample write.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum trend points returned to clients.
const TREND_POINTS: usize = 12;
/// Samples older than this many UTC hours are pruned.
const TREND_RETENTION_HOURS: i64 = 24;
/// HTTP cache policy of successful responses.
const CACHE_CONTROL: &str = "public, max-age=60, stale-while-revalidate=300";
/// Per-IP rate limit window.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
/// Requests allowed per IP in one window.
const RATE_LIMIT_REQUESTS_PER_WINDOW: u16 = 120;
/// Bound on the per-IP limiter map.
const RATE_LIMIT_MAX_CLIENTS: usize = 4096;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stat<T> {
    value: T,
    trend: Vec<T>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PublicSnapshot {
    deduplicated_repositories: Stat<i64>,
    pressure: Stat<f64>,
    freshness: Vec<u8>,
}

struct CachedSnapshot {
    body: Bytes,
    etag: HeaderValue,
    refreshed_at: Instant,
}

struct CurrentAggregate {
    deduplicated_repositories: i64,
    pressure: f64,
    freshness: Vec<u8>,
}

#[derive(Debug)]
struct RateBucket {
    window_started_at: Instant,
    last_seen_at: Instant,
    request_count: u16,
}

/// Process-wide cache, single-flight refresh and per-IP limiter.
pub(crate) struct PublicMetricsService {
    pool: PgPool,
    cached: RwLock<Option<Arc<CachedSnapshot>>>,
    refresh: Mutex<()>,
    rate_limiter: Mutex<HashMap<IpAddr, RateBucket>>,
}

impl PublicMetricsService {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self {
            pool,
            cached: RwLock::new(None),
            refresh: Mutex::new(()),
            rate_limiter: Mutex::new(HashMap::new()),
        }
    }

    /// Serve a cached snapshot, refreshing it at most once per expiry.
    ///
    /// A failed or timed out refresh keeps the last successful snapshot; a
    /// deployment that never succeeded returns `None` so the route can answer
    /// `503` without inventing values.
    async fn snapshot(&self) -> Option<Arc<CachedSnapshot>> {
        let now = Instant::now();
        if let Some(snapshot) = self.fresh_snapshot(now).await {
            return Some(snapshot);
        }

        match time::timeout(REFRESH_TIMEOUT, self.refreshed_snapshot()).await {
            Ok(Ok(snapshot)) => Some(snapshot),
            Ok(Err(error)) => {
                warn!(
                    error = %error,
                    "public metrics refresh failed; serving the last known snapshot"
                );
                self.cached.read().await.clone()
            }
            Err(_) => {
                warn!("public metrics refresh exceeded its 3 second budget");
                self.cached.read().await.clone()
            }
        }
    }

    async fn fresh_snapshot(&self, now: Instant) -> Option<Arc<CachedSnapshot>> {
        let cached = self.cached.read().await.clone();
        select_fresh(cached, now)
    }

    /// Serialize concurrent expired requests so only one aggregate runs.
    async fn refreshed_snapshot(&self) -> Result<Arc<CachedSnapshot>> {
        let _refresh = self.refresh.lock().await;
        if let Some(snapshot) = self.fresh_snapshot(Instant::now()).await {
            return Ok(snapshot);
        }
        self.refresh().await
    }

    async fn refresh(&self) -> Result<Arc<CachedSnapshot>> {
        let sampled_at = Utc::now();
        let current = aggregate(&self.pool).await?;
        let mut transaction = self
            .pool
            .begin()
            .await
            .context("begin public metrics sample transaction")?;
        let trend = store_hourly_sample(&mut transaction, &current, sampled_at).await?;
        transaction
            .commit()
            .await
            .context("commit public metrics sample transaction")?;

        let payload = PublicSnapshot {
            deduplicated_repositories: Stat {
                value: current.deduplicated_repositories,
                trend: trend.iter().map(|sample| sample.0).collect(),
            },
            pressure: Stat {
                value: current.pressure,
                trend: trend.iter().map(|sample| sample.1).collect(),
            },
            freshness: current.freshness,
        };
        let body =
            Bytes::from(serde_json::to_vec(&payload).context("serialize public metrics snapshot")?);
        let etag = format!("\"{:x}\"", Sha256::digest(body.as_ref()))
            .parse()
            .context("build public metrics ETag")?;
        let snapshot = Arc::new(CachedSnapshot {
            body,
            etag,
            refreshed_at: Instant::now(),
        });
        *self.cached.write().await = Some(snapshot.clone());
        Ok(snapshot)
    }

    async fn allow_request(&self, ip: IpAddr) -> Option<u64> {
        let mut clients = self.rate_limiter.lock().await;
        rate_limit(&mut clients, ip, Instant::now())
    }
}

/// Build the isolated anonymous router: own state, own CORS, GET and HEAD only.
pub(crate) fn router(
    service: Arc<PublicMetricsService>,
    allowed_origins: Vec<HeaderValue>,
) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_methods([Method::GET])
        .allow_headers([header::IF_NONE_MATCH])
        .expose_headers([header::ETAG, header::CACHE_CONTROL, header::RETRY_AFTER]);

    Router::new()
        .route(PUBLIC_ROUTE, get(public_metrics).head(head_not_allowed))
        .with_state(service)
        .layer(cors)
}

async fn head_not_allowed() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("GET"));
    response
}

/// Resolve the rate-limit key. The documented deployment puts an L7 reverse
/// proxy in front of the service, so a loopback or private peer is trusted to
/// name the real client through the last `X-Forwarded-For` entry. A directly
/// exposed deployment ignores the header entirely: it is client controlled.
fn client_ip(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    if !is_trusted_peer(peer) {
        return peer;
    }
    headers
        .get(HeaderName::from_static("x-forwarded-for"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(peer)
}

fn is_trusted_peer(peer: IpAddr) -> bool {
    match peer {
        IpAddr::V4(address) => {
            address.is_loopback() || address.is_private() || address.is_link_local()
        }
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        }
    }
}

/// Keep the cache warm and record one real sample per UTC hour even when
/// no client calls the endpoint.
pub(crate) fn spawn_refresh_worker(
    service: Arc<PublicMetricsService>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = time::interval(CACHE_TTL);
        interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            // Ticks land exactly one TTL after the previous refresh completed,
            // so `snapshot()` would reject every tick as still fresh. Hold the
            // single-flight lock and refresh unconditionally instead.
            let _refresh = service.refresh.lock().await;
            if let Err(error) = service.refresh().await {
                warn!(error = %error, "public metrics background refresh failed");
            }
        }
    })
}

async fn public_metrics(
    State(service): State<Arc<PublicMetricsService>>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Some(retry_after) = service
        .allow_request(client_ip(address.ip(), &headers))
        .await
    {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        insert_retry_after(response.headers_mut(), retry_after);
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }

    let Some(snapshot) = service.snapshot().await else {
        let mut response =
            Response::new(Body::from(r#"{"error":"metrics_unavailable"}"#.to_owned()));
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        let response_headers = response.headers_mut();
        insert_retry_after(response_headers, 5);
        response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        return response;
    };

    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| if_none_match(value, &snapshot.etag));
    let mut response = Response::new(if not_modified {
        Body::empty()
    } else {
        Body::from(snapshot.body.clone())
    });
    *response.status_mut() = if not_modified {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let response_headers = response.headers_mut();
    response_headers.insert(header::ETAG, snapshot.etag.clone());
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL),
    );
    if !not_modified {
        response_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    response
}

fn insert_retry_after(headers: &mut HeaderMap, seconds: u64) {
    headers.insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&seconds.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("5")),
    );
}

/// Strong ETag comparison that also accepts a weak validator from clients.
fn if_none_match(value: &str, etag: &HeaderValue) -> bool {
    let Ok(etag) = etag.to_str() else {
        return false;
    };
    value.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

fn select_fresh(cached: Option<Arc<CachedSnapshot>>, now: Instant) -> Option<Arc<CachedSnapshot>> {
    cached.filter(|snapshot| now.saturating_duration_since(snapshot.refreshed_at) < CACHE_TTL)
}

/// Derive the public values from one governance read pass.
async fn aggregate(pool: &PgPool) -> Result<CurrentAggregate> {
    let interval_minutes = postgres_repo_governance::load_interval_minutes(pool).await;
    let pool_rows = postgres_repo_governance::load_pool(pool)
        .await
        .context("load repo refresh pool for public metrics")?;
    let repos = postgres_repo_governance::govern(pool_rows, Utc::now());
    let deduplicated_repositories = i64::try_from(repos.len())
        .context("deduplicated repository count exceeds the supported range")?;
    let freshness = repos
        .iter()
        .map(|repo| freshness_code(repo.age_bucket))
        .collect();
    let stats = postgres_repo_governance::stats(repos, interval_minutes);
    Ok(CurrentAggregate {
        deduplicated_repositories,
        pressure: stats.pressure_windows,
        freshness,
    })
}

fn freshness_code(age_bucket: &str) -> u8 {
    match age_bucket {
        "fresh" => 0,
        "warm" => 1,
        "aging" => 2,
        "stale" => 3,
        _ => 4,
    }
}

/// Upsert this hour's sample, prune the retention window and read the trend.
async fn store_hourly_sample(
    transaction: &mut Transaction<'_, Postgres>,
    aggregate: &CurrentAggregate,
    sampled_at: DateTime<Utc>,
) -> Result<Vec<(i64, f64)>> {
    let sampled_hour = hour_bucket(sampled_at);
    let observed_at = sampled_at.to_rfc3339_opts(SecondsFormat::Secs, true);
    sqlx::query(
        r#"
        INSERT INTO public.public_metrics_hourly_snapshots (
          sampled_hour,
          observed_at,
          deduplicated_repositories,
          pressure
        ) VALUES ($1, $2, $3, $4)
        ON CONFLICT (sampled_hour) DO UPDATE SET
          observed_at = excluded.observed_at,
          deduplicated_repositories = excluded.deduplicated_repositories,
          pressure = excluded.pressure
        WHERE excluded.observed_at >= public.public_metrics_hourly_snapshots.observed_at
        "#,
    )
    .bind(&sampled_hour)
    .bind(&observed_at)
    .bind(aggregate.deduplicated_repositories)
    .bind(aggregate.pressure)
    .execute(&mut **transaction)
    .await
    .context("store public metrics hourly sample")?;

    sqlx::query("DELETE FROM public.public_metrics_hourly_snapshots WHERE sampled_hour < $1")
        .bind(hour_bucket(
            sampled_at - chrono::Duration::hours(TREND_RETENTION_HOURS - 1),
        ))
        .execute(&mut **transaction)
        .await
        .context("prune public metrics hourly samples")?;

    let rows = sqlx::query_as::<_, (String, i64, f64)>(
        r#"
        SELECT sampled_hour, deduplicated_repositories, pressure
        FROM public.public_metrics_hourly_snapshots
        WHERE sampled_hour >= $1 AND sampled_hour <= $2
        ORDER BY sampled_hour DESC
        LIMIT 12
        "#,
    )
    .bind(trend_window_start(sampled_at))
    .bind(&sampled_hour)
    .fetch_all(&mut **transaction)
    .await
    .context("load recent public metrics hourly samples")?;

    Ok(normalize_trend(rows))
}

/// Start of the 12-hour trend window, inclusive of the current hour.
fn trend_window_start(now: DateTime<Utc>) -> String {
    hour_bucket(now - chrono::Duration::hours(TREND_POINTS as i64 - 1))
}

/// UTC hour start in the sortable text format used by the samples table.
fn hour_bucket(time: DateTime<Utc>) -> String {
    let hour_start = time.timestamp().div_euclid(3600) * 3600;
    DateTime::from_timestamp(hour_start, 0)
        .expect("UTC hour start is a valid timestamp")
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Order samples oldest to newest and keep at most the newest 12.
///
/// The rows fetched from PostgreSQL already carry both bounds, but the contract
/// is enforced on the assembled points so a partial history stays partial: no
/// zero fill and no interpolation happen here.
fn normalize_trend(mut rows: Vec<(String, i64, f64)>) -> Vec<(i64, f64)> {
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    if rows.len() > TREND_POINTS {
        rows.drain(..rows.len() - TREND_POINTS);
    }
    rows.into_iter()
        .map(|(_, deduplicated_repositories, pressure)| (deduplicated_repositories, pressure))
        .collect()
}

/// Apply the per-IP window, evicting idle clients first so the map stays bounded.
fn rate_limit(clients: &mut HashMap<IpAddr, RateBucket>, ip: IpAddr, now: Instant) -> Option<u64> {
    clients.retain(|_, bucket| {
        now.saturating_duration_since(bucket.last_seen_at) < RATE_LIMIT_WINDOW * 2
    });
    if !clients.contains_key(&ip)
        && clients.len() >= RATE_LIMIT_MAX_CLIENTS
        && let Some(oldest_ip) = clients
            .iter()
            .min_by_key(|(_, bucket)| bucket.last_seen_at)
            .map(|(ip, _)| *ip)
    {
        clients.remove(&oldest_ip);
    }

    clients
        .entry(ip)
        .or_insert_with(|| RateBucket {
            window_started_at: now,
            last_seen_at: now,
            request_count: 0,
        })
        .observe(now)
}

impl RateBucket {
    /// Count one request, resetting the window and reporting a retry delay.
    fn observe(&mut self, now: Instant) -> Option<u64> {
        if now.saturating_duration_since(self.window_started_at) >= RATE_LIMIT_WINDOW {
            self.window_started_at = now;
            self.request_count = 0;
        }
        self.last_seen_at = now;
        if self.request_count >= RATE_LIMIT_REQUESTS_PER_WINDOW {
            return Some(
                RATE_LIMIT_WINDOW
                    .saturating_sub(now.saturating_duration_since(self.window_started_at))
                    .as_secs()
                    .max(1),
            );
        }
        self.request_count += 1;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached_snapshot_at(now: Instant) -> Arc<CachedSnapshot> {
        Arc::new(CachedSnapshot {
            body: Bytes::from_static(b"{}"),
            etag: HeaderValue::from_static("\"etag\""),
            refreshed_at: now,
        })
    }

    #[test]
    fn public_metrics_if_none_match_accepts_strong_weak_and_wildcard() {
        let etag = HeaderValue::from_static("\"abc\"");
        assert!(if_none_match("\"abc\"", &etag));
        assert!(if_none_match("\"other\", W/\"abc\"", &etag));
        assert!(if_none_match("*", &etag));
        assert!(!if_none_match("\"other\"", &etag));
        assert!(!if_none_match("\"ab\"", &etag));
    }

    #[test]
    fn public_metrics_etag_is_strong_and_quoted() {
        let body = Bytes::from_static(br#"{"freshness":[]}"#);
        let etag = format!("\"{:x}\"", Sha256::digest(body.as_ref()));
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert!(!etag.starts_with("W/"));
        let parsed = HeaderValue::from_str(&etag).expect("valid header value");
        assert!(if_none_match(&etag, &parsed));
    }

    #[test]
    fn public_metrics_trend_orders_oldest_to_newest_and_trims_to_twelve() {
        let rows = (0..13)
            .rev()
            .map(|hour| {
                (
                    format!("2026-12-01T{hour:02}:00:00Z"),
                    hour as i64,
                    hour as f64,
                )
            })
            .collect();
        let trend = normalize_trend(rows);
        assert_eq!(trend.len(), TREND_POINTS);
        assert_eq!(trend.first(), Some(&(1, 1.0)));
        assert_eq!(trend.last(), Some(&(12, 12.0)));
        assert!(trend.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    #[test]
    fn public_metrics_trend_keeps_partial_history_without_padding() {
        let trend = normalize_trend(vec![
            ("2026-12-01T05:00:00Z".to_owned(), 126, 0.8),
            ("2026-12-01T03:00:00Z".to_owned(), 121, 1.2),
        ]);
        assert_eq!(trend, vec![(121, 1.2), (126, 0.8)]);
    }

    #[test]
    fn public_metrics_rate_limit_window_resets_after_a_minute() {
        let base = Instant::now();
        let ip: IpAddr = "203.0.113.7".parse().expect("static ip");
        let mut clients = HashMap::new();
        for _ in 0..RATE_LIMIT_REQUESTS_PER_WINDOW {
            assert_eq!(rate_limit(&mut clients, ip, base), None);
        }
        assert_eq!(rate_limit(&mut clients, ip, base), Some(60));
        assert_eq!(
            rate_limit(
                &mut clients,
                ip,
                base + RATE_LIMIT_WINDOW + Duration::from_secs(1)
            ),
            None
        );
    }

    #[test]
    fn public_metrics_cache_reuses_snapshot_within_the_ttl() {
        let base = Instant::now();
        let cached = cached_snapshot_at(base);
        let served = select_fresh(Some(cached.clone()), base + Duration::from_secs(299))
            .expect("snapshot within the ttl is reused");
        assert!(Arc::ptr_eq(&served, &cached));
        assert!(select_fresh(Some(cached), base + CACHE_TTL).is_none());
    }

    #[test]
    fn public_metrics_rate_limit_keys_on_the_forwarded_client_behind_a_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("198.51.100.9, 203.0.113.7"),
        );
        let proxy: IpAddr = "127.0.0.1".parse().expect("static ip");
        assert_eq!(
            client_ip(proxy, &headers),
            "203.0.113.7".parse::<IpAddr>().expect("static ip")
        );
        // A directly exposed deployment ignores the client-controlled header.
        let direct: IpAddr = "198.51.100.9".parse().expect("static ip");
        assert_eq!(client_ip(direct, &headers), direct);
    }
}
