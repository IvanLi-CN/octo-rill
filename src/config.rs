use std::{
    env, fmt,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    str::FromStr,
};

use anyhow::{Context, Result};
use axum::http::HeaderValue;
use url::Url;

use crate::crypto::EncryptionKey;
use crate::observability::LoggingThresholds;

/// Default browser origins allowed to read the anonymous metrics endpoint.
const DEFAULT_PUBLIC_METRICS_CORS_ORIGINS: &[&str] =
    &["https://ivanli.cc", "http://127.0.0.1:12620"];

/// Origins from `OCTORILL_PUBLIC_METRICS_CORS_ORIGINS`.
///
/// The public metrics route keeps its own allowlist because it must never
/// inherit the credential CORS policy of the authenticated API.
pub(crate) fn public_metrics_cors_origins_from_env() -> Result<Vec<HeaderValue>> {
    let raw = env::var("OCTORILL_PUBLIC_METRICS_CORS_ORIGINS").ok();
    parse_public_metrics_cors_origins(raw.as_deref())
}

fn parse_public_metrics_cors_origins(raw: Option<&str>) -> Result<Vec<HeaderValue>> {
    let configured = raw.map(str::trim).filter(|value| !value.is_empty());
    let entries: Vec<String> = match configured {
        Some(value) => value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect(),
        None => DEFAULT_PUBLIC_METRICS_CORS_ORIGINS
            .iter()
            .map(|origin| (*origin).to_owned())
            .collect(),
    };

    entries
        .into_iter()
        .map(|entry| {
            let url = Url::parse(&entry).with_context(|| {
                format!("invalid OCTORILL_PUBLIC_METRICS_CORS_ORIGINS entry '{entry}'")
            })?;
            let bare_origin = matches!(url.scheme(), "http" | "https")
                && !url.cannot_be_a_base()
                && (url.path().is_empty() || url.path() == "/")
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none();
            if !bare_origin {
                anyhow::bail!(
                    "invalid OCTORILL_PUBLIC_METRICS_CORS_ORIGINS entry '{entry}': expected a bare http(s) origin"
                );
            }
            HeaderValue::from_str(&url.origin().ascii_serialization())
                .with_context(|| format!("invalid CORS origin '{entry}'"))
        })
        .collect()
}

fn ensure_trailing_slash(mut url: Url) -> Url {
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    url
}

fn parse_positive_usize_env(name: &str, blank_is_unset: bool) -> Result<Option<usize>> {
    let Some(raw) = env::var_os(name) else {
        return Ok(None);
    };

    let raw = raw
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid {name} (expected positive integer)"))?;
    let raw = raw.trim();
    if raw.is_empty() {
        if blank_is_unset {
            return Ok(None);
        }
        anyhow::bail!("invalid {name} (expected positive integer)");
    }

    let parsed = raw
        .parse::<usize>()
        .with_context(|| format!("invalid {name} (expected positive integer)"))?;
    if parsed == 0 {
        anyhow::bail!("invalid {name} (expected positive integer)");
    }

    Ok(Some(parsed))
}

fn parse_bounded_positive_usize_env(
    name: &str,
    blank_is_unset: bool,
    max: usize,
) -> Result<Option<usize>> {
    let parsed = parse_positive_usize_env(name, blank_is_unset)?;
    if let Some(value) = parsed
        && value > max
    {
        anyhow::bail!("invalid {name} (expected positive integer <= {max})");
    }
    Ok(parsed)
}

fn validate_app_default_time_zone(raw: &str) -> Result<String> {
    let canonical = raw.trim().to_owned();
    chrono_tz::Tz::from_str(&canonical)
        .context("invalid APP_DEFAULT_TIME_ZONE (expected IANA time zone)")?;
    crate::briefs::validate_hour_aligned_time_zone(&canonical, chrono::Utc::now())
        .context("invalid APP_DEFAULT_TIME_ZONE (expected whole-hour IANA time zone year-round)")?;
    Ok(canonical)
}

