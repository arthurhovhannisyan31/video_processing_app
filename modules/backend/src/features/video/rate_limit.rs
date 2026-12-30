//! Rate limits of the video routes: signed-in users and guests have separate budgets.
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use governor::clock::{Clock, DefaultClock};
use governor::middleware::NoOpMiddleware;
use tower_governor::GovernorError;
use tower_governor::governor::SharedRateLimiter;
use tower_governor::key_extractor::{KeyExtractor, SmartIpKeyExtractor};
use tracing::warn;

use crate::core::app_config::{RateLimitConfig, VideoRateLimitsConfig};
use crate::core::error::{ApplicationError, ServerError};
use crate::core::governor::build_rate_limiter_config;
use crate::features::jobs::model::Owner;
use crate::features::system::state::SystemState;
use crate::features::video::constants::{GUEST_RATE_LIMIT_MESSAGE, USER_RATE_LIMIT_MESSAGE};

/// The key is the `Owner` that `resolve_owner` put into the request: the user id, not the token, or
/// the guest's session id
#[derive(Clone, Copy)]
struct OwnerKeyExtractor;

impl KeyExtractor for OwnerKeyExtractor {
  type Key = Owner;

  fn extract<T>(&self, request: &axum::http::Request<T>) -> Result<Owner, GovernorError> {
    request
      .extensions()
      .get::<Owner>()
      .cloned()
      .ok_or(GovernorError::UnableToExtractKey)
  }
}

type RateLimiter<K> = SharedRateLimiter<K, NoOpMiddleware>;

pub struct VideoRateLimiters {
  user: RateLimiter<Owner>,
  guest: RateLimiter<Owner>,
  guest_ip: RateLimiter<<SmartIpKeyExtractor as KeyExtractor>::Key>,
}

impl VideoRateLimiters {
  /// Also registers the limiters for the periodic cleanup
  pub fn new(
    config: &VideoRateLimitsConfig,
    system_state: &SystemState,
  ) -> Result<Self, ServerError> {
    let limiters = Self {
      user: build(OwnerKeyExtractor, config.user)?,
      guest: build(OwnerKeyExtractor, config.guest)?,
      guest_ip: build(SmartIpKeyExtractor, config.guest_ip)?,
    };
    system_state.rate_limiters.lock().extend([
      limiters.user.clone() as _,
      limiters.guest.clone() as _,
      limiters.guest_ip.clone() as _,
    ]);

    Ok(limiters)
  }
}

fn build<K: KeyExtractor>(
  key_extractor: K,
  config: RateLimitConfig,
) -> Result<RateLimiter<K::Key>, ServerError> {
  let config = build_rate_limiter_config(key_extractor, Some(config.period), Some(config.size))?;

  Ok(config.limiter().clone())
}

/// Has to run after `resolve_owner`. Users are limited by their id only. Guests are limited by session
/// and by IP address, because they can get a new session at any time
pub async fn limit_requests(
  State(limiters): State<Arc<VideoRateLimiters>>,
  request: Request,
  next: Next,
) -> Result<Response, ApplicationError> {
  let owner = OwnerKeyExtractor.extract(&request).map_err(key_error)?;

  match owner {
    Owner::User(_) => check(&limiters.user, &owner)
      .map_err(|retry_after| limit_error(&owner, "user", retry_after))?,
    Owner::Guest(_) => {
      let ip = SmartIpKeyExtractor.extract(&request).map_err(key_error)?;
      // The session goes first, so that a guest over their own limit doesn't use up the budget of
      // others behind the same IP address
      check(&limiters.guest, &owner)
        .map_err(|retry_after| limit_error(&owner, "guest session", retry_after))?;
      check(&limiters.guest_ip, &ip)
        .map_err(|retry_after| limit_error(&owner, "guest IP", retry_after))?;
    }
  }

  Ok(next.run(request).await)
}

/// Spends one request of the key's budget, or returns the seconds until the next one is allowed
fn check<K: Clone + Eq + std::hash::Hash>(limiter: &RateLimiter<K>, key: &K) -> Result<(), u64> {
  limiter.check_key(key).map_err(|not_until| {
    let wait = not_until.wait_time_from(DefaultClock::default().now());

    // Rounded up, so that a client that waits this long isn't rejected again
    wait.as_millis().div_ceil(1000).max(1) as u64
  })
}

fn limit_error(owner: &Owner, limit: &str, retry_after_secs: u64) -> ApplicationError {
  warn!(%owner, limit, retry_after_secs, "Rate limit exceeded");

  let message = match owner {
    Owner::User(_) => USER_RATE_LIMIT_MESSAGE,
    Owner::Guest(_) => GUEST_RATE_LIMIT_MESSAGE,
  };

  ApplicationError::TooManyRequests {
    message: message.to_string(),
    retry_after_secs,
  }
}

fn key_error(err: GovernorError) -> ApplicationError {
  ApplicationError::Internal(format!("Rate limit key is missing: {err}"))
}
