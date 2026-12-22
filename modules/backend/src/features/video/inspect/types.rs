use std::str::FromStr;

use serde::{Deserialize, Serialize};
use tracing::error;

use crate::core::error::{InputError, ServerError};
use crate::features::video::inspect::utils::get_r_frame_rate_from_string;
use crate::features::video::model::{AudioStream, MediaMetadata, VideoStream};

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct FfprobeOutput {
  pub format: Option<FfprobeFormat>,
  pub streams: Option<Vec<FfprobeStream>>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct FfprobeFormat {
  #[serde(deserialize_with = "crate::features::video::helpers::deserialize_string_to_type")]
  pub bit_rate: i64,
  #[serde(deserialize_with = "crate::features::video::helpers::deserialize_string_to_type")]
  pub duration: f64,
  pub filename: String,
  pub format_name: String,
  #[serde(deserialize_with = "crate::features::video::helpers::deserialize_string_to_type")]
  pub size: i64,
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct FfprobeStream {
  pub id: Option<String>,
  #[serde(
    default,
    deserialize_with = "crate::features::video::helpers::deserialize_string_to_option_type"
  )]
  pub bit_rate: Option<i32>,
  pub codec_type: String,
  pub codec_long_name: Option<String>,
  pub width: Option<i32>,
  pub height: Option<i32>,
  pub r_frame_rate: Option<String>,
}

#[derive(PartialEq)]
pub enum CodecType {
  Audio,
  Video,
}

impl FromStr for CodecType {
  type Err = ServerError;
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    match s {
      "audio" => Ok(CodecType::Audio),
      "video" => Ok(CodecType::Video),
      _ => Err(InputError::DataError(format!(
        "Codec type is not supported: {s}"
      )))?,
    }
  }
}

impl TryFrom<FfprobeOutput> for MediaMetadata {
  type Error = ServerError;

  fn try_from(value: FfprobeOutput) -> Result<Self, Self::Error> {
    let FfprobeOutput { format, streams } = value;

    let format = format.ok_or(InputError::MissingMediaData(
      "Missing format from ffprobe output".to_string(),
    ))?;
    let streams = streams.ok_or(InputError::MissingMediaData(
      "Missing format from ffprobe output".to_string(),
    ))?;

    let mut media_metadata = Self {
      duration_seconds: format.duration,
      file_size_bytes: format.size,
      video_streams: vec![],
      audio_streams: vec![],
    };

    for stream in streams {
      match CodecType::from_str(stream.codec_type.as_str()) {
        Ok(codec) => match codec {
          CodecType::Audio => {
            media_metadata.audio_streams.push(AudioStream {
              id: stream.id,
              bit_rate: stream.bit_rate,
              codec: stream.codec_long_name.unwrap_or_default(),
            });
          }
          CodecType::Video => media_metadata.video_streams.push(VideoStream {
            id: stream.id,
            bit_rate: stream.bit_rate,
            codec: stream.codec_long_name.unwrap_or_default(),
            width: stream.width.unwrap_or_default(),
            height: stream.height.unwrap_or_default(),
            fps: get_r_frame_rate_from_string(stream.r_frame_rate.unwrap_or_default())?,
          }),
        },
        Err(err) => {
          error!(error = %err, "Missing codec type for stream");

          continue;
        }
      }
    }

    Ok(media_metadata)
  }
}

#[derive(Debug, Default)]
pub struct ReadFileMeta {
  /// As sent by the client; never use it in paths or object keys
  pub file_name: String,
  pub local_path: String,
}
