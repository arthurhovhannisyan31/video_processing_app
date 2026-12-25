use std::io;
use std::net::AddrParseError;
use std::num::{ParseFloatError, ParseIntError};

use axum::Json;
use axum::extract::multipart::MultipartError;
use axum::http::{self, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum_session::SessionError;
use serde::{Deserialize, Serialize};
use sqlx::migrate::MigrateError;
use thiserror::Error;
use tracing::error;
use tracing_subscriber::filter::ParseError;
use utoipa::ToSchema;
use validator::ValidationErrors;

use crate::core::storage::StorageError;

/// Shown to the user, also as the error of a job
pub const STORAGE_FULL_MESSAGE: &str =
  "The service is out of storage space. This isn't caused by your files, please try again later";

#[derive(Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
  pub message: String,
}

#[derive(Debug, Error)]
pub enum ApplicationError {
  #[error("Bad request: {0}")]
  BadRequest(String),
  #[error("Unauthorized")]
  Unauthorized,
  #[error("Forbidden")]
  Forbidden,
  #[error("Not found: {0}")]
  NotFound(String),
  #[error("Conflict: {0}")]
  Conflict(String),
  #[error("Gone: {0}")]
  Gone(String),
  /// `size` is the size of the whole file
  #[error("Range is outside the file of {size} bytes")]
  RangeNotSatisfiable { size: u64 },
  #[error("Internal server error: {0}")]
  Internal(String),
  #[error("Validation error")]
  Validation(#[from] ValidationErrors),
  #[error("Service unavailable: {0}")]
  ServiceUnavailable(String),
  #[error("Insufficient storage: {0}")]
  InsufficientStorage(String),
}

#[derive(Debug, Error)]
pub enum DomainError {
  #[error("Access is forbidden")]
  Forbidden,
  #[error("Invalid credentials")]
  InvalidCredentials,
  #[error("internal error: {0}")]
  Internal(String),
  #[error("User already exists")]
  UserAlreadyExists,
  #[error("Job already has a file of this kind")]
  FileAlreadyExists,
  #[error("File not found")]
  FileNotFound,
  /// Shown to the user
  #[error("The file has expired and was deleted")]
  FileExpired,
  #[error("The requested range is outside the file")]
  RangeNotSatisfiable { size: u64 },
  #[error("Job not found")]
  JobNotFound,
  /// The variants up to `GuestJobLimitReached` say why a job can't be queued. Shown to the user
  #[error("The video is still being uploaded. Try again once it is ready")]
  JobNotReady,
  #[error("The video is already queued or being processed")]
  JobAlreadyQueued,
  #[error("The video has already been processed. Upload it again to use other options")]
  JobAlreadyDone,
  #[error("The uploaded video isn't stored any more. Upload it again")]
  JobSourceMissing,
  #[error(
    "Guests can process one video at a time. Wait until the current one is finished, or sign in to \
     process several"
  )]
  GuestJobLimitReached,
  /// Shown to the user, like `GuestQuotaExceeded`
  #[error("You have used up your storage space. Delete some of your files and try again")]
  OwnerQuotaExceeded,
  #[error(
    "Storage shared by all guests is full. Sign in to use your own storage space, or try again later"
  )]
  GuestQuotaExceeded,
  #[error("User not found: {0}")]
  UserNotFound(i64),
  #[error("Sqlx error")]
  SqlxError(#[from] sqlx::Error),
}

