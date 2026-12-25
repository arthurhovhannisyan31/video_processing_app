use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::Arc;

use futures_util::FutureExt;
use parking_lot::Mutex;
use serde::Deserialize;
use tokio::sync::Notify;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::core::app_config::VideoConfig;
use crate::core::error::{DomainError, ServerError};
use crate::features::files::model::{FileKind, NewStoredFile, StoredFile, object_key};
use crate::features::files::names::output_file_name;
use crate::features::files::service::FileService;
use crate::features::jobs::model::{
  Job, JobId, JobProgress, JobStatus, JobType, NewJobLog, StatusTransition,
};
use crate::features::jobs::repository::JobRepository;
use crate::features::video::constants::{
  JOB_MAX_ATTEMPTS, SOURCE_FILE_NAME, VIDEO_MAX_PROGRESS_VALUE, VIDEO_MIN_PROGRESS_VALUE,
  WORKER_POLL_INTERVAL,
};
use crate::features::video::helpers::create_temp_dir;
use crate::features::video::inspect::ffprobe_mapper::map_media_meta;
use crate::features::video::inspect::ffprobe_runner::inspect_file;
use crate::features::video::model::MediaMetadata;
use crate::features::video::process::ffmpeg_runner::process_file;
use crate::features::video::process::helpers::{get_args, get_failure_message};
use crate::features::video::process::types::ProcessingOptions;
use crate::features::video::progress::{JobUpdate, ProgressReporter};

const INTERRUPTED_MESSAGE: &str =
  "Processing was interrupted too many times. Please try again, or use other options";

/// Processes queued jobs, one per call of `run_next`
pub struct JobWorker {
  jobs: Arc<dyn JobRepository>,
  files: Arc<FileService>,
  progress: Arc<dyn ProgressReporter>,
  queue_signal: Arc<Notify>,
  config: VideoConfig,
  /// Cancels the processing of each job that is running now
  running: Mutex<HashMap<JobId, CancellationToken>>,
}

/// How the processing of a job ended, before it is saved
enum Outcome {
  Stored(StoredFile),
  Failed(ServerError),
  Cancelled,
}

/// Whether a final status was saved
#[derive(Debug, PartialEq)]
enum Saved {
  Yes,
  /// The job was deleted
  JobGone,
  /// The database didn't answer until shutdown; recovery deals with the job at the next start
  Unknown,
}

impl JobWorker {
  pub fn new(
    jobs: Arc<dyn JobRepository>,
    files: Arc<FileService>,
    progress: Arc<dyn ProgressReporter>,
    queue_signal: Arc<Notify>,
    config: VideoConfig,
  ) -> Self {
    Self {
      jobs,
      files,
      progress,
      queue_signal,
      config,
      running: Mutex::new(HashMap::new()),
    }
  }

  pub fn queue_signal(&self) -> &Notify {
    &self.queue_signal
  }

  /// Stops the processing of a job. Returns `false` when it isn't running. A job that still exists
  /// goes back to the queue, so delete it first to stop it for good
  pub fn cancel(&self, job_id: JobId) -> bool {
    let running = self.running.lock();
    let token = running.get(&job_id);
    if let Some(token) = token {
      token.cancel();
    }

    token.is_some()
  }

  /// Requeues jobs that a restart interrupted, or fails them after too many attempts. Call it only
  /// while no job is running
  pub async fn recover(&self) -> Result<(), DomainError> {
    for job in self.jobs.list_processing().await? {
      self.files.discard_output(&job.owner, job.id).await?;
      let transition = interrupted(&job);
      info!(job_id = %job.id, attempts = job.attempts, status = %transition.to, "Job recovered");
      self.jobs.transition(job.id, transition).await?;
    }

    Ok(())
  }

