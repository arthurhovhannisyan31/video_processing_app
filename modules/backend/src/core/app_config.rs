use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fmt};

use axum::extract::FromRef;
use serde::Deserialize;
use tracing::warn;

use crate::core::app_state::AppState;
use crate::core::error::{ServerError, StartupError};
use crate::core::storage::{STORAGE_DEV_BUCKET, STORAGE_DEV_ENDPOINT, STORAGE_DEV_REGION};
use crate::features::auth::constants::{
  PASSWORD_RESET_TTL_MIN, SMTP_DEV_FROM, SMTP_DEV_HOST, SMTP_DEV_PORT,
};
use crate::features::files::constants::{
  STORAGE_GUEST_LIMIT_BYTES, STORAGE_GUEST_TOTAL_LIMIT_BYTES, STORAGE_USER_LIMIT_BYTES,
};
use crate::features::jobs::constants::{STORAGE_CLEANUP_INTERVAL_SEC, STORAGE_RETENTION_DAYS};
use crate::features::video::constants::{
  GUEST_IP_RATE_LIMIT_PERIOD_SEC, GUEST_IP_RATE_LIMIT_SIZE, GUEST_RATE_LIMIT_PERIOD_SEC,
  GUEST_RATE_LIMIT_SIZE, GUEST_RETENTION_HOURS, USER_RATE_LIMIT_PERIOD_SEC, USER_RATE_LIMIT_SIZE,
  VIDEO_INSPECT_TIMEOUT, VIDEO_MAX_BODY_SIZE, VIDEO_MAX_CONCURRENT_JOBS, VIDEO_PROCESS_TIMEOUT,
};

const HOUR: Duration = Duration::from_secs(3600);
/// Longest configurable period, 100 years; dates further away may not fit the types they are kept in
const MAX_PERIOD: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

#[derive(Clone, Debug, Deserialize)]
pub struct AppConfig {
  pub socket_addr: SocketAddr,
  pub database_url: String,
  pub jwt_secret: String,
  pub cors_origins: Vec<String>,
  pub db_max_connections: u32,
  pub is_production: bool,
  pub video: VideoConfig,
  pub mock_password_hash: String,
  pub sentry_dsn: String,
  pub smtp: SmtpConfig,
  pub frontend_url: String,
  pub password_reset_ttl: Duration,
  /// How long guest sessions and guest jobs are kept
  pub guest_retention: Duration,
  /// Age at which jobs of users expire
  pub storage_retention: Duration,
  pub cleanup_interval: Duration,
  pub storage: StorageConfig,
  pub quota: QuotaConfig,
}

