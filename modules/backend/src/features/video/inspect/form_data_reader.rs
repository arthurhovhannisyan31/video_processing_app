use std::path::Path;

use axum::extract::Multipart;

use crate::core::error::{InputError, ServerError};
use crate::features::video::constants::{SOURCE_FILE_NAME, UPLOAD_FIELD_NAME};
use crate::features::video::helpers::{read_form_data_meta, read_form_data_to_file};
use crate::features::video::inspect::types::ReadFileMeta;

/// Saves the uploaded video to `temp_dir`. `file_name` is set as soon as the client's name is known,
/// so a failed upload can still be shown with it
pub async fn read(
  mut media_data: Multipart,
  temp_dir: &Path,
  file_name: &mut Option<String>,
) -> Result<ReadFileMeta, ServerError> {
  let mut meta = ReadFileMeta::default();

  // Only the first field is read, the upload has no others
  if let Some(mut field) = media_data
    .next_field()
    .await
    .map_err(InputError::Multipart)?
  {
    let field_name = field
      .name()
      .ok_or(InputError::DataError("Missing field name".to_string()))?;
    if field_name != UPLOAD_FIELD_NAME {
      Err(InputError::DataError(format!(
        "Field '{field_name}' is not supported"
      )))?;
    }

    *file_name = field.file_name().map(str::to_string);
    let mut form_data_meta = read_form_data_meta(&mut field).await?;
    // A fixed local name, so that a long or malicious one can't break anything
    form_data_meta.safe_file_name = SOURCE_FILE_NAME.to_string();

    meta.local_path = read_form_data_to_file(&mut field, &form_data_meta, temp_dir).await?;
    meta.file_name = form_data_meta.original_file_name;
  }

  if meta.file_name.is_empty() {
    Err(InputError::DataError("Missing 'video' field".to_string()))?;
  }

  Ok(meta)
}
