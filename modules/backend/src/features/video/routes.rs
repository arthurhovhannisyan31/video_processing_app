use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::WebSocket;
use axum::extract::{DefaultBodyLimit, Multipart, State, WebSocketUpgrade};
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::{any, post};
use axum::{Json, Router};
use tower_governor::GovernorLayer;
use tower_governor::key_extractor::SmartIpKeyExtractor;
use tracing::error;

use crate::core::app_config::AppConfig;
use crate::core::app_state::AppState;
use crate::core::error::{ApplicationError, ErrorBody, ServerError};
use crate::core::governor::build_rate_limiter_config;
use crate::features::auth::owner::resolve_owner;
use crate::features::jobs::model::Owner;
use crate::features::video::inspect::dto::VideoInspectionResponse;
use crate::features::video::model::VideoStateProgress;
use crate::features::video::process::configs::mime_type;
use crate::features::video::spec::{InspectVideoPayload, ProcessVideoPayload, ProcessedVideoFile};
use crate::features::video::state::VideoState;
use crate::router::routes;

pub fn get_video_router(app_state: AppState) -> Result<Router<AppState>, ServerError> {
  // Only for the POST routes, the others take no body
  let body_limit = DefaultBodyLimit::max(app_state.app_config.video.max_body_size);
  let mut router = Router::new()
    .route(routes::VIDEO_INSPECT, post(inspect_video).layer(body_limit))
    .route(routes::VIDEO_JOBS, post(process_video).layer(body_limit))
    .route(routes::VIDEO_WEB_SOCKET, any(websocket_handler));

  if app_state.app_config.is_production {
    let governor_conf = build_rate_limiter_config(
      SmartIpKeyExtractor,
      Some(Duration::from_secs(
        app_state.app_config.video.rate_limit_period,
      )),
      Some(app_state.app_config.video.rate_limit_size),
    )?;

    {
      let mut rate_limiters = app_state.system_state.rate_limiters.lock();
      rate_limiters.push(governor_conf.limiter().clone())
    }

    router = router.layer(GovernorLayer::new(governor_conf));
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
    (status = TOO_MANY_REQUESTS, description = "Rate limit exceeded (production only)"),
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
  description = "Processes an uploaded video. Open to signed-in users and guests.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  request_body(
      content = ProcessVideoPayload,
      content_type = "multipart/form-data"
  ),
  responses(
    (
      status = OK,
      description = "Processed video file. Progress is pushed to the owner's WebSocket.",
      content(
        (inline(ProcessedVideoFile) = mime_type::MP4),
        (inline(ProcessedVideoFile) = mime_type::MKV),
        (inline(ProcessedVideoFile) = mime_type::WEBM),
        (inline(ProcessedVideoFile) = mime_type::MOV),
      ),
      headers(("Content-Disposition" = String, description = "attachment; filename=\"<name>\""))
    ),
    (status = BAD_REQUEST, description = "Invalid form data or unsupported argument", body = ErrorBody),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin"),
    (status = PAYLOAD_TOO_LARGE, description = "Request body exceeds the configured size limit"),
    (status = TOO_MANY_REQUESTS, description = "Rate limit exceeded (production only)"),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn process_video(
  State(app_config): State<Arc<AppConfig>>,
  State(video_state): State<Arc<VideoState>>,
  owner: Owner,
  media_data: Multipart,
) -> Result<impl IntoResponse, ApplicationError> {
  Ok(
    video_state
      .video_service
      .process(media_data, &owner, &app_config.video)
      .await?,
  )
}

#[utoipa::path(
  get,
  path = routes::VIDEO_WEB_SOCKET,
  description = "Job progress for the current owner (signed-in user or guest). Server sends \
`VideoStateProgress` JSON messages.",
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
      body = VideoStateProgress,
      headers(
          ("Upgrade" = String, description = "websocket"),
          ("Connection" = String, description = "Upgrade")
      )
    ),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin")
  )
)]
pub async fn websocket_handler(
  State(video_state): State<Arc<VideoState>>,
  owner: Owner,
  ws: WebSocketUpgrade,
) -> impl IntoResponse {
  let failed_owner = owner.clone();
  ws.on_failed_upgrade(move |err| {
    error!(owner = %failed_owner, error = %err, "Error upgrading websocket");
  })
  .on_upgrade(move |socket| handle_socket(socket, owner, video_state))
}

async fn handle_socket(socket: WebSocket, owner: Owner, video_state: Arc<VideoState>) {
  video_state.video_service.handle_socket(socket, owner).await;
}
