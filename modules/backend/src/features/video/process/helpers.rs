use crate::core::error::ServerError;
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