fn resolve_app_default_time_zone(
    env_value: Option<String>,
    legacy_runtime_time_zone: Option<&str>,
) -> Result<String> {
    if let Some(value) = env_value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        return validate_app_default_time_zone(&value);
    }

    if let Some(legacy_runtime_time_zone) = legacy_runtime_time_zone
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && let Ok(validated) = validate_app_default_time_zone(legacy_runtime_time_zone)
    {
        return Ok(validated);
    }

    Ok(crate::briefs::DEFAULT_DAILY_BRIEF_TIME_ZONE.to_owned())
}

#[derive(Clone)]
pub struct AppConfig {
    pub bind_addr: SocketAddr,
    pub public_base_url: Url,
    pub database_url: String,
    pub database_pool_max_connections: usize,
    pub static_dir: Option<PathBuf>,
    pub task_log_dir: PathBuf,
    pub job_worker_concurrency: usize,
    pub encryption_key: EncryptionKey,
    pub github: GitHubOAuthConfig,
    pub linuxdo: Option<LinuxDoOAuthConfig>,
    pub ai: Option<AiConfig>,
    pub ai_max_concurrency: usize,
    pub ai_daily_at_local: Option<chrono::NaiveTime>,
    pub app_default_time_zone: String,
    pub logging: LoggingThresholds,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DatabaseBackend {
    Sqlite,
    Postgres,
}

impl DatabaseBackend {
    pub fn from_url(database_url: &str) -> Result<Self> {
        let scheme = database_url
            .split_once(':')
            .map(|(scheme, _)| scheme)
            .unwrap_or_default()
            .to_ascii_lowercase();
        match scheme.as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "postgres" | "postgresql" => Ok(Self::Postgres),
            _ => anyhow::bail!(
                "unsupported DATABASE_URL scheme '{scheme}' (expected sqlite or postgres)"
            ),
        }
    }

    /// Validate the database URL used by the long-lived application runtime.
    /// SQLite remains available to the offline importer and test fixtures.
    pub fn require_postgres(database_url: &str) -> Result<()> {
        match Self::from_url(database_url)? {
            Self::Postgres => Ok(()),
            Self::Sqlite => anyhow::bail!(
                "application runtime requires a PostgreSQL DATABASE_URL; SQLite is only supported by the offline importer and test fixtures"
            ),
        }
    }
}

#[derive(Clone)]
pub struct GitHubOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: Url,
}

#[derive(Clone)]
pub struct LinuxDoOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: Url,
}

#[derive(Clone)]
pub struct AiConfig {
    pub base_url: Url,
    pub model: String,
    pub api_key: String,
}

impl fmt::Debug for AiConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

impl fmt::Debug for GitHubOAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubOAuthConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("redirect_url", &self.redirect_url)
            .finish()
    }
}

impl fmt::Debug for LinuxDoOAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxDoOAuthConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("redirect_url", &self.redirect_url)
            .finish()
    }
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("bind_addr", &self.bind_addr)
            .field("public_base_url", &self.public_base_url)
            .field("database_url", &self.database_url)
            .field(
                "database_pool_max_connections",
                &self.database_pool_max_connections,
            )
            .field("static_dir", &self.static_dir)
            .field("task_log_dir", &self.task_log_dir)
            .field("job_worker_concurrency", &self.job_worker_concurrency)
            .field("github", &self.github)
            .field("linuxdo", &self.linuxdo)
            .field("ai", &self.ai)
            .field("ai_max_concurrency", &self.ai_max_concurrency)
            .field("ai_daily_at_local", &self.ai_daily_at_local)
            .field("app_default_time_zone", &self.app_default_time_zone)
            .field("logging", &self.logging)
            .field("encryption_key", &"<redacted>")
            .finish()
    }
}

impl AppConfig {
    pub fn database_backend(&self) -> Result<DatabaseBackend> {
        DatabaseBackend::from_url(&self.database_url)
    }

