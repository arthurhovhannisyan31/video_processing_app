use std::fmt::{Display, Formatter};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Type;
use uuid::Uuid;

use crate::core::text_enum::text_enum;
use crate::features::jobs::model::{JobId, Owner};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[sqlx(transparent)]
pub struct FileId(pub Uuid);

impl Display for FileId {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    write!(f, "{}", self.0)
  }
}

text_enum!(FileKind {
  Source => "source",
  Output => "output",
});

/// Key of a job's object in storage. It never contains anything the user sent
pub fn object_key(job_id: JobId, kind: FileKind, extension: &str) -> String {
  format!("{}/{kind}.{extension}", object_prefix(job_id))
}

/// Everything stored for a job is under this prefix
pub fn object_prefix(job_id: JobId) -> String {
  format!("jobs/{job_id}")
}

/// A `files` row. While `stored_at` is `None` it is only a quota reservation.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredFile {
  pub id: FileId,
  pub owner: Owner,
  pub job_id: JobId,
  pub kind: FileKind,
  pub name: String,
  pub size_bytes: i64,
  pub mime_type: String,
  pub meta: serde_json::Value,
  pub path: String,
  pub stored_at: Option<DateTime<Utc>>,
  pub deleted_at: Option<DateTime<Utc>>,
  pub created_at: DateTime<Utc>,
}

impl StoredFile {
  /// Whether the content is in storage: not a reservation and not deleted
  pub fn is_available(&self) -> bool {
    self.stored_at.is_some() && self.deleted_at.is_none()
  }
}

/// Values for a new `files` row; the owner is copied from the job
#[derive(Debug, Clone, PartialEq)]
pub struct NewStoredFile {
  pub job_id: JobId,
  pub kind: FileKind,
  pub name: String,
  pub size_bytes: i64,
  pub mime_type: String,
  pub meta: serde_json::Value,
  pub path: String,
}
