use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::features::files::model::FileId;
use crate::features::jobs::model::JobId;
use crate::features::video::model::{AudioStream, MediaMetadata, VideoStream};

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct VideoInspectionResponse {
  /// Job created for the upload
  #[schema(value_type = String, format = "uuid")]
  pub job_id: JobId,
  /// Stored source file of the job
  #[schema(value_type = String, format = "uuid")]
  pub file_id: FileId,
  pub original_file_name: String,
  pub file_size_bytes: i64,
  pub duration_seconds: f64,
  pub video_streams: Vec<VideoStream>,
  pub audio_streams: Vec<AudioStream>,
}

impl VideoInspectionResponse {
  pub fn new(
    job_id: JobId,
    file_id: FileId,
    original_file_name: String,
    media: MediaMetadata,
  ) -> Self {
    let MediaMetadata {
      duration_seconds,
      file_size_bytes,
      video_streams,
      audio_streams,
    } = media;

    Self {
      job_id,
      file_id,
      original_file_name,
      file_size_bytes,
      duration_seconds,
      video_streams,
      audio_streams,
    }
  }
}