impl AppConfig {
  pub fn from_env() -> Result<Self, ServerError> {
    let is_container = env::var("CONTAINER")
      .unwrap_or("false".to_owned())
      .eq("true");
    // Load variables when run locally
    if !is_container {
      dotenvy::dotenv().map_err(StartupError::Dotenv)?;
    }

    let is_production = env::var("IS_PRODUCTION")
      .unwrap_or("false".to_string())
      .eq("true");
    let video = VideoConfig::from_env(is_production)?;
    let smtp = SmtpConfig::from_env(is_production)?;
    let storage = StorageConfig::from_env(is_production)?;
    let quota = QuotaConfig::from_env()?;

    let host = env::var("BACKEND_HOST")
      .unwrap_or("127.0.0.1".into())
      .parse::<Ipv4Addr>()?;
    let http_port = env::var("BACKEND_HTTP_PORT")
      .unwrap_or("8080".to_string())
      .parse()
      .map_err(|e| StartupError::VarError(format!("Invalid BACKEND_HTTP_PORT variable: {e}")))?;
    let socket_addr = SocketAddr::from((host, http_port));
    let database_url = env::var("DATABASE_URL")
      .map_err(|e| StartupError::VarError(format!("Missing DATABASE_URL: {e}")))?;
    let jwt_secret = env::var("BACKEND_JWT_SECRET")
      .map_err(|e| StartupError::VarError(format!("Missing BACKEND_JWT_SECRET: {e}")))?;
    let cors_origins = env::var("BACKEND_CORS_ORIGINS")
      .map_err(|e| StartupError::VarError(format!("Missing BACKEND_CORS_ORIGINS: {e}")))?
      .split(',')
      .map(|s| s.trim().to_string())
      .filter(|s| !s.is_empty())
      .collect();
    let db_max_connections = env::var("BACKEND_DB_MAX_CONNECTIONS")
      .unwrap_or("10".to_string())
      .parse::<u32>()
      .map_err(|e| {
        StartupError::VarError(format!("Failed parsing BACKEND_DB_MAX_CONNECTIONS: {e}"))
      })?;
    let mock_password_hash = env::var("BACKEND_VIDEO_MOCK_PASSWORD_HASH").map_err(|e| {
      StartupError::VarError(format!("Missing BACKEND_VIDEO_MOCK_PASSWORD_HASH: {e}"))
    })?;
    let sentry_dsn = env::var("SENTRY_DSN")
      .map_err(|e| StartupError::VarError(format!("Missing SENTRY_DSN: {e}")))?;
    let frontend_url = env_or_warn_in_production("BACKEND_FRONTEND_URL", is_production)?
      .unwrap_or("http://localhost:3000".to_string())
      .trim_end_matches('/')
      .to_string();
    let password_reset_ttl = env::var("BACKEND_PASSWORD_RESET_TTL_MIN")
      .unwrap_or(PASSWORD_RESET_TTL_MIN.to_string())
      .parse::<u64>()?;
    let period = |name: &str, default, unit| parse_period(name, env::var(name).ok(), default, unit);
    let guest_retention = period("BACKEND_GUEST_RETENTION_HOURS", GUEST_RETENTION_HOURS, HOUR)?;
    let storage_retention = period(
      "BACKEND_STORAGE_RETENTION_DAYS",
      STORAGE_RETENTION_DAYS,
      24 * HOUR,
    )?;
    let cleanup_interval = period(
      "BACKEND_STORAGE_CLEANUP_INTERVAL_SEC",
      STORAGE_CLEANUP_INTERVAL_SEC,
      Duration::from_secs(1),
    )?;

    Ok(Self {
      socket_addr,
      database_url,
      jwt_secret,
      cors_origins,
      db_max_connections,
      is_production,
      mock_password_hash,
      sentry_dsn,
      smtp,
      video,
      frontend_url,
      password_reset_ttl: Duration::from_secs(password_reset_ttl * 60),
      guest_retention,
      storage_retention,
      cleanup_interval,
      storage,
      quota,
    })
  }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SmtpConfig {
  pub host: String,
  pub port: u16,
  pub username: Option<String>,
  pub password: Option<String>,
  pub from: String,
  pub tls: bool,
}

impl SmtpConfig {
  /// Local development falls back to an unauthenticated plain SMTP server (e.g. Mailpit)
  pub fn from_env(is_production: bool) -> Result<Self, ServerError> {
    let host = env_or_warn_in_production("BACKEND_SMTP_HOST", is_production)?;
    let tls = match env::var("BACKEND_SMTP_TLS").ok().filter(|s| !s.is_empty()) {
      Some(tls) => tls
        .parse::<bool>()
        .map_err(|e| StartupError::VarError(format!("Invalid BACKEND_SMTP_TLS variable: {e}")))?,
      None => host.is_some(),
    };
    let host = host.unwrap_or(SMTP_DEV_HOST.to_string());
    let port = match env::var("BACKEND_SMTP_PORT") {
      Ok(port) => port
        .parse::<u16>()
        .map_err(|e| StartupError::VarError(format!("Invalid BACKEND_SMTP_PORT variable: {e}")))?,
      Err(_) if tls => lettre::transport::smtp::SUBMISSIONS_PORT,
      Err(_) => SMTP_DEV_PORT,
    };
    let username = env::var("BACKEND_SMTP_USERNAME")
      .ok()
      .filter(|s| !s.is_empty());
    let password = env::var("BACKEND_SMTP_PASSWORD")
      .ok()
      .filter(|s| !s.is_empty());
    let from = env_or_warn_in_production("BACKEND_SMTP_FROM", is_production)?
      .unwrap_or(SMTP_DEV_FROM.to_string());

    Ok(SmtpConfig {
      host,
      port,
      username,
      password,
      from,
      tls,
    })
  }
}

/// S3-compatible storage (Garage). Endpoint, region and bucket fall back to the local dev Garage;
/// the keys are required
#[derive(Clone, Deserialize)]
pub struct StorageConfig {
  pub endpoint: String,
  pub region: String,
  pub bucket: String,
  pub access_key_id: String,
  pub secret_access_key: String,
}

impl StorageConfig {
  pub fn from_env(is_production: bool) -> Result<Self, ServerError> {
    let endpoint = env_or_warn_in_production("BACKEND_STORAGE_ENDPOINT", is_production)?
      .unwrap_or(STORAGE_DEV_ENDPOINT.to_string())
      .trim_end_matches('/')
      .to_string();
    let region = env_or_warn_in_production("BACKEND_STORAGE_REGION", is_production)?
      .unwrap_or(STORAGE_DEV_REGION.to_string());
    let bucket = env_or_warn_in_production("BACKEND_STORAGE_BUCKET", is_production)?
      .unwrap_or(STORAGE_DEV_BUCKET.to_string());
    let access_key_id = required_env("BACKEND_STORAGE_ACCESS_KEY_ID")?;
    let secret_access_key = required_env("BACKEND_STORAGE_SECRET_ACCESS_KEY")?;

    Ok(Self {
      endpoint,
      region,
      bucket,
      access_key_id,
      secret_access_key,
    })
  }
}

/// Credentials are redacted, so the config can be logged
impl fmt::Debug for StorageConfig {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("StorageConfig")
      .field("endpoint", &self.endpoint)
      .field("region", &self.region)
      .field("bucket", &self.bucket)
      .field("access_key_id", &"[redacted]")
      .field("secret_access_key", &"[redacted]")
      .finish()
  }
}

