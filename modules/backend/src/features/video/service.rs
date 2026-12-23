use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Multipart;
use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use axum::http::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use parking_lot::RwLock;
use tempfile::TempDir;
use tokio::io;
use tokio::sync::{Semaphore, mpsc};
use tracing::{error, info, warn};

use crate::core::app_config::VideoConfig;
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
use crate::features::video::helpers::{build_output_meta, get_file_duration};
use crate::features::video::inspect::dto::VideoInspectionResponse;
use crate::features::video::inspect::utils::{get_display_file_name, get_failure_message};
use crate::features::video::model::{MediaMetadata, VideoStateProgress};
use crate::features::video::process::configs::{OUTPUT_PATH_SUFFIX, mime_type};
use crate::features::video::process::helpers::get_args;
use crate::features::video::{inspect, process};

pub type VideoWsConnectionsMap = RwLock<HashMap<Owner, mpsc::Sender<VideoStateProgress>>>;

pub struct VideoService {
  pub connections_map: VideoWsConnectionsMap,
  pub media_data_cache: MediaDataCache,
  // Limits parallel ffmpeg jobs so they don't compete for the same CPUs
  jobs_semaphore: Semaphore,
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
  pub fn new(
    max_concurrent_jobs: usize,
    jobs: Arc<dyn JobRepository>,
    files: Arc<FileService>,
  ) -> Self {
    Self {
      connections_map: RwLock::new(HashMap::new()),
      media_data_cache: build_media_data_cache(),
      jobs_semaphore: Semaphore::new(max_concurrent_jobs),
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

  pub async fn process(
    &self,
    media_data: Multipart,
    owner: &Owner,
    video_config: &VideoConfig,
  ) -> Result<Response<Body>, ServerError> {
    let temp_dir = create_temp_dir()?;
    let process_meta = process::form_data_reader::read(media_data, temp_dir.path()).await?;
    let output_meta = build_output_meta(
      &process_meta.local_path,
      OUTPUT_PATH_SUFFIX,
      &process_meta.format.extension,
    )?;
    let ffmpeg_args = get_args(
      &process_meta,
      &output_meta.path,
      video_config.ffmpeg_threads,
    )?;
    let duration = get_file_duration(
      &process_meta.file_name,
      owner,
      &process_meta.local_path,
      &self.media_data_cache,
      video_config.inspect_timeout,
    )
    .await?;

    let job_permit = self
      .jobs_semaphore
      .acquire()
      .await
      .map_err(|err| ServerError::Processing(format!("Jobs semaphore closed: {err}")))?;
    process::ffmpeg_runner::process_file(
      ffmpeg_args,
      &process_meta.file_name,
      &self.connections_map,
      owner,
      duration,
      video_config.process_timeout,
    )
    .await?;
    drop(job_permit);

    process::build_response::build_response(&output_meta, &process_meta.format.mime_type).await
  }

  pub async fn handle_socket(&self, socket: WebSocket, owner: Owner) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<VideoStateProgress>(10);

    let mut has_conflict = false;
    {
      let mut connections_map = self.connections_map.write();
      match connections_map.entry(owner.clone()) {
        Entry::Vacant(v) => {
          v.insert(tx);
        }
        Entry::Occupied(_o) => {
          has_conflict = true;
          warn!(owner = %owner, "Conflicting key for video WS connections map");
        }
      }
    }

    if has_conflict {
      if let Err(err) = send_close_message(
        &mut sink,
        close_code::NORMAL,
        "Duplicated connections are not allowed: Closing channel",
      )
      .await
      {
        error!(error = %err, "Failed sending ws close message");
      }

      return;
    }

    loop {
      tokio::select! {
        progress_msg = rx.recv() => {
          if let Some(msg) = progress_msg {
            let message = match serde_json::to_string(&msg) {
              Ok(text) => Message::from(text),
              Err(err) => {
                error!(owner = %owner, error = %err, "Failed to serialize progress message");
                continue;
              }
            };

            if let Err(err) = sink.send(message).await {
              error!(owner = %owner, error = %err, "Failed to send message to user");

              break; // Disconnect if the socket is broken
            }
          }
          // Err case is not needed. Sender is not dropped by ffmpeg runner so channel only closed
          // when removed from connections_map.
        }
        client_msg = stream.next() => {
          match client_msg{
            // Ping, Pong, Close are handled
            Some(Ok(_msg)) => {}
            // Connection reset without closing handshake
            Some(Err(err)) => {
              warn!(owner = %owner, err = %err, "Error receiving message from user");

              if let Err(err) = send_close_message(&mut sink, close_code::ERROR, "Error occurred: Closing channel").await {
                error!(error = %err, "Failed sending ws close message");
              }

              break;
            }
            // Connection closed
            None => {
              warn!(owner = %owner, "WebSocket connection has been closed by user");
              break;
            }
          }
        }
      }
    }

    let mut connections_map = self.connections_map.write();
    connections_map.remove(&owner);
  }
}

fn create_temp_dir() -> Result<TempDir, ServerError> {
  TempDir::new().map_err(|err| {
    ServerError::IO(io::Error::new(
      ErrorKind::PermissionDenied,
      format!("Failed to create temp directory: {err}"),
    ))
  })
}

async fn send_close_message(
  socket_sink: &mut SplitSink<WebSocket, Message>,
  code: u16,
  reason: &str,
) -> Result<(), ServerError> {
  socket_sink
    .send(Message::Close(Some(CloseFrame {
      code,
      reason: reason.into(),
    })))
    .await?;

  Ok(())
}
