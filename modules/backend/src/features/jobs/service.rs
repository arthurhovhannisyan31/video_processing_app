use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tracing::info;

use crate::core::error::DomainError;
use crate::features::files::model::{FileId, StoredFile};
use crate::features::files::repository::FileRepository;
use crate::features::files::service::FileService;
use crate::features::jobs::dto::{
  JobDetailsResponse, JobListItem, JobListQuery, JobListResponse, JobLogResponse,
};
use crate::features::jobs::model::{JobId, JobLog, Owner};
use crate::features::jobs::repository::JobRepository;
use crate::features::jobs::running::RunningJobs;
use crate::features::video::progress::{JobUpdate, ProgressReporter};

/// Lists, shows, queues and deletes jobs. A job of another owner looks the same as one that doesn't exist
pub struct JobService {
  jobs: Arc<dyn JobRepository>,
  files: Arc<dyn FileRepository>,
  file_service: Arc<FileService>,
  progress: Arc<dyn ProgressReporter>,
  guest_retention: Duration,
  queue_signal: Arc<Notify>,
  running: Arc<RunningJobs>,
}

impl JobService {
  pub fn new(
    jobs: Arc<dyn JobRepository>,
    files: Arc<dyn FileRepository>,
    file_service: Arc<FileService>,
    progress: Arc<dyn ProgressReporter>,
    guest_retention: Duration,
  ) -> Self {
    Self {
      jobs,
      files,
      file_service,
      progress,
      guest_retention,
      queue_signal: Arc::new(Notify::new()),
      running: Arc::new(RunningJobs::default()),
    }
  }

  /// Notified after each queued job. Signals sent while nobody waits are merged into one, so a woken
  /// worker has to take jobs until the queue is empty
  pub fn queue_signal(&self) -> Arc<Notify> {
    self.queue_signal.clone()
  }

  /// Workers register their jobs here, so that `delete` can stop them
  pub fn running_jobs(&self) -> Arc<RunningJobs> {
    self.running.clone()
  }

  /// Queues the job of a source file for processing and wakes a worker
  pub async fn enqueue(
    &self,
    owner: &Owner,
    source_id: FileId,
    options: serde_json::Value,
  ) -> Result<JobDetailsResponse, DomainError> {
    let job = self.jobs.enqueue(owner, source_id, options).await?;
    // Before waking a worker, so that clients see `queued` before `processing`
    self
      .progress
      .report_status(owner, JobUpdate::status(job.id, job.status, None));
    self.queue_signal.notify_one();
    info!(job_id = %job.id, %owner, "Job queued");

    let files = self.files.find_for_jobs(owner, &[job.id]).await?;

    Ok(JobDetailsResponse::new(job, &files, self.guest_retention))
  }

  /// One page of the owner's jobs, newest first. Takes four queries, whatever the page size
  pub async fn list(
    &self,
    owner: &Owner,
    query: JobListQuery,
  ) -> Result<JobListResponse, DomainError> {
    let JobListQuery { limit, offset } = query;
    let total = self.jobs.count(owner).await?;
    let jobs = self.jobs.list(owner, limit, offset).await?;
    let ids: Vec<JobId> = jobs.iter().map(|job| job.id).collect();

    let mut latest_logs: HashMap<JobId, JobLog> = self
      .jobs
      .find_latest_logs(owner, &ids)
      .await?
      .into_iter()
      .map(|log| (log.job_id, log))
      .collect();
    let mut files: HashMap<JobId, Vec<StoredFile>> = HashMap::new();
    for file in self.files.find_for_jobs(owner, &ids).await? {
      files.entry(file.job_id).or_default().push(file);
    }

    let items = jobs
      .iter()
      .map(|job| {
        JobListItem::new(
          job,
          latest_logs.remove(&job.id),
          files.get(&job.id).map_or(&[], Vec::as_slice),
          self.guest_retention,
        )
      })
      .collect();

    Ok(JobListResponse {
      items,
      total,
      limit,
      offset,
    })
  }

  pub async fn find(&self, owner: &Owner, id: JobId) -> Result<JobDetailsResponse, DomainError> {
    let job = self
      .jobs
      .find(owner, id)
      .await?
      .ok_or(DomainError::JobNotFound)?;
    let files = self.files.find_for_jobs(owner, &[id]).await?;

    Ok(JobDetailsResponse::new(job, &files, self.guest_retention))
  }

  /// Deletes the job in any status, stops its processing and frees its space. An upload or worker
  /// that is still busy with the job finds the rows gone and discards its own result
  pub async fn delete(&self, owner: &Owner, id: JobId) -> Result<(), DomainError> {
    if !self.jobs.delete(owner, id).await? {
      return Err(DomainError::JobNotFound);
    }
    // After the deletion, otherwise the worker would put the job back in the queue
    let was_running = self.running.cancel(id);
    info!(job_id = %id, %owner, was_running, "Job deleted");
    self.file_service.delete_objects(id).await;

    Ok(())
  }

  /// Logs of the job, oldest first
  pub async fn list_logs(
    &self,
    owner: &Owner,
    id: JobId,
  ) -> Result<Vec<JobLogResponse>, DomainError> {
    // An empty list alone can't tell a job without logs from an unknown one
    if self.jobs.find(owner, id).await?.is_none() {
      return Err(DomainError::JobNotFound);
    }
    let logs = self.jobs.list_logs(owner, id).await?;

    Ok(logs.into_iter().map(JobLogResponse::from).collect())
  }
}
