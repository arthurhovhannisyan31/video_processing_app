use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use governor::middleware::NoOpMiddleware;
use parking_lot::Mutex;
use tower_governor::governor::{
  DEFAULT_BURST_SIZE, DEFAULT_PERIOD, GovernorConfig, GovernorConfigBuilder,
};
use tower_governor::key_extractor::KeyExtractor;

use crate::core::error::ServerError;
use crate::features::system::state::RateLimiters;

const GOVERNOR_CLEANUP_INTERVAL: u64 = 300;

pub fn build_rate_limiter_config<K: KeyExtractor>(
  key_extractor: K,
  rate_limit_period: Option<Duration>,
  rate_limit_size: Option<u32>,
) -> Result<GovernorConfig<K, NoOpMiddleware>, ServerError> {
  let rate_limit_period = rate_limit_period.unwrap_or(DEFAULT_PERIOD);
  let rate_limit_size = rate_limit_size.unwrap_or(DEFAULT_BURST_SIZE);

  GovernorConfigBuilder::default()
    .period(rate_limit_period)
    .burst_size(rate_limit_size)
    .key_extractor(key_extractor)
    .finish()
    .ok_or(ServerError::OtherError(anyhow!(
      "Wrong tower_governor configuration"
    )))
}

pub fn rate_limiters_cleanup(rate_limiters: Arc<Mutex<RateLimiters>>) {
  let interval = Duration::from_secs(GOVERNOR_CLEANUP_INTERVAL);

  tokio::spawn(async move {
    let mut cycle: u64 = 0;
    loop {
      tokio::time::sleep(interval).await;
      cycle += 1;
      clean_up(&rate_limiters.lock(), cycle);
    }
  });
}

fn clean_up(rate_limiters: &RateLimiters, cycle: u64) {
  for rate_limiter in rate_limiters {
    rate_limiter.retain_recent();
    // Reallocate the hash maps every 10 cycles
    if cycle.is_multiple_of(10) {
      rate_limiter.shrink_to_fit();
    }
  }
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicUsize, Ordering};

  use super::*;
  use crate::features::system::state::CleanableRateLimiter;

  #[derive(Default)]
  struct Counter {
    retained: AtomicUsize,
    shrunk: AtomicUsize,
  }

  impl CleanableRateLimiter for Counter {
    fn retain_recent(&self) {
      self.retained.fetch_add(1, Ordering::Relaxed);
    }

    fn shrink_to_fit(&self) {
      self.shrunk.fetch_add(1, Ordering::Relaxed);
    }
  }

  #[test]
  fn every_rate_limiter_is_cleaned_up() {
    let counters = [Arc::new(Counter::default()), Arc::new(Counter::default())];
    let limiters: RateLimiters = counters
      .iter()
      .map(|counter| counter.clone() as _)
      .collect();

    for cycle in 1..=20 {
      clean_up(&limiters, cycle);
    }

    for counter in counters {
      assert_eq!(counter.retained.load(Ordering::Relaxed), 20);
      assert_eq!(counter.shrunk.load(Ordering::Relaxed), 2);
    }
  }
}
