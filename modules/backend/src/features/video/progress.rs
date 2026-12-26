//! How the server tells clients about a job, without knowing about WebSockets

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::features::jobs::model::{JobId, JobStatus, Owner};
use crate::features::video::constants::{VIDEO_MAX_PROGRESS_VALUE, VIDEO_MIN_PROGRESS_VALUE};

/// Message of the progress WebSocket: the state of a job after a status change or while it is
/// processed
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobUpdate {
  #[schema(value_type = String, format = "uuid")]
  pub job_id: JobId,
  pub status: JobStatus,
  /// Share of the video that is processed. 1 in `done`, 0 in every status but `processing`
  #[schema(minimum = 0, maximum = 1)]
  pub progress: f64,
  /// Why the job failed, only set in `error`
  #[schema(required = true)]
  pub error: Option<String>,
}

impl JobUpdate {
  pub fn status(job_id: JobId, status: JobStatus, error: Option<String>) -> Self {
    let progress = match status {
      JobStatus::Done => VIDEO_MAX_PROGRESS_VALUE,
      _ => VIDEO_MIN_PROGRESS_VALUE,
    };

    Self {
      job_id,
      status,
      progress,
      error,
    }
  }

  pub fn processing(job_id: JobId, progress: f64) -> Self {
    Self {
      job_id,
      status: JobStatus::Processing,
      progress,
      error: None,
    }
  }
}

/// Called while jobs are queued and processed, so neither method may block
pub trait ProgressReporter: Send + Sync {
  /// A new status. Call it only after the status is saved
  fn report_status(&self, owner: &Owner, update: JobUpdate);

  /// Progress within `processing`. May be dropped, a later one replaces it
  fn report_progress(&self, owner: &Owner, update: JobUpdate);
}