  /// Claims the oldest queued job and processes it to the end. Returns its id, or `None` when the
  /// queue is empty. Cancelling `shutdown` stops the job and puts it back in the queue
  pub async fn run_next(&self, shutdown: &CancellationToken) -> Result<Option<JobId>, DomainError> {
    let Some(job) = self.jobs.claim().await? else {
      return Ok(None);
    };
    // Signals are merged while no worker waits, so there may be more jobs than woken workers
    self.queue_signal.notify_one();
    info!(job_id = %job.id, owner = %job.owner, attempt = job.attempts, "Processing started");

    let cancelled = shutdown.child_token();
    self.running.lock().insert(job.id, cancelled.clone());
    let outcome = self.process(&job, &cancelled).await;
    self.running.lock().remove(&job.id);

    match outcome {
      Outcome::Stored(output) => self.finish(&job, &output, shutdown).await,
      Outcome::Failed(err) => self.fail(&job, err, shutdown).await,
      Outcome::Cancelled => self.interrupt(&job, shutdown).await,
    }

    Ok(Some(job.id))
  }

  async fn process(&self, job: &Job, cancelled: &CancellationToken) -> Outcome {
    // Lives out here so that it is removed after ffmpeg is gone, however processing ends
    let temp_dir = match create_temp_dir() {
      Ok(temp_dir) => temp_dir,
      Err(err) => return Outcome::Failed(err),
    };
    let work = AssertUnwindSafe(self.create_output(job, temp_dir.path())).catch_unwind();

    tokio::select! {
      biased;
      _ = cancelled.cancelled() => Outcome::Cancelled,
      result = work => match result {
        Ok(Ok(output)) => Outcome::Stored(output),
        Ok(Err(err)) => Outcome::Failed(err),
        Err(_) => Outcome::Failed(DomainError::Internal("Processing panicked".to_string()).into()),
      }
    }
  }

  async fn create_output(&self, job: &Job, temp_dir: &Path) -> Result<StoredFile, ServerError> {
    self.report(job, JobStatus::Processing, VIDEO_MIN_PROGRESS_VALUE, None);

    let options = job.options.as_ref().ok_or_else(|| {
      DomainError::Internal("A queued job must have processing options".to_string())
    })?;
    let options = ProcessingOptions::from_json(options)?;
    // An earlier attempt may have left a reservation, and a job has only one output
    self.files.discard_output(&job.owner, job.id).await?;

    let source_path = temp_dir.join(SOURCE_FILE_NAME);
    let source = self
      .files
      .copy_source(&job.owner, job.id, &source_path)
      .await?;
    // Only used for the progress, so processing goes on without it
    let duration =
      MediaMetadata::deserialize(&source.meta).map_or(0.0, |meta| meta.duration_seconds);

    let extension = options.format.extension.to_string();
    let output_path = temp_dir.join(format!("output.{extension}"));
    let output = output_path.to_string_lossy();
    let args = get_args(
      &source_path.to_string_lossy(),
      &options,
      &output,
      self.config.ffmpeg_threads,
    )?;
    process_file(args, duration, self.config.process_timeout, |progress| {
      self.report(job, JobStatus::Processing, progress, None);
    })
    .await?;

    let media = map_media_meta(inspect_file(&output, self.config.inspect_timeout).await?)?;
    let file = NewStoredFile {
      job_id: job.id,
      kind: FileKind::Output,
      name: output_file_name(&source.name, &extension),
      size_bytes: media.file_size_bytes,
      mime_type: options.format.mime_type,
      meta: serde_json::to_value(&media)?,
      path: object_key(job.id, FileKind::Output, &extension),
    };

    self.files.store(&job.owner, file, &output_path).await
  }

  async fn finish(&self, job: &Job, output: &StoredFile, shutdown: &CancellationToken) {
    let transition = StatusTransition {
      from: JobStatus::Processing,
      to: JobStatus::Done,
      error: None,
      log: Some(NewJobLog::new(JobType::Processing, JobProgress::Finish)),
    };
    match self.save(job, transition, shutdown).await {
      Saved::Yes => {
        info!(job_id = %job.id, owner = %job.owner, "Processing finished");
        self.report(job, JobStatus::Done, VIDEO_MAX_PROGRESS_VALUE, None);
      }
      Saved::JobGone => {
        info!(job_id = %job.id, "Job was deleted, its output is discarded");
        self.files.discard(output).await;
      }
      Saved::Unknown => {}
    }
  }