    pub fn require_postgres(&self) -> Result<()> {
        DatabaseBackend::require_postgres(&self.database_url)
    }

    pub fn from_env() -> Result<Self> {
        let bind_addr: SocketAddr = env::var("OCTORILL_BIND_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:58090".to_owned())
            .parse()
            .context("invalid OCTORILL_BIND_ADDR (expected ip:port)")?;

        let default_host = match bind_addr.ip() {
            IpAddr::V4(v4) if v4.is_unspecified() => "127.0.0.1".to_owned(),
            IpAddr::V6(v6) if v6.is_unspecified() => "127.0.0.1".to_owned(),
            ip => ip.to_string(),
        };
        let public_base_url = env::var("OCTORILL_PUBLIC_BASE_URL")
            .unwrap_or_else(|_| format!("http://{}:{}", default_host, bind_addr.port()));
        let public_base_url =
            Url::parse(&public_base_url).context("invalid OCTORILL_PUBLIC_BASE_URL")?;

        let database_url =
            env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:./.data/octo-rill.db".to_owned());
        let database_pool_max_connections =
            parse_bounded_positive_usize_env("OCTORILL_DB_POOL_MAX_CONNECTIONS", false, 32)?
                .unwrap_or_else(|| {
                    if database_url == "sqlite::memory:" {
                        1
                    } else {
                        8
                    }
                });

        let task_log_dir = env::var("OCTORILL_TASK_LOG_DIR")
            .ok()
            .map(PathBuf::from)
            .filter(|candidate| !candidate.as_os_str().is_empty())
            .unwrap_or_else(|| PathBuf::from(".data/task-logs"));

        let job_worker_concurrency =
            parse_positive_usize_env("OCTORILL_TASK_WORKERS", false)?.unwrap_or(4);

        let encryption_key = env::var("OCTORILL_ENCRYPTION_KEY_BASE64")
            .context("OCTORILL_ENCRYPTION_KEY_BASE64 is required")?;
        let encryption_key = EncryptionKey::from_base64(&encryption_key)?;

        let github_client_id =
            env::var("GITHUB_CLIENT_ID").context("GITHUB_CLIENT_ID is required")?;
        let github_client_secret =
            env::var("GITHUB_CLIENT_SECRET").context("GITHUB_CLIENT_SECRET is required")?;
        let github_redirect_url = env::var("GITHUB_OAUTH_REDIRECT_URL")
            .context("GITHUB_OAUTH_REDIRECT_URL is required")?;
        let github_redirect_url =
            Url::parse(&github_redirect_url).context("invalid GITHUB_OAUTH_REDIRECT_URL")?;

        let linuxdo = {
            let client_id = env::var("LINUXDO_CLIENT_ID")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let client_secret = env::var("LINUXDO_CLIENT_SECRET")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let redirect_url = env::var("LINUXDO_OAUTH_REDIRECT_URL")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());

            match (client_id, client_secret, redirect_url) {
                (None, None, None) => None,
                (Some(client_id), Some(client_secret), Some(redirect_url)) => {
                    Some(LinuxDoOAuthConfig {
                        client_id,
                        client_secret,
                        redirect_url: Url::parse(&redirect_url)
                            .context("invalid LINUXDO_OAUTH_REDIRECT_URL")?,
                    })
                }
                _ => {
                    anyhow::bail!(
                        "LINUXDO_CLIENT_ID, LINUXDO_CLIENT_SECRET, and LINUXDO_OAUTH_REDIRECT_URL must be set together"
                    )
                }
            }
        };

        let ai = {
            let api_key = env::var("AI_API_KEY")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());

            api_key.map(|api_key| {
                let base_url = env::var("AI_BASE_URL")
                    .unwrap_or_else(|_| "https://api.openai.com/v1/".to_owned());
                let base_url = Url::parse(&base_url).context("invalid AI_BASE_URL")?;
                let base_url = ensure_trailing_slash(base_url);
                let model = env::var("AI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_owned());
                Ok::<_, anyhow::Error>(AiConfig {
                    base_url,
                    model,
                    api_key,
                })
            })
        }
        .transpose()?;

