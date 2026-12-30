use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Multipart, State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::{any, post};
use axum::{Json, Router};
use tracing::error;

use crate::core::app_config::AppConfig;
use crate::core::app_state::AppState;
use crate::core::error::{ApplicationError, ErrorBody, ServerError};
use crate::features::auth::owner::resolve_owner;
use crate::features::jobs::dto::JobDetailsResponse;
use crate::features::jobs::model::Owner;
use crate::features::jobs::state::JobState;
use crate::features::video::inspect::dto::VideoInspectionResponse;
use crate::features::video::progress::JobUpdate;
use crate::features::video::rate_limit::{VideoRateLimiters, limit_requests};
use crate::features::video::spec::{InspectVideoPayload, ProcessVideoPayload};
use crate::features::video::state::VideoState;
use crate::features::video::websocket::{reject_connection, serve_connection};
use crate::router::routes;

pub fn get_video_router(app_state: AppState) -> Result<Router<AppState>, ServerError> {
  // Only for the POST routes, the others take no body
  let body_limit = DefaultBodyLimit::max(app_state.app_config.video.max_body_size);
  let mut router = Router::new()
    .route(routes::VIDEO_INSPECT, post(inspect_video).layer(body_limit))
    .route(routes::VIDEO_JOBS, post(process_video).layer(body_limit))
    .route(routes::VIDEO_WEB_SOCKET, any(websocket_handler));

  if let Some(config) = &app_state.app_config.video.rate_limits {
    let limiters = VideoRateLimiters::new(config, &app_state.system_state)?;
    router = router.layer(from_fn_with_state(Arc::new(limiters), limit_requests));
  }

  // Added after the rate limiter so that it runs first: an invalid token gets 401, not 429
  router = router.layer(from_fn_with_state(app_state.clone(), resolve_owner));

  Ok(router)
}

#[utoipa::path(
  post,
  path = routes::VIDEO_INSPECT,
  description = "Creates a job for an uploaded video, inspects it and stores it as the job's source \
file. A failed upload leaves a job in `error` with the reason. Open to signed-in users and guests.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  request_body(
      content = InspectVideoPayload,
      content_type = "multipart/form-data"
  ),
  responses(
    (status = OK, description = "Media metadata and the ids of the new job and its source file", body = VideoInspectionResponse),
    (status = BAD_REQUEST, description = "Invalid form data or unsupported file", body = ErrorBody),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin"),
    (status = NOT_FOUND, description = "Job was deleted during the upload", body = ErrorBody),
    (status = CONFLICT, description = "Storage limit of the owner or of all guests is reached", body = ErrorBody),
    (status = PAYLOAD_TOO_LARGE, description = "Request body exceeds the configured size limit"),
    (
      status = TOO_MANY_REQUESTS,
      description = "Rate limit exceeded (production only)",
      body = ErrorBody,
      headers(("Retry-After" = u64, description = "Seconds until the next request is allowed"))
    ),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody),
    (status = SERVICE_UNAVAILABLE, description = "File storage is unavailable"),
    (status = INSUFFICIENT_STORAGE, description = "The whole service is out of storage space", body = ErrorBody)
  )
)]
pub async fn inspect_video(
  State(app_config): State<Arc<AppConfig>>,
  State(video_state): State<Arc<VideoState>>,
  owner: Owner,
  media_data: Multipart,
) -> Result<impl IntoResponse, ApplicationError> {
  let response = video_state
    .video_service
    .inspect(media_data, &owner, app_config.video.inspect_timeout)
    .await?;

  Ok(Json(response))
}

#[utoipa::path(
  post,
  path = routes::VIDEO_JOBS,
  description = "Queues a stored video for processing and returns straight away. A failed job can be \
queued again. Open to signed-in users and guests; a guest can have one queued or running job.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  request_body = ProcessVideoPayload,
  responses(
    (status = ACCEPTED, description = "The queued job", body = JobDetailsResponse),
    (status = BAD_REQUEST, description = "Invalid or too large body, unsupported option or combination of options", body = ErrorBody),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin"),
    (status = NOT_FOUND, description = "File doesn't exist, isn't a source file or belongs to another owner", body = ErrorBody),
    (status = CONFLICT, description = "Job can't be queued in its current status, its source isn't stored, or a guest already has an active job", body = ErrorBody),
    (status = GONE, description = "Job has expired and its file was deleted", body = ErrorBody),
    (
      status = TOO_MANY_REQUESTS,
      description = "Rate limit exceeded (production only)",
      body = ErrorBody,
      headers(("Retry-After" = u64, description = "Seconds until the next request is allowed"))
    ),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn process_video(
  State(job_state): State<Arc<JobState>>,
  owner: Owner,
  payload: Result<Json<ProcessVideoPayload>, JsonRejection>,
) -> Result<impl IntoResponse, ApplicationError> {
  let Json(payload) = payload.map_err(|err| ApplicationError::BadRequest(err.body_text()))?;
  let options = payload.parse_options()?.to_json();
  let job = job_state
    .job_service
    .enqueue(&owner, payload.file_id, options)
    .await?;

  Ok((StatusCode::ACCEPTED, Json(job)))
}

#[utoipa::path(
  get,
  path = routes::VIDEO_WEB_SOCKET,
  description = "Live updates on all jobs of the current owner (signed-in user or guest). The \
server sends a `JobUpdate` JSON message on every status change from `queued` onwards, and a few times \
a second while a job is processed. Messages aren't replayed: after connecting, read the jobs from the \
API to get their current state. An owner can have 10 connections; one more is closed with code 1008. \
A connection too slow to take a status change is closed with code 1013; reconnect and read the jobs \
again.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  responses(
    (
      status = 101,
      description = "Switching Protocols to WebSocket.",
      body = JobUpdate,
      headers(
          ("Upgrade" = String, description = "websocket"),
          ("Connection" = String, description = "Upgrade")
      )
    ),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin"),
    (
      status = TOO_MANY_REQUESTS,
      description = "Rate limit exceeded (production only)",
      body = ErrorBody,
      headers(("Retry-After" = u64, description = "Seconds until the next request is allowed"))
    )
  )
)]
pub async fn websocket_handler(
  State(video_state): State<Arc<VideoState>>,
  owner: Owner,
  ws: WebSocketUpgrade,
) -> impl IntoResponse {
  let failed_owner = owner.clone();
  // Before the response, so that a client that reads its jobs once it is connected misses no update.
  // If the upgrade fails, the connection is dropped together with the closure
  let connection = video_state.connections.connect(owner.clone());

  ws.on_failed_upgrade(move |err| {
    error!(owner = %failed_owner, error = %err, "Error upgrading websocket");
  })
  .on_upgrade(async move |socket| match connection {
    Some(connection) => serve_connection(socket, connection).await,
    None => reject_connection(socket, &owner).await,
  })
}
