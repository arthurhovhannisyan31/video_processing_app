use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Multipart;
use tracing::{error, info, warn};

use crate::core::error::{DomainError, ServerError};
use crate::core::hash::calculate_hash;
use crate::features::files::model::{FileKind, NewStoredFile, StoredFile, object_key};
use crate::features::files::service::FileService;
use crate::features::jobs::model::{
  JobId, JobProgress, JobStatus, JobType, NewJobLog, Owner, StatusTransition,
};
use crate::features::jobs::repository::JobRepository;
use crate::features::video::cache::{MediaDataCache, build_media_data_cache};
use crate::features::video::constants::SOURCE_EXTENSION;
use crate::features::video::helpers::create_temp_dir;
use crate::features::video::inspect;
use crate::features::video::inspect::dto::VideoInspectionResponse;
use crate::features::video::inspect::utils::{get_display_file_name, get_failure_message};
use crate::features::video::model::MediaMetadata;
use crate::features::video::process::configs::mime_type;

pub struct VideoService {
  pub media_data_cache: MediaDataCache,
  jobs: Arc<dyn JobRepository>,
  files: Arc<FileService>,
}

/// An upload saved in the temp directory and read by `ffprobe`
struct InspectedUpload {
  file_name: String,
  local_path: String,
  media: MediaMetadata,
}

impl VideoService {
  pub fn new(jobs: Arc<dyn JobRepository>, files: Arc<FileService>) -> Self {
    Self {
      media_data_cache: build_media_data_cache(),
      jobs,
      files,
    }
  }

  /// Creates a job for the upload, inspects it and stores it as the job's source file. A failure
  /// leaves the job in `error` with the reason, unless the owner has no space left: then there is
  /// no job at all.
  ///
  /// A client that disconnects stops this half way; cleanup takes care of the job.
  pub async fn inspect(
    &self,
    media_data: Multipart,
    owner: &Owner,
    video_inspect_timeout: Duration,
  ) -> Result<VideoInspectionResponse, ServerError> {
    self.files.check_space(owner).await?;

    let start = NewJobLog::new(JobType::Inspection, JobProgress::Start);
    let job_id = self.jobs.create(owner, Some(start)).await?.id;

    let temp_dir = match create_temp_dir() {
      Ok(temp_dir) => temp_dir,
      Err(err) => return Err(self.fail_job(job_id, owner, JobType::Inspection, err).await),
    };
    let upload = match self
      .inspect_upload(
        media_data,
        owner,
        job_id,
        temp_dir.path(),
        video_inspect_timeout,
      )
      .await
    {
      Ok(upload) => upload,
      Err(err) => return Err(self.fail_job(job_id, owner, JobType::Inspection, err).await),
    };
    let file = match self.store_upload(&upload, owner, job_id).await {
      Ok(file) => file,
      Err(err) => return Err(self.fail_job(job_id, owner, JobType::Upload, err).await),
    };

    info!(%job_id, %owner, "Upload inspected and stored");

    Ok(VideoInspectionResponse::new(
      job_id,
      file.id,
      upload.file_name,
      upload.media,
    ))
  }

  async fn inspect_upload(
    &self,
    media_data: Multipart,
    owner: &Owner,
    job_id: JobId,
    temp_dir: &Path,
    video_inspect_timeout: Duration,
  ) -> Result<InspectedUpload, ServerError> {
    let mut sent_name = None;
    let read = inspect::form_data_reader::read(media_data, temp_dir, &mut sent_name).await;
    // Saved before looking at the result, so that failed uploads are listed with their name
    let file_name = get_display_file_name(&sent_name.unwrap_or_default());
    if !file_name.is_empty() && !self.jobs.set_file_name(job_id, &file_name).await? {
      return Err(DomainError::JobNotFound.into());
    }
    let read = read?;

    let inspection_raw_data =
      inspect::ffprobe_runner::inspect_file(&read.local_path, video_inspect_timeout).await?;
    let media = inspect::ffprobe_mapper::map_media_meta(inspection_raw_data)?;
    self
      .media_data_cache
      .insert(calculate_hash(&(&read.file_name, owner)), media.clone());

    let logs = [
      NewJobLog::new(JobType::Inspection, JobProgress::Finish),
      NewJobLog::new(JobType::Upload, JobProgress::Start),
    ];
    self.jobs.add_logs(job_id, &logs).await?;

    Ok(InspectedUpload {
      file_name,
      local_path: read.local_path,
      media,
    })
  }

  /// Stores the source file and moves the job to `ready`
  async fn store_upload(
    &self,
    upload: &InspectedUpload,
    owner: &Owner,
    job_id: JobId,
  ) -> Result<StoredFile, ServerError> {
    let source = NewStoredFile {
      job_id,
      kind: FileKind::Source,
      name: upload.file_name.clone(),
      size_bytes: upload.media.file_size_bytes,
      mime_type: mime_type::MP4.to_string(),
      meta: serde_json::to_value(&upload.media)?,
      path: object_key(job_id, FileKind::Source, SOURCE_EXTENSION),
    };
    let file = self
      .files
      .store(owner, source, Path::new(&upload.local_path))
      .await?;

    let is_ready = self
      .jobs
      .transition(
        job_id,
        StatusTransition {
          from: JobStatus::Inspecting,
          to: JobStatus::Ready,
          error: None,
          log: Some(NewJobLog::new(JobType::Upload, JobProgress::Finish)),
        },
      )
      .await?;
    if !is_ready {
      // Deleted, or given up by cleanup, after the file was stored
      self.files.discard(&file).await;
      return Err(DomainError::JobNotFound.into());
    }

    Ok(file)
  }

  /// Moves the job to `error` with a reason that is safe to show, and returns the original error
  async fn fail_job(
    &self,
    job_id: JobId,
    owner: &Owner,
    step: JobType,
    err: ServerError,
  ) -> ServerError {
    if matches!(err, ServerError::Domain(DomainError::JobNotFound)) {
      info!(%job_id, %owner, "Job was deleted during the upload");
      return err;
    }

    let message = get_failure_message(&err);
    // The full `ffprobe` output goes to the log only, storage errors can contain object keys
    match &err {
      ServerError::Processing(details) => {
        warn!(%job_id, %owner, %step, reason = %message, %details, "Upload failed")
      }
      _ => warn!(%job_id, %owner, %step, reason = %message, "Upload failed"),
    }

    let transition = StatusTransition {
      from: JobStatus::Inspecting,
      to: JobStatus::Error,
      error: Some(message.clone()),
      log: Some(NewJobLog::new(step, JobProgress::Error).with_details(message)),
    };
    if let Err(update_err) = self.jobs.transition(job_id, transition).await {
      error!(%job_id, error = %update_err, "Failed to mark job as failed");
    }

    err
  }
}
