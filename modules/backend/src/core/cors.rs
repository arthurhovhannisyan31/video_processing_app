use std::sync::Arc;

use axum::http::{HeaderValue, Method, header};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::warn;

use crate::core::app_config::AppConfig;

pub fn build_cors_layer(app_config: Arc<AppConfig>) -> CorsLayer {
  let origin_values: Vec<HeaderValue> = app_config
    .cors_origins
    .iter()
    .filter_map(|el| {
      el.parse()
        .inspect_err(|err| warn!("Invalid cors origin {el}: {err}"))
        .ok()
    })
    .collect();

  CorsLayer::new()
    .allow_origin(AllowOrigin::list(origin_values))
    .allow_methods([
      Method::OPTIONS,
      Method::GET,
      Method::POST,
      Method::PUT,
      Method::PATCH,
      Method::DELETE,
    ])
    .allow_headers([
      header::AUTHORIZATION,
      header::CONTENT_TYPE,
      header::ACCEPT,
      header::COOKIE,
      header::UPGRADE,
      header::RANGE,
    ])
    .expose_headers([
      header::CONTENT_RANGE,
      header::ACCEPT_RANGES,
      header::CONTENT_LENGTH,
      header::CONTENT_DISPOSITION,
      header::RETRY_AFTER,
    ])
    .allow_credentials(true)
}
