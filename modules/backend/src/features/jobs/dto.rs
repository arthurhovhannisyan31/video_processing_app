use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use tracing::warn;
use utoipa::{IntoParams, ToSchema};
use validator::Validate;

use crate::features::files::model::{FileId, FileKind, StoredFile};
use crate::features::jobs::constants::{JOBS_DEFAULT_LIMIT, JOBS_MAX_LIMIT};
use crate::features::jobs::model::{Job, JobId, JobLog, JobProgress, JobStatus, JobType, Owner};
use crate::features::video::model::MediaMetadata;

#[derive(Debug, Clone, Copy, Deserialize, Validate, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct JobListQuery {
  /// Page size
  #[serde(default = "default_limit")]
  #[validate(range(min = 1, max = JOBS_MAX_LIMIT, message = "limit must be between 1 and 100"))]
  #[param(minimum = 1, maximum = 100, default = 20)]
  pub limit: i64,
  /// Jobs to skip. New uploads shift the pages, so drop duplicates by job id when loading more
  #[serde(default)]
  #[validate(range(min = 0, message = "offset must be 0 or more"))]
  #[param(minimum = 0, default = 0)]
  pub offset: i64,
}

fn default_limit() -> i64 {
  JOBS_DEFAULT_LIMIT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum OwnerKind {
  User,
  Guest,
}

impl From<&Owner> for OwnerKind {
  fn from(owner: &Owner) -> Self {
    match owner {
      Owner::User(_) => Self::User,
      Owner::Guest(_) => Self::Guest,
    }
  }
}

/// Fields shared by the job list and the job details
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobSummary {
  #[schema(value_type = String, format = "uuid")]
  pub id: JobId,
  pub owner: OwnerKind,
  /// When the job and its files are deleted. Only for guest jobs
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub expires_at: Option<DateTime<Utc>>,
  pub status: JobStatus,
  /// Name of the uploaded file; null if the upload failed before it was read
  pub file_name: Option<String>,
  /// Why the job failed; only set in status `error`
  pub error: Option<String>,
  pub created_at: DateTime<Utc>,
  /// Last status change
  pub updated_at: DateTime<Utc>,
}

impl JobSummary {
  pub fn new(job: &Job, guest_retention: Duration) -> Self {
    let expires_at = match job.owner {
      Owner::User(_) => None,
      Owner::Guest(_) => TimeDelta::from_std(guest_retention)
        .ok()
        .and_then(|retention| job.updated_at.checked_add_signed(retention)),
    };

    Self {
      id: job.id,
      owner: OwnerKind::from(&job.owner),
      expires_at,
      status: job.status,
      file_name: job.file_name.clone(),
      error: job.error.clone(),
      created_at: job.created_at,
      updated_at: job.updated_at,
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobFileSummary {
  #[schema(value_type = String, format = "uuid")]
  pub id: FileId,
  pub name: String,
  pub size_bytes: i64,
  pub mime_type: String,
  /// Whether the content can be opened. `false` while it is being stored and once it has expired
  pub is_available: bool,
  pub created_at: DateTime<Utc>,
}

impl From<&StoredFile> for JobFileSummary {
  fn from(file: &StoredFile) -> Self {
    Self {
      id: file.id,
      name: file.name.clone(),
      size_bytes: file.size_bytes,
      mime_type: file.mime_type.clone(),
      is_available: file.is_available(),
      created_at: file.created_at,
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobFileDetails {
  #[serde(flatten)]
  pub summary: JobFileSummary,
  /// Inspection data; null if there is none
  pub metadata: Option<MediaMetadata>,
}

impl From<&StoredFile> for JobFileDetails {
  fn from(file: &StoredFile) -> Self {
    let metadata = MediaMetadata::deserialize(&file.meta)
      .inspect_err(|err| warn!(file_id = %file.id, error = %err, "Unreadable file metadata"))
      .ok();

    Self {
      summary: file.into(),
      metadata,
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobLogResponse {
  pub id: i64,
  #[serde(rename = "type")]
  pub job_type: JobType,
  pub progress: JobProgress,
  pub details: Option<String>,
  pub created_at: DateTime<Utc>,
}

impl From<JobLog> for JobLogResponse {
  fn from(log: JobLog) -> Self {
    Self {
      id: log.id,
      job_type: log.job_type,
      progress: log.progress,
      details: log.details,
      created_at: log.created_at,
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobListItem {
  #[serde(flatten)]
  pub summary: JobSummary,
  pub latest_log: Option<JobLogResponse>,
  pub source: Option<JobFileSummary>,
  pub output: Option<JobFileSummary>,
}

impl JobListItem {
  pub fn new(
    job: &Job,
    latest_log: Option<JobLog>,
    files: &[StoredFile],
    guest_retention: Duration,
  ) -> Self {
    Self {
      summary: JobSummary::new(job, guest_retention),
      latest_log: latest_log.map(JobLogResponse::from),
      source: find_kind(files, FileKind::Source).map(JobFileSummary::from),
      output: find_kind(files, FileKind::Output).map(JobFileSummary::from),
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobListResponse {
  /// Newest first
  pub items: Vec<JobListItem>,
  /// All jobs of the owner, not just this page
  pub total: i64,
  pub limit: i64,
  pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobDetailsResponse {
  #[serde(flatten)]
  pub summary: JobSummary,
  /// Processing options; null before processing
  #[schema(value_type = Option<Object>)]
  pub options: Option<serde_json::Value>,
  pub queued_at: Option<DateTime<Utc>>,
  pub started_at: Option<DateTime<Utc>>,
  pub finished_at: Option<DateTime<Utc>>,
  pub source: Option<JobFileDetails>,
  pub output: Option<JobFileDetails>,
}

impl JobDetailsResponse {
  pub fn new(job: Job, files: &[StoredFile], guest_retention: Duration) -> Self {
    Self {
      summary: JobSummary::new(&job, guest_retention),
      options: job.options,
      queued_at: job.queued_at,
      started_at: job.started_at,
      finished_at: job.finished_at,
      source: find_kind(files, FileKind::Source).map(JobFileDetails::from),
      output: find_kind(files, FileKind::Output).map(JobFileDetails::from),
    }
  }
}

fn find_kind(files: &[StoredFile], kind: FileKind) -> Option<&StoredFile> {
  files.iter().find(|file| file.kind == kind)
}
