use std::hash::Hash;
use std::sync::Arc;

use axum::extract::FromRef;
use governor::RateLimiter;
use governor::clock::DefaultClock;
use governor::middleware::NoOpMiddleware;
use governor::state::keyed::DefaultKeyedStateStore;
use parking_lot::Mutex;
use sqlx::PgPool;

use crate::core::app_state::AppState;

/// A rate limiter with any kind of key, as the periodic cleanup sees it
pub trait CleanableRateLimiter: Send + Sync {
  fn retain_recent(&self);
  fn shrink_to_fit(&self);
}

impl<K: Hash + Eq + Clone + Send + Sync> CleanableRateLimiter for KeyedRateLimiter<K> {
  fn retain_recent(&self) {
    KeyedRateLimiter::retain_recent(self);
  }

  fn shrink_to_fit(&self) {
    KeyedRateLimiter::shrink_to_fit(self);
  }
}

type KeyedRateLimiter<K> = RateLimiter<K, DefaultKeyedStateStore<K>, DefaultClock, NoOpMiddleware>;

pub type RateLimiters = Vec<Arc<dyn CleanableRateLimiter>>;

pub struct SystemState {
  pub db_pool: PgPool,
  pub rate_limiters: Arc<Mutex<RateLimiters>>,
}

impl FromRef<AppState> for Arc<SystemState> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.system_state.clone()
  }
}
