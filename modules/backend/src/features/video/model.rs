use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Inspection data, also stored as `meta` of the file
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct MediaMetadata {
  pub duration_seconds: f64,
  pub file_size_bytes: i64,
  pub video_streams: Vec<VideoStream>,
  pub audio_streams: Vec<AudioStream>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct VideoStream {
  pub id: Option<String>,
  pub bit_rate: Option<i32>,
  pub codec: String,
  pub fps: f32,
  pub height: i32,
  pub width: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct AudioStream {
  pub id: Option<String>,
  pub bit_rate: Option<i32>,
  pub codec: String,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct VideoStateProgress {
  pub file_name: String,
  pub value: f64,
  pub done: bool,
}
