use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum_session::{SessionLayer, SessionStore};
use axum_session_sqlx::SessionPgPool;
use sentry::integrations::tower::NewSentryLayer;
use tower::ServiceBuilder;
use tower_http::compression::predicate::NotForContentType;
use tower_http::compression::{CompressionLayer, DefaultPredicate, Predicate};
use tower_http::trace::TraceLayer;

use crate::core::app_state::AppState;
use crate::core::cors::build_cors_layer;
use crate::core::error::ServerError;
use crate::features::auth::routes::get_auth_router;
use crate::features::files::routes::get_files_router;
use crate::features::jobs::routes::get_jobs_router;
use crate::features::system::routes::get_system_router;
use crate::features::video::routes::get_video_router;

#[allow(dead_code)]
pub mod routes {
  pub const LOGIN: &str = "/auth/login";
  pub const REGISTER: &str = "/auth/register";
  pub const PASSWORD_FORGOT: &str = "/auth/password/forgot";
  pub const PASSWORD_RESET: &str = "/auth/password/reset";
  pub const HEALTH: &str = "/health";
  pub const READY: &str = "/ready";
  pub const OPENAPI: &str = "/openapi";
  pub const VIDEO_INSPECT: &str = "/video/inspect";
  pub const VIDEO_JOBS: &str = "/video/jobs";
  pub const VIDEO_JOBS_BY_ID: &str = "/video/jobs/{id}";
  pub const VIDEO_JOBS_BY_ID_LOGS: &str = "/video/jobs/{id}/logs";
  pub const VIDEO_JOBS_BY_ID_FILES: &str = "/video/jobs/{id}/files/{kind}";
  pub const VIDEO_WEB_SOCKET: &str = "/video/ws";
}

pub fn build_router(
  app_state: AppState,
  session_store: SessionStore<SessionPgPool>,
) -> Result<Router, ServerError> {
  let merged_router = Router::new()
    .merge(get_system_router())
    .merge(get_auth_router(app_state.clone())?)
    .merge(get_video_router(app_state.clone())?)
    .merge(get_jobs_router(app_state.clone()))
    .merge(get_files_router(app_state.clone()))
    .with_state(app_state.clone());

  let router = Router::new()
    .nest("/api", merged_router)
    .layer(SessionLayer::new(session_store))
    .layer(TraceLayer::new_for_http())
    .layer(
      CompressionLayer::new()
        .compress_when(DefaultPredicate::new().and(NotForContentType::new("video/"))),
    )
    .layer(build_cors_layer(app_state.app_config.clone()))
    .layer(ServiceBuilder::new().layer(NewSentryLayer::<Request<Body>>::new_from_top()));

  Ok(router)
}
