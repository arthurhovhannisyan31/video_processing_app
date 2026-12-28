//! A file storage that misbehaves during uploads and deletions
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use video_processing_server::core::storage::{
  FileStorage, ObjectFileStorage, ObjectInfo, ObjectReader, StorageError,
};

type Hook = Box<dyn Fn() -> BoxFuture<'static, Result<(), StorageError>> + Send + Sync>;

/// Storage that runs `on_put` before and `after_put` after it stores a file; an error from them
/// fails the upload
pub struct StubStorage {
  inner: Arc<dyn FileStorage>,
  on_put: Hook,
  after_put: Hook,
  is_delete_broken: bool,
}

impl StubStorage {
  #[allow(dead_code)]
  pub fn new<F, Fut>(on_put: F) -> Arc<Self>
  where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), StorageError>> + Send + 'static,
  {
    Self::over(Arc::new(ObjectFileStorage::in_memory()), on_put)
  }

  /// The same on top of `inner`, which can already contain files
  #[allow(dead_code)]
  pub fn over<F, Fut>(inner: Arc<dyn FileStorage>, on_put: F) -> Arc<Self>
  where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), StorageError>> + Send + 'static,
  {
    Arc::new(Self {
      inner,
      on_put: Box::new(move || Box::pin(on_put())),
      after_put: Box::new(|| Box::pin(async { Ok(()) })),
      is_delete_broken: false,
    })
  }

  #[allow(dead_code)]
  pub fn with_after_put<F, Fut>(inner: Arc<dyn FileStorage>, after_put: F) -> Arc<Self>
  where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), StorageError>> + Send + 'static,
  {
    Arc::new(Self {
      inner,
      on_put: Box::new(|| Box::pin(async { Ok(()) })),
      after_put: Box::new(move || Box::pin(after_put())),
      is_delete_broken: false,
    })
  }

  /// Fails every deletion
  #[allow(dead_code)]
  pub fn with_broken_delete(inner: Arc<dyn FileStorage>) -> Arc<Self> {
    Arc::new(Self {
      inner,
      on_put: Box::new(|| Box::pin(async { Ok(()) })),
      after_put: Box::new(|| Box::pin(async { Ok(()) })),
      is_delete_broken: true,
    })
  }
}

#[async_trait]
impl FileStorage for StubStorage {
  async fn put_file(&self, key: &str, path: &Path) -> Result<u64, StorageError> {
    (self.on_put)().await?;
    let size = self.inner.put_file(key, path).await?;
    (self.after_put)().await?;

    Ok(size)
  }

  async fn read(&self, key: &str) -> Result<ObjectReader, StorageError> {
    self.inner.read(key).await
  }

  async fn read_range(&self, key: &str, range: Range<u64>) -> Result<ObjectReader, StorageError> {
    self.inner.read_range(key, range).await
  }

  async fn copy_to_file(&self, key: &str, path: &Path) -> Result<u64, StorageError> {
    self.inner.copy_to_file(key, path).await
  }

  async fn delete(&self, key: &str) -> Result<(), StorageError> {
    if self.is_delete_broken {
      return Err(StorageError::Unavailable(key.to_string()));
    }
    self.inner.delete(key).await
  }

  async fn list(&self, prefix: Option<&str>) -> Result<Vec<ObjectInfo>, StorageError> {
    self.inner.list(prefix).await
  }

  async fn abort_unfinished_uploads(&self, before: DateTime<Utc>) -> Result<usize, StorageError> {
    self.inner.abort_unfinished_uploads(before).await
  }

  async fn check(&self) -> Result<(), StorageError> {
    self.inner.check().await
  }
}
