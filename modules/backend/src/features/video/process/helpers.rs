use crate::core::error::{DomainError, STORAGE_FULL_MESSAGE, ServerError};
use crate::core::storage::StorageError;
use crate::features::video::process::configs::codec;
use crate::features::video::process::preset::{ARGS_BUILDER_MAP, init_args_builder};
use crate::features::video::process::types::ProcessingOptions;

pub fn get_args(
  input: &str,
  options: &ProcessingOptions,
  output: &str,
  threads: usize,
) -> Result<Vec<String>, ServerError> {
  let mut args: Vec<String> = vec!["-i".to_string(), input.to_string()];

  let map = ARGS_BUILDER_MAP.get_or_init(init_args_builder);
  let Some(builder) = map.get(&options.codec) else {
    return Err(ServerError::Processing(format!(
      "Cannot find arguments builder for codec: {}",
      options.codec
    )));
  };

  let common_args = codec::common::build_args(threads);
  let codec_preset = builder(options)?;

  args.extend(common_args);
  args.extend(codec_preset);
  args.extend([output.to_string()]);

  Ok(args)
}

/// Why processing failed, safe to show to the user: no local paths, object keys or `ffmpeg` output
pub fn get_failure_message(err: &ServerError) -> String {
  match err {
    ServerError::ProcessingTimeout => {
      "Processing took too long and was stopped. Try a faster preset or a shorter video".to_string()
    }
    ServerError::Processing(_) => {
      "The video couldn't be processed. Try other options, or check that the file isn't damaged"
        .to_string()
    }
    ServerError::Domain(
      err @ (DomainError::JobSourceMissing
      | DomainError::OwnerQuotaExceeded
      | DomainError::GuestQuotaExceeded),
    ) => err.to_string(),
    ServerError::Storage(StorageError::Full(_)) => STORAGE_FULL_MESSAGE.to_string(),
    ServerError::Storage(_) => {
      "The file storage isn't available. Please try again later".to_string()
    }
    _ => "Something went wrong on our side. Please try again later".to_string(),
  }
}