        let ai_max_concurrency = parse_bounded_positive_usize_env(
            "AI_MAX_CONCURRENCY",
            true,
            tokio::sync::Semaphore::MAX_PERMITS,
        )?
        .unwrap_or(1);

        let ai_daily_at_local = env::var("AI_DAILY_AT_LOCAL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(|raw| {
                chrono::NaiveTime::parse_from_str(&raw, "%H:%M")
                    .context("invalid AI_DAILY_AT_LOCAL (expected HH:MM)")
            })
            .transpose()?
            .or_else(|| chrono::NaiveTime::from_hms_opt(6, 0, 0));

        let legacy_runtime_time_zone = iana_time_zone::get_timezone().ok();
        let app_default_time_zone = resolve_app_default_time_zone(
            env::var("APP_DEFAULT_TIME_ZONE").ok(),
            legacy_runtime_time_zone.as_deref(),
        )?;

        let logging = LoggingThresholds {
            http_slow_ms: parse_bounded_positive_usize_env("OCTORILL_HTTP_SLOW_MS", true, 60_000)?
                .unwrap_or(1_000),
            upstream_slow_ms: parse_bounded_positive_usize_env(
                "OCTORILL_UPSTREAM_SLOW_MS",
                true,
                60_000,
            )?
            .unwrap_or(2_000),
            sqlite_write_slow_ms: parse_bounded_positive_usize_env(
                "OCTORILL_SQLITE_WRITE_SLOW_MS",
                true,
                60_000,
            )?
            .unwrap_or(250),
        };

        let static_dir = {
            let candidate = PathBuf::from("web/dist");
            if candidate.exists() {
                Some(candidate)
            } else {
                None
            }
        };

        Ok(Self {
            bind_addr,
            public_base_url,
            database_url,
            database_pool_max_connections,
            static_dir,
            task_log_dir,
            job_worker_concurrency,
            encryption_key,
            github: GitHubOAuthConfig {
                client_id: github_client_id,
                client_secret: github_client_secret,
                redirect_url: github_redirect_url,
            },
            linuxdo,
            ai,
            ai_max_concurrency,
            ai_daily_at_local,
            app_default_time_zone,
            logging,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn database_backend_classifies_supported_urls() {
        assert_eq!(
            DatabaseBackend::from_url("sqlite:./data.db").unwrap(),
            DatabaseBackend::Sqlite
        );
        assert_eq!(
            DatabaseBackend::from_url("postgres://user@db/app").unwrap(),
            DatabaseBackend::Postgres
        );
        assert_eq!(
            DatabaseBackend::from_url("postgresql://user@db/app").unwrap(),
            DatabaseBackend::Postgres
        );
        assert!(DatabaseBackend::from_url("mysql://user@db/app").is_err());
    }

    #[test]
    fn runtime_storage_contract_rejects_sqlite() {
        assert!(DatabaseBackend::require_postgres("postgres://user@db/app").is_ok());
        let error = DatabaseBackend::require_postgres("sqlite:./data.db")
            .expect_err("SQLite must not be accepted by the application runtime");
        assert!(error.to_string().contains("offline importer"));
    }

    fn set_required_env() {
        unsafe {
            env::set_var(
                "OCTORILL_ENCRYPTION_KEY_BASE64",
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            );
            env::set_var("GITHUB_CLIENT_ID", "test-client-id");
            env::set_var("GITHUB_CLIENT_SECRET", "test-client-secret");
            env::set_var(
                "GITHUB_OAUTH_REDIRECT_URL",
                "http://127.0.0.1:58090/auth/callback",
            );
            env::remove_var("AI_API_KEY");
            env::remove_var("AI_MAX_CONCURRENCY");
            env::remove_var("APP_DEFAULT_TIME_ZONE");
            env::remove_var("DATABASE_URL");
            env::remove_var("OCTORILL_TASK_WORKERS");
            env::remove_var("OCTORILL_DB_POOL_MAX_CONNECTIONS");
            env::remove_var("OCTORILL_HTTP_SLOW_MS");
            env::remove_var("OCTORILL_UPSTREAM_SLOW_MS");
            env::remove_var("OCTORILL_SQLITE_WRITE_SLOW_MS");
            env::remove_var("OCTORILL_PUBLIC_METRICS_CORS_ORIGINS");
            env::remove_var("LINUXDO_CLIENT_ID");
            env::remove_var("LINUXDO_CLIENT_SECRET");
            env::remove_var("LINUXDO_OAUTH_REDIRECT_URL");
        }
    }

    #[test]
    fn from_env_defaults_ai_max_concurrency_to_one() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.ai_max_concurrency, 1);
    }

    #[test]
    fn public_metrics_cors_origins_default_to_the_documented_pair() {
        let origins = parse_public_metrics_cors_origins(None).expect("default origins");
        let origins: Vec<&str> = origins
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        assert_eq!(origins, vec!["https://ivanli.cc", "http://127.0.0.1:12620"]);
    }

    #[test]
    fn public_metrics_cors_origins_accept_a_comma_separated_allowlist() {
        let origins = parse_public_metrics_cors_origins(Some(
            " https://app.example.com , http://127.0.0.1:12620 ",
        ))
        .expect("parsed origins");
        let origins: Vec<&str> = origins
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        assert_eq!(
            origins,
            vec!["https://app.example.com", "http://127.0.0.1:12620"]
        );
    }

    #[test]
    fn public_metrics_cors_origins_reject_paths_credentials_and_wildcards() {
        for raw in [
            "https://app.example.com/path",
            "https://app.example.com?query=1",
            "https://user:secret@app.example.com",
            "*",
            "ftp://app.example.com",
        ] {
            assert!(
                parse_public_metrics_cors_origins(Some(raw)).is_err(),
                "{raw} must be rejected"
            );
        }
    }

    #[test]
    fn from_env_defaults_database_pool_max_connections_to_eight() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.database_pool_max_connections, 8);
    }

    #[test]
    fn from_env_defaults_in_memory_database_pool_max_connections_to_one() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("DATABASE_URL", "sqlite::memory:");
        }

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.database_pool_max_connections, 1);
    }

    #[test]
    fn from_env_defaults_logging_thresholds() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.logging.http_slow_ms, 1_000);
        assert_eq!(config.logging.upstream_slow_ms, 2_000);
        assert_eq!(config.logging.sqlite_write_slow_ms, 250);
    }

    #[test]
    fn from_env_accepts_logging_threshold_overrides() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("OCTORILL_HTTP_SLOW_MS", "1200");
            env::set_var("OCTORILL_UPSTREAM_SLOW_MS", "3000");
            env::set_var("OCTORILL_SQLITE_WRITE_SLOW_MS", "400");
        }

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.logging.http_slow_ms, 1_200);
        assert_eq!(config.logging.upstream_slow_ms, 3_000);
        assert_eq!(config.logging.sqlite_write_slow_ms, 400);
    }

    #[test]
    fn from_env_accepts_database_pool_max_connections_override() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("OCTORILL_DB_POOL_MAX_CONNECTIONS", "1");
        }

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.database_pool_max_connections, 1);

        unsafe {
            env::set_var("OCTORILL_DB_POOL_MAX_CONNECTIONS", "16");
        }

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(config.database_pool_max_connections, 16);
    }

    #[test]
    fn from_env_rejects_invalid_database_pool_max_connections() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("OCTORILL_DB_POOL_MAX_CONNECTIONS", "33");
        }

        let err = AppConfig::from_env().expect_err("out-of-range sqlite pool should fail");

        assert!(
            err.to_string().contains(
                "invalid OCTORILL_DB_POOL_MAX_CONNECTIONS (expected positive integer <= 32)"
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_treats_blank_ai_max_concurrency_as_default() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("AI_MAX_CONCURRENCY", "   ");
        }

        let config = AppConfig::from_env().expect("blank concurrency should fall back");

        assert_eq!(config.ai_max_concurrency, 1);
    }

    #[test]
    fn from_env_rejects_zero_ai_max_concurrency() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("AI_MAX_CONCURRENCY", "0");
        }

        let err = AppConfig::from_env().expect_err("zero concurrency should fail");

        assert!(
            err.to_string()
                .contains("invalid AI_MAX_CONCURRENCY (expected positive integer)"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_rejects_non_numeric_ai_max_concurrency() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("AI_MAX_CONCURRENCY", "abc");
        }

        let err = AppConfig::from_env().expect_err("non-numeric concurrency should fail");

        assert!(
            err.to_string()
                .contains("invalid AI_MAX_CONCURRENCY (expected positive integer)"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_rejects_ai_max_concurrency_above_semaphore_limit() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        let overflow = tokio::sync::Semaphore::MAX_PERMITS + 1;
        unsafe {
            env::set_var("AI_MAX_CONCURRENCY", overflow.to_string());
        }

        let err = AppConfig::from_env().expect_err("out-of-range concurrency should fail");

        assert!(
            err.to_string().contains(&format!(
                "invalid AI_MAX_CONCURRENCY (expected positive integer <= {})",
                tokio::sync::Semaphore::MAX_PERMITS
            )),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_rejects_blank_task_worker_concurrency() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("OCTORILL_TASK_WORKERS", "   ");
        }

        let err = AppConfig::from_env().expect_err("blank task worker concurrency should fail");

        assert!(
            err.to_string()
                .contains("invalid OCTORILL_TASK_WORKERS (expected positive integer)"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_rejects_non_hour_aligned_default_time_zone() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("APP_DEFAULT_TIME_ZONE", "Asia/Kolkata");
        }

        let err = AppConfig::from_env().expect_err("non-hour-aligned default timezone should fail");

        assert!(
            err.to_string().contains(
                "invalid APP_DEFAULT_TIME_ZONE (expected whole-hour IANA time zone year-round)"
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_env_accepts_linuxdo_oauth_when_all_vars_exist() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("LINUXDO_CLIENT_ID", "linuxdo-client-id");
            env::set_var("LINUXDO_CLIENT_SECRET", "linuxdo-client-secret");
            env::set_var(
                "LINUXDO_OAUTH_REDIRECT_URL",
                "http://127.0.0.1:58090/auth/linuxdo/callback",
            );
        }

        let config = AppConfig::from_env().expect("build config");

        assert_eq!(
            config
                .linuxdo
                .as_ref()
                .map(|entry| entry.client_id.as_str()),
            Some("linuxdo-client-id")
        );
    }

    #[test]
    fn from_env_rejects_partial_linuxdo_oauth_config() {
        let _guard = env_lock().lock().expect("lock env");
        set_required_env();
        unsafe {
            env::set_var("LINUXDO_CLIENT_ID", "linuxdo-client-id");
        }

        let err = AppConfig::from_env().expect_err("partial linuxdo oauth config should fail");

        assert!(
            err.to_string().contains(
                "LINUXDO_CLIENT_ID, LINUXDO_CLIENT_SECRET, and LINUXDO_OAUTH_REDIRECT_URL must be set together"
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn resolve_app_default_time_zone_prefers_legacy_runtime_when_env_unset() {
        let resolved = resolve_app_default_time_zone(None, Some("America/New_York"))
            .expect("resolve legacy runtime time zone");

        assert_eq!(resolved, "America/New_York");
    }

    #[test]
    fn resolve_app_default_time_zone_falls_back_when_legacy_runtime_is_unsupported() {
        let resolved = resolve_app_default_time_zone(None, Some("Asia/Kolkata"))
            .expect("fallback for unsupported runtime time zone");

        assert_eq!(resolved, crate::briefs::DEFAULT_DAILY_BRIEF_TIME_ZONE);
    }
}
