use crate::core::error::{DomainError, InputError, STORAGE_FULL_MESSAGE, ServerError};
use crate::core::storage::StorageError;
use crate::features::video::constants::{ERROR_MESSAGE_MAX_LEN, FILE_NAME_MAX_LEN};

pub fn get_r_frame_rate_from_string(input: String) -> Result<f32, ServerError> {
  if let Some((val1, val2)) = input.split_once("/") {
    let val1 = val1.parse::<f32>().map_err(ServerError::ParseFloatError)?;
    let val2 = val2.parse::<f32>().map_err(ServerError::ParseFloatError)?;

    return Ok(val1 / val2);
  }

  Err(InputError::DataError(
    "Failed to parse r_frame_rate from string".to_string(),
  ))?
}

/// The client's file name as it is stored and shown: no directories or control characters, at most
/// `FILE_NAME_MAX_LEN` characters with the extension kept
pub fn get_display_file_name(original: &str) -> String {
  let base = original.rsplit(['/', '\\']).next().unwrap_or(original);
  let name = without_control_chars(base);
  if name.chars().count() <= FILE_NAME_MAX_LEN {
    return name;
  }

  match name.rsplit_once('.') {
    Some((stem, extension)) if extension.chars().count() + 1 < FILE_NAME_MAX_LEN => {
      let stem_len = FILE_NAME_MAX_LEN - extension.chars().count() - 1;
      format!("{}.{extension}", truncate(stem, stem_len))
    }
    _ => truncate(&name, FILE_NAME_MAX_LEN),
  }
}

/// Why an upload failed, safe to show to the user: no `ffprobe` output, local paths or object keys.
/// Fits the columns it is stored in
pub fn get_failure_message(err: &ServerError) -> String {
  let message = match err {
    ServerError::InputError(err) => err.to_string(),
    ServerError::Domain(
      err @ (DomainError::OwnerQuotaExceeded | DomainError::GuestQuotaExceeded),
    ) => err.to_string(),
    ServerError::Processing(_) => {
      "The file couldn't be inspected. It may be damaged or not a valid MP4 video".to_string()
    }
    ServerError::Storage(StorageError::Full(_)) => STORAGE_FULL_MESSAGE.to_string(),
    ServerError::Storage(_) => "The file couldn't be stored. Please try again later".to_string(),
    _ => "Something went wrong on our side. Please try again later".to_string(),
  };

  truncate(&without_control_chars(&message), ERROR_MESSAGE_MAX_LEN)
}

fn without_control_chars(value: &str) -> String {
  value.chars().filter(|c| !c.is_control()).collect()
}

fn truncate(value: &str, max_chars: usize) -> String {
  value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn display_name_keeps_ordinary_names() {
    for name in ["video.mp4", "my \"best\" clip.mp4", "видео 🎬.mp4", ".mp4"] {
      assert_eq!(get_display_file_name(name), name);
    }
  }

  #[test]
  fn display_name_drops_directories_and_control_characters() {
    assert_eq!(get_display_file_name("../../etc/video.mp4"), "video.mp4");
    assert_eq!(get_display_file_name("C:\\clips\\video.mp4"), "video.mp4");
    assert_eq!(get_display_file_name("vi\0de\r\no.mp4"), "video.mp4");
  }

  #[test]
  fn display_name_is_cut_to_the_column_limit() {
    let name = get_display_file_name(&format!("{}.mp4", "я".repeat(300)));
    assert_eq!(name.chars().count(), FILE_NAME_MAX_LEN);
    assert!(name.ends_with("я.mp4"));

    let name = get_display_file_name(&format!("a.{}", "b".repeat(300)));
    assert_eq!(name.chars().count(), FILE_NAME_MAX_LEN);
  }

  #[test]
  fn failure_message_hides_internal_details() {
    let secret = "/tmp/.tmpAbc/source.mp4";
    for err in [
      ServerError::Processing(format!("'ffprobe' error: {secret}")),
      StorageError::Full(secret.to_string()).into(),
      StorageError::Other(secret.to_string()).into(),
      DomainError::Internal(secret.to_string()).into(),
      std::io::Error::other(secret).into(),
    ] {
      let message = get_failure_message(&err);
      assert!(
        !message.is_empty() && !message.contains(secret),
        "{message}"
      );
    }
  }

  #[test]
  fn failure_message_fits_the_column() {
    let err = InputError::DataError(format!("\0{}", "я".repeat(3000))).into();
    let message = get_failure_message(&err);
    assert_eq!(message.chars().count(), ERROR_MESSAGE_MAX_LEN);
    assert!(!message.contains('\0'));
  }
}
