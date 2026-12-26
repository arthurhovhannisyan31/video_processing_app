use std::sync::Arc;

use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use validator::Validate;

use crate::core::app_state::AppState;
use crate::core::error::{ApplicationError, DomainError, ErrorBody, ServerError};
use crate::features::auth::owner::resolve_owner;
use crate::features::jobs::dto::{
  JobDetailsResponse, JobListQuery, JobListResponse, JobLogResponse,
};
use crate::features::jobs::model::{JobId, Owner};
use crate::features::jobs::state::JobState;
use crate::router::routes;

/// Routes to read and delete jobs. They are kept apart from the video router because they aren't rate limited
pub fn get_jobs_router(app_state: AppState) -> Router<AppState> {
  Router::new()
    .route(routes::VIDEO_JOBS, get(list_jobs))
    .route(routes::VIDEO_JOBS_BY_ID, get(get_job).delete(delete_job))
    .route(routes::VIDEO_JOBS_BY_ID_LOGS, get(get_job_logs))
    .layer(from_fn_with_state(app_state, resolve_owner))
}

#[utoipa::path(
  get,
  path = routes::VIDEO_JOBS,
  description = "Jobs of the current owner (signed-in user or guest), newest first.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  params(JobListQuery),
  responses(
    (status = OK, description = "One page of jobs; empty past the end", body = JobListResponse),
    (status = BAD_REQUEST, description = "Invalid limit or offset", body = ErrorBody),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn list_jobs(
  State(job_state): State<Arc<JobState>>,
  owner: Owner,
  query: Result<Query<JobListQuery>, QueryRejection>,
) -> Result<impl IntoResponse, ApplicationError> {
  let Query(query) = query.map_err(|err| ApplicationError::BadRequest(err.body_text()))?;
  query.validate()?;

  Ok(Json(job_state.job_service.list(&owner, query).await?))
}

#[utoipa::path(
  get,
  path = routes::VIDEO_JOBS_BY_ID,
  description = "A job of the current owner with its files and their inspection data.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  params(("id" = String, Path, format = "uuid", description = "Job id")),
  responses(
    (status = OK, description = "Job details", body = JobDetailsResponse),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = NOT_FOUND, description = "Job doesn't exist or belongs to another owner", body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn get_job(
  State(job_state): State<Arc<JobState>>,
  owner: Owner,
  id: Result<Path<JobId>, PathRejection>,
) -> Result<impl IntoResponse, ApplicationError> {
  let id = parse_job_id(id)?;

  Ok(Json(job_state.job_service.find(&owner, id).await?))
}

#[utoipa::path(
  get,
  path = routes::VIDEO_JOBS_BY_ID_LOGS,
  description = "Steps of a job of the current owner, oldest first.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  params(("id" = String, Path, format = "uuid", description = "Job id")),
  responses(
    (status = OK, description = "Job logs", body = Vec<JobLogResponse>),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = NOT_FOUND, description = "Job doesn't exist or belongs to another owner", body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn get_job_logs(
  State(job_state): State<Arc<JobState>>,
  owner: Owner,
  id: Result<Path<JobId>, PathRejection>,
) -> Result<impl IntoResponse, ApplicationError> {
  let id = parse_job_id(id)?;

  Ok(Json(job_state.job_service.list_logs(&owner, id).await?))
}

#[utoipa::path(
  delete,
  path = routes::VIDEO_JOBS_BY_ID,
  description = "Deletes a job of the current owner in any status, with its files and logs. Stops \
the job if it is queued or being processed.",
  security(
    ("bearer_auth" = []),
    ("access_token_cookie" = []),
    ("guest_session" = []),
    ()
  ),
  params(("id" = String, Path, format = "uuid", description = "Job id")),
  responses(
    (status = NO_CONTENT, description = "Job is deleted and its space is free"),
    (status = UNAUTHORIZED, description = "JWT is invalid, expired or issued before the last password change"),
    (status = FORBIDDEN, description = "Cookie-authenticated request from a missing or disallowed Origin"),
    (status = NOT_FOUND, description = "Job doesn't exist or belongs to another owner", body = ErrorBody),
    (status = INTERNAL_SERVER_ERROR, description = "Server internal error", body = ErrorBody)
  )
)]
pub async fn delete_job(
  State(job_state): State<Arc<JobState>>,
  owner: Owner,
  id: Result<Path<JobId>, PathRejection>,
) -> Result<impl IntoResponse, ApplicationError> {
  let id = parse_job_id(id)?;
  // In a task of its own, so that a client that disconnects can't stop it half way
  tokio::spawn(async move { job_state.job_service.delete(&owner, id).await })
    .await
    .map_err(ServerError::from)??;

  Ok(StatusCode::NO_CONTENT)
}

/// No job has an id that isn't a UUID, so it is answered like any other unknown id
fn parse_job_id(id: Result<Path<JobId>, PathRejection>) -> Result<JobId, DomainError> {
  id.map(|Path(id)| id).map_err(|_| DomainError::JobNotFound)
}
