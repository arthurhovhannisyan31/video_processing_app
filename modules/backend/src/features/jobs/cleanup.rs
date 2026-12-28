//! Removes old jobs and files, and what interrupted uploads leave behind

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

use crate::core::error::{DomainError, ServerError};
use crate::features::files::service::FileService;
use crate::features::jobs::constants::{
  ABANDONED_UPLOAD_AGE, CLEANUP_BATCH_SIZE, ORPHANED_OBJECT_AGE,
};
use crate::features::jobs::repository::JobRepository;

const ABANDONED_MESSAGE: &str = "The upload was interrupted. Please upload the file again";

pub struct CleanupService {
  jobs: Arc<dyn JobRepository>,
  files: Arc<FileService>,
  user_retention: Duration,
  guest_retention: Duration,
}

/// What one run did
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupSummary {
  pub expired_jobs: usize,
  pub deleted_guest_jobs: usize,
  pub abandoned_uploads: usize,
  pub stale_reservations: usize,
  pub orphaned_objects: usize,
  pub unfinished_uploads: usize,
  /// Steps that failed; the next run does their work
  pub failed_steps: usize,
}

impl CleanupService {
  pub fn new(
    jobs: Arc<dyn JobRepository>,
    files: Arc<FileService>,
    user_retention: Duration,
    guest_retention: Duration,
  ) -> Self {
    Self {
      jobs,
      files,
      user_retention,
      guest_retention,
    }
  }

  /// Runs every step; one that fails is logged and doesn't stop the others. Ages are measured from
  /// `now`. It can be dropped at any point, the next run goes on from there.
  ///
  /// Rows go first. The objects of jobs that expired or were deleted have no live row afterwards, so
  /// the step for orphaned objects removes them, now or, if storage is down, in a later run.
  pub async fn run(&self, now: DateTime<Utc>) -> CleanupSummary {
    let users_before = now - self.user_retention;
    let guests_before = now - self.guest_retention;
    let uploads_before = now - ABANDONED_UPLOAD_AGE;
    let objects_before = now - ORPHANED_OBJECT_AGE;
    let mut failed_steps = 0;
    let mut count = |step: &str, result: Result<usize, ServerError>| {
      result.unwrap_or_else(|err| {
        error!(step, error = %err, "Cleanup step failed");
        failed_steps += 1;
        0
      })
    };

    let expired_jobs = count(
      "expire user jobs",
      in_batches(|| self.jobs.expire_user_jobs(users_before, CLEANUP_BATCH_SIZE)).await,
    );
    let deleted_guest_jobs = count(
      "delete guest jobs",
      in_batches(|| {
        self
          .jobs
          .delete_guest_jobs(guests_before, CLEANUP_BATCH_SIZE)
      })
      .await,
    );
    let abandoned_uploads = count(
      "fail abandoned uploads",
      in_batches(|| {
        self
          .jobs
          .fail_abandoned(uploads_before, CLEANUP_BATCH_SIZE, ABANDONED_MESSAGE)
      })
      .await,
    );
    let stale_reservations = count(
      "release stale reservations",
      self
        .files
        .release_stale_reservations(uploads_before)
        .await
        .map_err(ServerError::from),
    );
    let orphaned_objects = count(
      "delete orphaned objects",
      self.files.delete_orphaned_objects(objects_before).await,
    );
    let unfinished_uploads = count(
      "abort unfinished uploads",
      self
        .files
        .abort_unfinished_uploads(objects_before)
        .await
        .map_err(ServerError::from),
    );

    CleanupSummary {
      expired_jobs,
      deleted_guest_jobs,
      abandoned_uploads,
      stale_reservations,
      orphaned_objects,
      unfinished_uploads,
      failed_steps,
    }
  }
}

/// Repeats `step` until it finds less than a full batch, and adds up its results
async fn in_batches<F, Fut>(step: F) -> Result<usize, ServerError>
where
  F: Fn() -> Fut,
  Fut: Future<Output = Result<usize, DomainError>>,
{
  let mut total = 0;
  loop {
    let count = step().await?;
    total += count;
    if i64::try_from(count).is_ok_and(|count| count < CLEANUP_BATCH_SIZE) {
      return Ok(total);
    }
  }
}

/// Cleans up right away and then every `interval`, until `shutdown` is cancelled
pub fn start_cleanup(
  cleanup: Arc<CleanupService>,
  interval: Duration,
  shutdown: CancellationToken,
) -> JoinHandle<()> {
  tokio::spawn(async move {
    let repeat = async {
      loop {
        match AssertUnwindSafe(cleanup.run(Utc::now()))
          .catch_unwind()
          .await
        {
          Ok(summary) => info!(
            expired_jobs = summary.expired_jobs,
            deleted_guest_jobs = summary.deleted_guest_jobs,
            abandoned_uploads = summary.abandoned_uploads,
            stale_reservations = summary.stale_reservations,
            orphaned_objects = summary.orphaned_objects,
            unfinished_uploads = summary.unfinished_uploads,
            failed_steps = summary.failed_steps,
            "Cleanup finished"
          ),
          Err(_) => error!("Cleanup panicked"),
        }
        sleep(interval).await;
      }
    };

    // Stopping half way is safe: every statement is atomic, and objects are deleted one by one
    tokio::select! {
      _ = shutdown.cancelled() => {}
      () = repeat => {}
    }
  })
}