#[derive(Debug, Error)]
pub enum StartupError {
  #[error("Failed to read env variable: {0}")]
  VarError(String),
  #[error("Failed loading .env file: {0}")]
  Dotenv(#[from] dotenvy::Error),
  #[error("Database migration error: {0}")]
  MigrationError(#[from] MigrateError),
  #[error("Axum session error")]
  SessionError(#[from] SessionError),
}

#[derive(Debug, Error)]
pub enum InputError {
  #[error("Data error: {0}")]
  DataError(String),
  #[error("Media data not found: {0}")]
  MissingMediaData(String),
  #[error("Multipart form error: {0}")]
  Multipart(#[from] MultipartError),
}

#[derive(Debug, Error)]
pub enum ServerError {
  #[error("Parse addr error: {0}")]
  AddrParseError(#[from] AddrParseError),
  #[error(transparent)]
  Domain(#[from] DomainError),
  #[error("Email address error: {0}")]
  EmailAddress(#[from] lettre::address::AddressError),
  #[error("Email message error: {0}")]
  EmailMessage(#[from] lettre::error::Error),
  #[error("Email transport error: {0}")]
  EmailTransport(#[from] lettre::transport::smtp::Error),
  #[error("Http error: {0}")]
  HttpError(#[from] http::Error),
  #[error(transparent)]
  InputError(#[from] InputError),
  #[error("JWT error: {0}")]
  Jwt(#[from] jsonwebtoken::errors::Error),
  #[error("IO Error: {0}")]
  IO(#[from] io::Error),
  #[error(transparent)]
  OtherError(#[from] anyhow::Error),
  #[error("Parse int error: {0}")]
  ParseIntError(#[from] ParseIntError),
  #[error("Parse float error: {0}")]
  ParseFloatError(#[from] ParseFloatError),
  #[error("password hash error: {0}")]
  PasswordHash(#[from] argon2::password_hash::Error),
  #[error("Processing error: {0}")]
  Processing(String),
  #[error("Processing timed out")]
  ProcessingTimeout,
  #[error("Sqlx error: {0}")]
  SqlxError(#[from] sqlx::Error),
  #[error("Serde_json error: {0}")]
  SerdeJson(#[from] serde_json::Error),
  #[error("Stale cache. Run inspection again: {0}")]
  StaleCache(String),
  #[error("Failed sending message with ws sink: {0}")]
  SocketSink(#[from] axum::Error),
  #[error(transparent)]
  StartupError(#[from] StartupError),
  #[error(transparent)]
  Storage(#[from] StorageError),
  #[error("Tokio task error: {0}")]
  TokioTaskJoinError(#[from] tokio::task::JoinError),
  #[error("Failed parsing tracing env: {0}")]
  TracingParseError(#[from] ParseError),
}

impl IntoResponse for ApplicationError {
  fn into_response(self) -> Response {
    match self {
      ApplicationError::BadRequest(msg) => {
        (StatusCode::BAD_REQUEST, Json(ErrorBody { message: msg })).into_response()
      }
      ApplicationError::Conflict(msg) => {
        (StatusCode::CONFLICT, Json(ErrorBody { message: msg })).into_response()
      }
      ApplicationError::Gone(msg) => {
        (StatusCode::GONE, Json(ErrorBody { message: msg })).into_response()
      }
      ApplicationError::RangeNotSatisfiable { size } => (
        StatusCode::RANGE_NOT_SATISFIABLE,
        [(header::CONTENT_RANGE, format!("bytes */{size}"))],
        Json(ErrorBody {
          message: "The requested range is outside the file".to_string(),
        }),
      )
        .into_response(),
      ApplicationError::Forbidden => StatusCode::FORBIDDEN.into_response(),
      ApplicationError::Internal(msg) => {
        error!(error = %msg, "internal error");

        (
          StatusCode::INTERNAL_SERVER_ERROR,
          Json(ErrorBody {
            message: "Internal server error".to_string(),
          }),
        )
          .into_response()
      }
      ApplicationError::NotFound(msg) => {
        (StatusCode::NOT_FOUND, Json(ErrorBody { message: msg })).into_response()
      }
      ApplicationError::Unauthorized => StatusCode::UNAUTHORIZED.into_response(),
      ApplicationError::Validation(err) => (
        StatusCode::BAD_REQUEST,
        Json(ErrorBody {
          message: err.to_string(),
        }),
      )
        .into_response(),
      ApplicationError::ServiceUnavailable(err) => {
        error!(error = %err, "Service is unavailable");

        StatusCode::SERVICE_UNAVAILABLE.into_response()
      }
      // Logged by `FileService`, which also stores files outside of requests
      ApplicationError::InsufficientStorage(_) => (
        StatusCode::INSUFFICIENT_STORAGE,
        Json(ErrorBody {
          message: STORAGE_FULL_MESSAGE.to_string(),
        }),
      )
        .into_response(),
    }
  }
}

impl From<DomainError> for ApplicationError {
  fn from(value: DomainError) -> Self {
    match value {
      DomainError::Forbidden => ApplicationError::Forbidden,
      DomainError::InvalidCredentials => ApplicationError::Unauthorized,
      DomainError::Internal(msg) => ApplicationError::Internal(msg),
      DomainError::UserAlreadyExists => {
        ApplicationError::Conflict("User already exists".to_string())
      }
      DomainError::FileAlreadyExists => {
        ApplicationError::Conflict("Job already has a file of this kind".to_string())
      }
      DomainError::FileNotFound | DomainError::JobNotFound => {
        ApplicationError::NotFound(value.to_string())
      }
      DomainError::FileExpired => ApplicationError::Gone(value.to_string()),
      DomainError::RangeNotSatisfiable { size } => ApplicationError::RangeNotSatisfiable { size },
      DomainError::JobNotReady
      | DomainError::JobAlreadyQueued
      | DomainError::JobAlreadyDone
      | DomainError::JobSourceMissing
      | DomainError::GuestJobLimitReached
      | DomainError::OwnerQuotaExceeded
      | DomainError::GuestQuotaExceeded => ApplicationError::Conflict(value.to_string()),
      DomainError::UserNotFound(id) => {
        ApplicationError::NotFound(format!("User not found: {}", id))
      }
      DomainError::SqlxError(msg) => ApplicationError::Internal(msg.to_string()),
    }
  }
}

impl From<ServerError> for ApplicationError {
  fn from(value: ServerError) -> Self {
    match value {
      ServerError::AddrParseError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::Domain(err) => err.into(),
      ServerError::EmailAddress(err) => ApplicationError::Internal(err.to_string()),
      ServerError::EmailMessage(err) => ApplicationError::Internal(err.to_string()),
      ServerError::EmailTransport(err) => ApplicationError::Internal(err.to_string()),
      ServerError::IO(err) => ApplicationError::Internal(err.to_string()),
      ServerError::ParseIntError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::ParseFloatError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::SqlxError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::StartupError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::TokioTaskJoinError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::InputError(err) => ApplicationError::BadRequest(err.to_string()),
      ServerError::Processing(err) => ApplicationError::Internal(err.to_string()),
      ServerError::ProcessingTimeout => ApplicationError::Internal(value.to_string()),
      ServerError::SerdeJson(err) => ApplicationError::Internal(err.to_string()),
      ServerError::Jwt(err) => ApplicationError::Internal(err.to_string()),
      ServerError::PasswordHash(err) => ApplicationError::Internal(err.to_string()),
      ServerError::HttpError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::StaleCache(err) => ApplicationError::BadRequest(err.to_string()),
      ServerError::SocketSink(err) => ApplicationError::Internal(err.to_string()),
      ServerError::TracingParseError(err) => ApplicationError::Internal(err.to_string()),
      ServerError::OtherError(err) => ApplicationError::BadRequest(err.to_string()),
      ServerError::Storage(err) => err.into(),
    }
  }
}

/// Keys and backend details stay in logs; clients get generic messages
impl From<StorageError> for ApplicationError {
  fn from(value: StorageError) -> Self {
    match value {
      StorageError::NotFound(_) => ApplicationError::NotFound("File not found".to_string()),
      StorageError::Full(err) => ApplicationError::InsufficientStorage(err),
      StorageError::Unavailable(err) => ApplicationError::ServiceUnavailable(err),
      StorageError::Other(err) => ApplicationError::Internal(err),
    }
  }
}

impl IntoResponse for ServerError {
  fn into_response(self) -> Response {
    ApplicationError::from(self).into_response()
  }
}