/// Storage limits in bytes. The limit for all files together is set in Garage
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct QuotaConfig {
  pub user_limit: i64,
  pub guest_limit: i64,
  /// For all guests together
  pub guest_total_limit: i64,
}

impl QuotaConfig {
  pub fn from_env() -> Result<Self, ServerError> {
    let limit = |name: &str, default| parse_limit(name, env::var(name).ok(), default);

    Ok(Self {
      user_limit: limit("BACKEND_STORAGE_USER_LIMIT_BYTES", STORAGE_USER_LIMIT_BYTES)?,
      guest_limit: limit(
        "BACKEND_STORAGE_GUEST_LIMIT_BYTES",
        STORAGE_GUEST_LIMIT_BYTES,
      )?,
      guest_total_limit: limit(
        "BACKEND_STORAGE_GUEST_TOTAL_LIMIT_BYTES",
        STORAGE_GUEST_TOTAL_LIMIT_BYTES,
      )?,
    })
  }
}

/// An empty value counts as unset: the deploy workflow writes unset variables as empty
fn parse_limit(name: &str, value: Option<String>, default: i64) -> Result<i64, ServerError> {
  let Some(value) = value.filter(|s| !s.is_empty()) else {
    return Ok(default);
  };
  let limit = value
    .parse::<i64>()
    .map_err(|e| StartupError::VarError(format!("Invalid {name} variable: {e}")))?;
  if limit <= 0 {
    Err(StartupError::VarError(format!("{name} must be > 0")))?;
  }

  Ok(limit)
}

