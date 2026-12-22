use std::path::Path;
use std::sync::Arc;

use tracing::{error, warn};

use crate::core::app_config::QuotaConfig;
use crate::core::error::{DomainError, ServerError};
use crate::core::storage::{FileStorage, StorageError};
use crate::features::files::model::{NewStoredFile, StoredFile};
use crate::features::files::repository::FileRepository;
use crate::features::jobs::model::Owner;

/// Stores files within the quotas. Uploads and workers both go through it
pub struct FileService {
  files: Arc<dyn FileRepository>,
  storage: Arc<dyn FileStorage>,
  quota: QuotaConfig,
}

impl FileService {
  pub fn new(
    files: Arc<dyn FileRepository>,
    storage: Arc<dyn FileStorage>,
    quota: QuotaConfig,
  ) -> Self {
    Self {
      files,
      storage,
      quota,
    }
  }

  /// Fails with a quota error when the owner, or all guests together, have no space left
  pub async fn check_space(&self, owner: &Owner) -> Result<(), DomainError> {
    self.files.check_space(owner, &self.quota).await
  }

  /// Reserves space for `file`, stores the local file at `source` and confirms the reservation.
  /// A failure removes the object and the reservation. `file.size_bytes` must be the size of
  /// `source`. Returns the row as it was reserved, with `stored_at` still unset.
  ///
  /// If the caller is dropped half way (client disconnect), the reservation stays until cleanup.
  pub async fn store(
    &self,
    owner: &Owner,
    file: NewStoredFile,
    source: &Path,
  ) -> Result<StoredFile, ServerError> {
    // Committed before the upload starts, so no lock or connection is held during it
    let reservation = self
      .files
      .reserve(owner, file, &self.quota)
      .await?
      .ok_or(DomainError::JobNotFound)?;

    match self.store_reserved(&reservation, source).await {
      Ok(()) => Ok(reservation),
      Err(err) => {
        if let ServerError::Storage(StorageError::Full(reason)) = &err {
          error!(job_id = %reservation.job_id, %owner, error = %reason, "Storage is full");
        }
        self.discard(&reservation).await;
        Err(err)
      }
    }
  }

  async fn store_reserved(
    &self,
    reservation: &StoredFile,
    source: &Path,
  ) -> Result<(), ServerError> {
    let size = self.storage.put_file(&reservation.path, source).await?;
    // The quota was checked against the reserved size
    if i64::try_from(size).ok() != Some(reservation.size_bytes) {
      return Err(
        DomainError::Internal(format!(
          "Stored {size} bytes, but {} were reserved",
          reservation.size_bytes
        ))
        .into(),
      );
    }
    if !self.files.mark_stored(reservation.id).await? {
      // The job was deleted during the upload, and the reservation with it
      return Err(DomainError::JobNotFound.into());
    }

    Ok(())
  }

  /// Removes a file whose job failed or was deleted. The object goes before the row, so the key
  /// stays reserved until it is free. Failures are only logged: the caller reports the original
  /// error, and cleanup removes what is left
  pub async fn discard(&self, file: &StoredFile) {
    if let Err(err) = self.storage.delete(&file.path).await {
      warn!(file_id = %file.id, error = %err, "Failed to delete discarded object");
    }
    if let Err(err) = self.files.delete(file.id).await {
      warn!(file_id = %file.id, error = %err, "Failed to release reservation");
    }
  }
}
