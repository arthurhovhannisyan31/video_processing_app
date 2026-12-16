use std::fmt::{Display, Formatter};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Type;
use uuid::Uuid;

use crate::core::error::DomainError;
use crate::core::session::SessionId;
use crate::core::text_enum::text_enum;
use crate::features::auth::model::UserId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[sqlx(transparent)]
pub struct JobId(pub Uuid);

impl Display for JobId {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    write!(f, "{}", self.0)
  }
}

/// Who a job and its files belong to
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Owner {
  User(UserId),
  Guest(SessionId),
}

/// Safe to log: shows the user id for users and only the kind for guests, never the session id
impl Display for Owner {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    match self {
      Owner::User(user_id) => write!(f, "user {user_id}"),
      Owner::Guest(_) => f.write_str("guest"),
    }
  }
}

impl Owner {
  /// Values for the `user_id` and `guest_session_id` columns; exactly one is set
  pub fn columns(&self) -> (Option<Uuid>, Option<Uuid>) {
    match self {
      Owner::User(user_id) => (Some(user_id.0), None),
      Owner::Guest(session_id) => (None, Some(session_id.0)),
    }
  }

  pub fn from_columns(
    user_id: Option<Uuid>,
    guest_session_id: Option<Uuid>,
  ) -> Result<Self, DomainError> {
    match (user_id, guest_session_id) {
      (Some(user_id), None) => Ok(Owner::User(UserId(user_id))),
      (None, Some(session_id)) => Ok(Owner::Guest(SessionId(session_id))),
      _ => Err(DomainError::Internal(
        "row must have exactly one owner".to_string(),
      )),
    }
  }
}

text_enum!(
  /// Current state of a job; see the status flow in the PRD
  JobStatus {
    Inspecting => "inspecting",
    Ready => "ready",
    Queued => "queued",
    Processing => "processing",
    Done => "done",
    Error => "error",
    Expired => "expired",
  }
);

text_enum!(
  /// Step of a job recorded in its log
  JobType {
    Inspection => "inspection",
    Upload => "upload",
    Processing => "processing",
  }
);

text_enum!(JobProgress {
  Start => "start",
  Error => "error",
  Finish => "finish",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
  pub id: JobId,
  pub owner: Owner,
  pub status: JobStatus,
  pub file_name: Option<String>,
  pub options: Option<serde_json::Value>,
  pub error: Option<String>,
  pub attempts: i32,
  pub queued_at: Option<DateTime<Utc>>,
  pub started_at: Option<DateTime<Utc>>,
  pub finished_at: Option<DateTime<Utc>>,
  pub created_at: DateTime<Utc>,
  pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobLog {
  pub id: i64,
  pub job_id: JobId,
  pub job_type: JobType,
  pub progress: JobProgress,
  pub details: Option<String>,
  pub created_at: DateTime<Utc>,
}

/// Log row to write, for example together with a status transition
#[derive(Debug, Clone, PartialEq)]
pub struct NewJobLog {
  pub job_type: JobType,
  pub progress: JobProgress,
  pub details: Option<String>,
}

impl NewJobLog {
  pub fn new(job_type: JobType, progress: JobProgress) -> Self {
    Self {
      job_type,
      progress,
      details: None,
    }
  }

  pub fn with_details(mut self, details: impl Into<String>) -> Self {
    self.details = Some(details.into());
    self
  }
}

/// Conditional status change: applied only if the job is still in `from`
#[derive(Debug, Clone, PartialEq)]
pub struct StatusTransition {
  pub from: JobStatus,
  pub to: JobStatus,
  /// User-facing message, stored only when `to` is `JobStatus::Error`
  pub error: Option<String>,
  pub log: Option<NewJobLog>,
}