/// A number of `unit`s. An empty value counts as unset, like in `parse_limit`
fn parse_period(
  name: &str,
  value: Option<String>,
  default: u64,
  unit: Duration,
) -> Result<Duration, ServerError> {
  let count = match value.filter(|s| !s.is_empty()) {
    Some(value) => value
      .parse::<u64>()
      .map_err(|e| StartupError::VarError(format!("Invalid {name} variable: {e}")))?,
    None => default,
  };
  if count == 0 {
    Err(StartupError::VarError(format!("{name} must be > 0")))?;
  }

  let period = count
    .checked_mul(unit.as_secs())
    .map(Duration::from_secs)
    .filter(|period| *period <= MAX_PERIOD)
    .ok_or_else(|| StartupError::VarError(format!("{name} must not exceed 100 years")))?;

  Ok(period)
}

/// A variable that must be set and not empty. The error names the variable, never its value
fn required_env(name: &str) -> Result<String, ServerError> {
  env::var(name)
    .ok()
    .filter(|s| !s.is_empty())
    .ok_or_else(|| StartupError::VarError(format!("Missing {name}")).into())
}

fn env_or_warn_in_production(
  name: &str,
  is_production: bool,
) -> Result<Option<String>, ServerError> {
  let value = env::var(name).ok().filter(|s| !s.is_empty());
  if value.is_none() && is_production {
    warn!("{name} is not set, falling back to local development value");
  }

  Ok(value)
}

/// `size` requests can be made at once, then one more after each `period`
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct RateLimitConfig {
  pub period: Duration,
  pub size: u32,
}

impl RateLimitConfig {
  /// Reads `{prefix}_PERIOD_SEC` and `{prefix}_SIZE`
  fn from_env(
    prefix: &str,
    default_period_sec: u64,
    default_size: u32,
  ) -> Result<Self, ServerError> {
    let period_name = format!("{prefix}_PERIOD_SEC");
    let size_name = format!("{prefix}_SIZE");
    let size = parse_limit(&size_name, env::var(&size_name).ok(), default_size.into())?;

    Ok(Self {
      period: parse_period(
        &period_name,
        env::var(&period_name).ok(),
        default_period_sec,
        Duration::from_secs(1),
      )?,
      size: u32::try_from(size)
        .map_err(|_| StartupError::VarError(format!("{size_name} is too large")))?,
    })
  }
}

/// A guest request must pass both guest limits
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct VideoRateLimitsConfig {
  pub user: RateLimitConfig,
  pub guest: RateLimitConfig,
  pub guest_ip: RateLimitConfig,
}

impl VideoRateLimitsConfig {
  pub fn from_env() -> Result<Self, ServerError> {
    Ok(Self {
      user: RateLimitConfig::from_env(
        "BACKEND_VIDEO_USER_RATE_LIMIT",
        USER_RATE_LIMIT_PERIOD_SEC,
        USER_RATE_LIMIT_SIZE,
      )?,
      guest: RateLimitConfig::from_env(
        "BACKEND_VIDEO_GUEST_RATE_LIMIT",
        GUEST_RATE_LIMIT_PERIOD_SEC,
        GUEST_RATE_LIMIT_SIZE,
      )?,
      guest_ip: RateLimitConfig::from_env(
        "BACKEND_VIDEO_GUEST_IP_RATE_LIMIT",
        GUEST_IP_RATE_LIMIT_PERIOD_SEC,
        GUEST_IP_RATE_LIMIT_SIZE,
      )?,
    })
  }
}

#[derive(Clone, Debug, Deserialize)]
pub struct VideoConfig {
  pub max_body_size: usize,
  /// `None` turns the limits off
  pub rate_limits: Option<VideoRateLimitsConfig>,
  pub inspect_timeout: Duration,
  pub process_timeout: Duration,
  pub ffmpeg_threads: usize,
  pub max_concurrent_jobs: usize,
}

