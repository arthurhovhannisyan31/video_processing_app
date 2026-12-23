use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Response, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::routing::get;

use crate::core::app_state::AppState;
use crate::core::error::{ApplicationError, DomainError, ErrorBody, ServerError};
use crate::features::auth::owner::resolve_owner;
use crate::features::files::dto::FileQuery;
use crate::features::files::model::FileKind;
use crate::features::files::names::content_disposition;
use crate::features::files::range::ByteRange;
use crate::features::files::service::OpenedFile;
use crate::features::files::state::FileState;
use crate::features::jobs::model::{JobId, Owner};
use crate::features::video::process::configs::mime_type;
use crate::features::video::spec::ProcessedVideoFile;
use crate::router::routes;

/// Not rate limited, so that seeking in a video stays smooth
pub fn get_files_router(app_state: AppState) -> Router<AppState> {
  Router::new()
    .route(routes::VIDEO_JOBS_BY_ID_FILES, get(get_job_file))
    .layer(from_fn_with_state(app_state, resolve_owner))
}

#[utoipa::path(
  get,
  path = routes::VIDEO_JOBS_BY_ID_FILES,
  description = "Content of a job's source or output file, for previews and downloads. Supports a \
single byte range; a request for several ranges gets the whole file.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  params(
    ("id" = String, Path, format = "uuid", description = "Job id"),
    ("kind" = FileKind, Path, description = "Which file of the job"),
    FileQuery,
    ("Range" = Option<String>, Header, description = "One byte range, for example `bytes=0-1023`")
  ),
  responses(
    (
      status = OK,
      description = "The whole file",
      content(
        (inline(ProcessedVideoFile) = mime_type::MP4),
        (inline(ProcessedVideoFile) = mime_type::MKV),
        (inline(ProcessedVideoFile) = mime_type::WEBM),
        (inline(ProcessedVideoFile) = mime_type::MOV),
      ),
      headers(
        ("Accept-Ranges" = String, description = "bytes"),
        ("Content-Disposition" = String, description = "inline or attachment, with the file name")
      )
    ),
    (
      status = PARTIAL_CONTENT,
      description = "The requested range",
      content(
        (inline(ProcessedVideoFile) = mime_type::MP4),
        (inline(ProcessedVideoFile) = mime_type::MKV),
        (inline(ProcessedVideoFile) = mime_type::WEBM),
        (inline(ProcessedVideoFile) = mime_type::MOV),
      ),
      headers(
        ("Accept-Ranges" = String, description = "bytes"),
        ("Content-Range" = String, description = "bytes <first>-<last>/<size>"),
        ("Content-Disposition" = String, description = "inline or attachment, with the file name")
      )
    ),
    (status = BAD_REQUEST, description = "Invalid query", body = ErrorBody),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = NOT_FOUND, description = "File doesn't exist, isn't stored yet or belongs to another owner", body = ErrorBody),
    (status = GONE, description = "File has expired and was deleted", body = ErrorBody),
    (
      status = RANGE_NOT_SATISFIABLE,
      description = "Range is outside the file",
      body = ErrorBody,
      headers(("Content-Range" = String, description = "bytes */<size>"))
    ),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody),
    (status = SERVICE_UNAVAILABLE, description = "File storage is unavailable")
  )
)]
pub async fn get_job_file(
  State(file_state): State<Arc<FileState>>,
  owner: Owner,
  path: Result<Path<(JobId, FileKind)>, PathRejection>,
  query: Result<Query<FileQuery>, QueryRejection>,
  headers: HeaderMap,
) -> Result<Response<Body>, ApplicationError> {
  // An id that isn't a UUID or an unknown kind is answered like any other missing file
  let Path((job_id, kind)) = path.map_err(|_| DomainError::FileNotFound)?;
  let Query(query) = query.map_err(|err| ApplicationError::BadRequest(err.body_text()))?;

  let file = file_state
    .file_service
    .open(&owner, job_id, kind, requested_range(&headers))
    .await?;

  Ok(build_file_response(file, query.download)?)
}

fn requested_range(headers: &HeaderMap) -> Option<ByteRange> {
  // Responses carry no ETag or Last-Modified, so the condition never holds and the client must get
  // the whole file
  if headers.contains_key(header::IF_RANGE) {
    return None;
  }

  ByteRange::parse(headers.get(header::RANGE)?.to_str().ok()?)
}

fn build_file_response(file: OpenedFile, is_download: bool) -> Result<Response<Body>, ServerError> {
  let mut response = Response::builder()
    .header(header::CONTENT_TYPE, file.mime_type)
    .header(header::CONTENT_LENGTH, file.content.size)
    .header(
      header::CONTENT_DISPOSITION,
      content_disposition(&file.name, is_download),
    )
    .header(header::ACCEPT_RANGES, "bytes")
    .header(header::CACHE_CONTROL, "private")
    .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
  if let Some(range) = file.range {
    response = response.status(StatusCode::PARTIAL_CONTENT).header(
      header::CONTENT_RANGE,
      format!("bytes {}-{}/{}", range.start, range.end - 1, file.size),
    );
  }

  Ok(response.body(Body::from_stream(file.content.stream))?)
}
