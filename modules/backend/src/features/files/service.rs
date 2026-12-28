use std::ops::Range;
use std::path::Path;
use std::slice;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, TryStreamExt};
use tracing::{error, warn};

use crate::core::app_config::QuotaConfig;
use crate::core::error::{DomainError, ServerError};
use crate::core::storage::{FileStorage, ObjectReader, StorageError};
use crate::features::files::constants::{OBJECTS_ROOT, ORPHAN_BATCH_SIZE};
use crate::features::files::model::{FileKind, NewStoredFile, StoredFile, object_prefix};
use crate::features::files::range::ByteRange;
use crate::features::files::repository::FileRepository;
use crate::features::jobs::model::{JobId, Owner};

/// A stored file being read, in full or in part
#[derive(Debug)]
pub struct OpenedFile {
  pub name: String,
  pub mime_type: String,
  /// Size of the whole file
  pub size: u64,
  /// The part being read (end exclusive); `None` for the whole file
  pub range: Option<Range<u64>>,
  pub content: ObjectReader,
}

/// Stores files within the quotas and opens them for their owner. Uploads and workers both go
/// through it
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

  /// Copies the source of a job to `target`. Fails with `JobSourceMissing` when it isn't stored
  pub async fn copy_source(
    &self,
    owner: &Owner,
    job_id: JobId,
    target: &Path,
  ) -> Result<StoredFile, ServerError> {
    let file = self
      .files
      .find_for_jobs(owner, &[job_id])
      .await?
      .into_iter()
      .find(|file| file.kind == FileKind::Source && file.is_available())
      .ok_or(DomainError::JobSourceMissing)?;

    match self.storage.copy_to_file(&file.path, target).await {
      Ok(_) => Ok(file),
      Err(StorageError::NotFound(_)) => {
        error!(file_id = %file.id, "Object of a stored file is missing");
        Err(DomainError::JobSourceMissing.into())
      }
      Err(err) => Err(err.into()),
    }
  }

  /// Discards the output, or its reservation, of a job that isn't done
  pub async fn discard_output(&self, owner: &Owner, job_id: JobId) -> Result<(), DomainError> {
    let files = self.files.find_for_jobs(owner, &[job_id]).await?;
    for file in files.iter().filter(|file| file.kind == FileKind::Output) {
      self.discard(file).await;
    }

    Ok(())
  }

  /// Opens a file of the owner's job. A missing file, a reservation and a file of another owner all
  /// give `FileNotFound`, an expired one `FileExpired`. The content is streamed from storage
  pub async fn open(
    &self,
    owner: &Owner,
    job_id: JobId,
    kind: FileKind,
    range: Option<ByteRange>,
  ) -> Result<OpenedFile, ServerError> {
    let file = self
      .files
      .find_for_jobs(owner, &[job_id])
      .await?
      .into_iter()
      .find(|file| file.kind == kind && file.stored_at.is_some())
      .ok_or(DomainError::FileNotFound)?;
    if file.deleted_at.is_some() {
      return Err(DomainError::FileExpired.into());
    }

    let size = u64::try_from(file.size_bytes)
      .map_err(|err| DomainError::Internal(format!("Invalid size of file {}: {err}", file.id)))?;
    let range = range
      .map(|range| {
        range
          .resolve(size)
          .ok_or(DomainError::RangeNotSatisfiable { size })
      })
      .transpose()?;

    let content = match &range {
      Some(range) => self.storage.read_range(&file.path, range.clone()).await,
      None => self.storage.read(&file.path).await,
    }
    .map_err(|err| match err {
      // The row says it is stored, so this is our fault and not a 404
      StorageError::NotFound(_) => {
        DomainError::Internal(format!("Object of file {} is missing", file.id)).into()
      }
      err => ServerError::Storage(err),
    })?;

    // The response has started by the time this fails, so it can only be logged and cut short
    let stream = content
      .stream
      .inspect_err(move |err| error!(file_id = %file.id, error = %err, "Failed reading file"))
      .boxed();

    Ok(OpenedFile {
      name: file.name,
      mime_type: file.mime_type,
      size,
      range,
      content: ObjectReader {
        size: content.size,
        stream,
      },
    })
  }

  /// Deletes every object of a job whose rows are gone. Failures are only logged, cleanup removes
  /// what is left
  pub async fn delete_objects(&self, job_id: JobId) {
    let objects = match self.storage.list(Some(&object_prefix(job_id))).await {
      Ok(objects) => objects,
      Err(err) => {
        warn!(%job_id, error = %err, "Failed to list objects of a deleted job");
        return;
      }
    };
    for object in objects {
      if let Err(err) = self.storage.delete(&object.key).await {
        warn!(%job_id, error = %err, "Failed to delete object of a deleted job");
      }
    }
  }

  /// Removes reservations made before `before` whose upload never finished
  pub async fn release_stale_reservations(
    &self,
    before: DateTime<Utc>,
  ) -> Result<usize, DomainError> {
    self.files.delete_stale_reservations(before).await
  }

  /// Deletes objects stored before `before` that belong to no file, or to an expired one. Returns
  /// their number. Stops when storage is unavailable; a single object that can't be deleted is only
  /// logged
  pub async fn delete_orphaned_objects(&self, before: DateTime<Utc>) -> Result<usize, ServerError> {
    let keys: Vec<String> = self
      .storage
      .list(Some(OBJECTS_ROOT))
      .await?
      .into_iter()
      .filter(|object| object.last_modified < before)
      .map(|object| object.key)
      .collect();

    let mut deleted = 0;
    for batch in keys.chunks(ORPHAN_BATCH_SIZE) {
      for key in self.files.find_orphaned(batch).await? {
        // Asked again right before: a retried job stores its new output under the same key
        if self
          .files
          .find_orphaned(slice::from_ref(&key))
          .await?
          .is_empty()
        {
          continue;
        }
        match self.storage.delete(&key).await {
          Ok(()) => deleted += 1,
          Err(err @ StorageError::Unavailable(_)) => return Err(err.into()),
          Err(err) => warn!(error = %err, "Failed to delete orphaned object"),
        }
      }
    }

    Ok(deleted)
  }

  /// Aborts uploads to storage that started before `before` and never finished
  pub async fn abort_unfinished_uploads(
    &self,
    before: DateTime<Utc>,
  ) -> Result<usize, StorageError> {
    self.storage.abort_unfinished_uploads(before).await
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