  async fn fail(&self, job: &Job, err: ServerError, shutdown: &CancellationToken) {
    if matches!(err, ServerError::Domain(DomainError::JobNotFound)) {
      info!(job_id = %job.id, "Job was deleted while it was processed");
      return;
    }

    let message = get_failure_message(&err);
    match &err {
      // Can contain object keys
      ServerError::Storage(_) => {
        warn!(job_id = %job.id, owner = %job.owner, reason = message, "Processing failed")
      }
      _ => {
        warn!(job_id = %job.id, owner = %job.owner, reason = message, error = %err, "Processing failed")
      }
    }

    // Before the status, because the job can be queued again as soon as it is in `error`
    self.discard_output(job).await;
    let saved = self.save(job, failed(&message), shutdown).await;
    if saved == Saved::Yes {
      self.report(
        job,
        JobStatus::Error,
        VIDEO_MIN_PROGRESS_VALUE,
        Some(message),
      );
    }
  }

  /// Puts a cancelled job back in the queue
  async fn interrupt(&self, job: &Job, shutdown: &CancellationToken) {
    let transition = interrupted(job);
    info!(job_id = %job.id, status = %transition.to, "Processing interrupted");

    // The status first: storage may be too slow for the time left until the server is killed
    self.save(job, transition, shutdown).await;
    self.discard_output(job).await;
  }

  /// Saves a status, trying again while the database is unavailable. Otherwise the job would stay
  /// in `processing` until the next restart
  async fn save(
    &self,
    job: &Job,
    transition: StatusTransition,
    shutdown: &CancellationToken,
  ) -> Saved {
    loop {
      match self.try_save(job, &transition).await {
        Ok(true) => return Saved::Yes,
        Ok(false) => return Saved::JobGone,
        Err(err) => error!(job_id = %job.id, error = %err, "Failed to save job status"),
      }
      tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Saved::Unknown,
        _ = sleep(WORKER_POLL_INTERVAL) => {}
      }
    }
  }

  async fn try_save(&self, job: &Job, transition: &StatusTransition) -> Result<bool, DomainError> {
    if self.jobs.transition(job.id, transition.clone()).await? {
      return Ok(true);
    }
    // An earlier try may have been saved although its answer got lost
    let current = self.jobs.find(&job.owner, job.id).await?;

    Ok(current.is_some_and(|current| current.status == transition.to))
  }

  async fn discard_output(&self, job: &Job) {
    if let Err(err) = self.files.discard_output(&job.owner, job.id).await {
      warn!(job_id = %job.id, error = %err, "Failed to discard output");
    }
  }

  fn report(&self, job: &Job, status: JobStatus, progress: f64, error: Option<String>) {
    let update = JobUpdate {
      job_id: job.id,
      file_name: job.file_name.clone().unwrap_or_default(),
      status,
      progress,
      error,
    };
    self.progress.report(&job.owner, update);
  }
}

fn failed(message: &str) -> StatusTransition {
  StatusTransition {
    from: JobStatus::Processing,
    to: JobStatus::Error,
    error: Some(message.to_string()),
    log: Some(NewJobLog::new(JobType::Processing, JobProgress::Error).with_details(message)),
  }
}

/// Back to the queue, at its old place, unless the job has used up its attempts
fn interrupted(job: &Job) -> StatusTransition {
  if job.attempts >= JOB_MAX_ATTEMPTS {
    return failed(INTERRUPTED_MESSAGE);
  }

  StatusTransition {
    from: JobStatus::Processing,
    to: JobStatus::Queued,
    error: None,
    log: None,
  }
}