impl VideoConfig {
  pub fn from_env(is_production: bool) -> Result<Self, ServerError> {
    let max_body_size = env::var("BACKEND_VIDEO_MAX_BODY_SIZE")
      .unwrap_or(VIDEO_MAX_BODY_SIZE.to_string())
      .parse::<usize>()?;
    // Read in any case, so that invalid values are found before production
    let rate_limits = VideoRateLimitsConfig::from_env()?;
    let inspect_timeout = env::var("BACKEND_VIDEO_INSPECT_TIMEOUT")
      .unwrap_or(VIDEO_INSPECT_TIMEOUT.to_string())
      .parse::<u64>()?;
    let process_timeout = env::var("BACKEND_VIDEO_PROCESS_TIMEOUT")
      .unwrap_or(VIDEO_PROCESS_TIMEOUT.to_string())
      .parse::<u64>()?;
    // Respects the cgroup CPU quota on Linux, so a container limited to 3 CPUs gets 3
    let ffmpeg_threads = match env::var("BACKEND_VIDEO_FFMPEG_THREADS") {
      Ok(threads) => threads.parse::<usize>()?,
      Err(_) => std::thread::available_parallelism().map_or(1, |n| n.get()),
    };
    let max_concurrent_jobs = env::var("BACKEND_VIDEO_MAX_CONCURRENT_JOBS")
      .unwrap_or(VIDEO_MAX_CONCURRENT_JOBS.to_string())
      .parse::<usize>()?;
    if ffmpeg_threads == 0 || max_concurrent_jobs == 0 {
      Err(StartupError::VarError(
        "BACKEND_VIDEO_FFMPEG_THREADS and BACKEND_VIDEO_MAX_CONCURRENT_JOBS must be > 0"
          .to_string(),
      ))?;
    }

    Ok(Self {
      max_body_size,
      rate_limits: is_production.then_some(rate_limits),
      inspect_timeout: Duration::from_secs(inspect_timeout),
      process_timeout: Duration::from_secs(process_timeout),
      ffmpeg_threads,
      max_concurrent_jobs,
    })
  }
}

impl FromRef<AppState> for Arc<AppConfig> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.app_config.clone()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn limit_falls_back_to_default_when_unset_or_empty() {
    assert_eq!(parse_limit("LIMIT", None, 5).unwrap(), 5);
    assert_eq!(parse_limit("LIMIT", Some(String::new()), 5).unwrap(), 5);
    assert_eq!(parse_limit("LIMIT", Some("7".into()), 5).unwrap(), 7);
  }

  #[test]
  fn limit_rejects_invalid_values() {
    for value in ["abc", "1.5", "100MB", "0", "-1", "9223372036854775808"] {
      let err = parse_limit("LIMIT", Some(value.into()), 5).unwrap_err();
      assert!(err.to_string().contains("LIMIT"), "{value}: {err}");
    }
  }

  #[test]
  fn period_is_a_number_of_units() {
    let parse = |value: &str| parse_period("PERIOD", Some(value.into()), 5, HOUR);

    assert_eq!(parse_period("PERIOD", None, 5, HOUR).unwrap(), 5 * HOUR);
    assert_eq!(parse("").unwrap(), 5 * HOUR);
    assert_eq!(parse("7").unwrap(), 7 * HOUR);
    for value in ["abc", "1.5", "0", "-1", "876001", "18446744073709551615"] {
      let err = parse(value).unwrap_err();
      assert!(err.to_string().contains("PERIOD"), "{value}: {err}");
    }
  }

  #[test]
  fn required_env_fails_when_missing() {
    let err = required_env("BACKEND_TEST_SURELY_UNSET_VARIABLE").unwrap_err();
    assert!(
      err
        .to_string()
        .contains("Missing BACKEND_TEST_SURELY_UNSET_VARIABLE")
    );
  }

  #[test]
  fn required_env_reads_a_set_variable() {
    // PATH is set in every environment the tests run in
    assert!(required_env("PATH").is_ok());
  }
}
