//! File storage behind one interface. The rest of the code doesn't know about S3.
//!
//! `ObjectFileStorage` runs on `object_store`: S3 (Garage) at runtime, in memory in tests. Files are
//! streamed in both directions, so memory use per transfer is bounded by the multipart chunk size,
//! not by the file size. Keys are opaque to storage; services check ownership in Postgres first.

use std::error::Error as StdError;
use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::FromRef;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::stream::{BoxStream, try_unfold};
use futures_util::{StreamExt, TryStreamExt};
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::client::HttpError;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{
  ClientOptions, GetOptions, MultipartUpload, ObjectStore, ObjectStoreExt, PutPayload, PutResult,
  RetryConfig, RetryError, UploadPart, WriteMultipart,
};
use thiserror::Error;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::time::timeout;
use tokio_util::io::ReaderStream;
use tracing::warn;

use crate::core::app_config::StorageConfig;
use crate::core::app_state::AppState;
use crate::core::error::{ServerError, StartupError};
use crate::core::multipart_uploads::MultipartUploads;

/// Local dev Garage (S3 API port), used when the variables are unset
pub const STORAGE_DEV_ENDPOINT: &str = "http://localhost:3900";
pub const STORAGE_DEV_REGION: &str = "garage";
pub const STORAGE_DEV_BUCKET: &str = "videos";
/// Multipart part size. 5 MiB is the S3 minimum for every part but the last
pub const STORAGE_CHUNK_SIZE: usize = 5 * 1024 * 1024;
/// Parts uploaded at once; with the chunk size this bounds the memory of one upload
const STORAGE_UPLOAD_CONCURRENCY: usize = 2;
/// Read buffer for local files
const FILE_READ_BUFFER: usize = 64 * 1024;
/// Key used to check availability; it doesn't need to exist
const HEALTHCHECK_KEY: &str = "healthcheck/probe";
/// Shorter than the 3 s container healthcheck, so `/api/ready` answers before it gives up
const CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest request, except for reads: those last as long as the client takes to receive the file
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for storage to start a read or to send more of it. The time a client takes between
/// two chunks doesn't count, so a paused video doesn't break
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRIES: usize = 3;
const RETRY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum StorageError {
  #[error("Object not found: {0}")]
  NotFound(String),
  #[error("Storage is full: {0}")]
  Full(String),
  #[error("Storage is unavailable: {0}")]
  Unavailable(String),
  #[error("Storage error: {0}")]
  Other(String),
}

pub type ByteStream = BoxStream<'static, Result<Bytes, StorageError>>;

/// An object being read: `size` is the number of bytes `stream` yields
pub struct ObjectReader {
  pub size: u64,
  pub stream: ByteStream,
}

impl fmt::Debug for ObjectReader {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("ObjectReader")
      .field("size", &self.size)
      .finish_non_exhaustive()
  }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
  pub key: String,
  pub size: u64,
  pub last_modified: DateTime<Utc>,
}

#[async_trait]
pub trait FileStorage: Send + Sync {
  /// Stores a local file under `key` and returns its size. The object becomes readable only once
  /// the whole file is stored; a failed upload leaves nothing behind
  async fn put_file(&self, key: &str, path: &Path) -> Result<u64, StorageError>;

  async fn read(&self, key: &str) -> Result<ObjectReader, StorageError>;

  /// Reads `range` (end exclusive). A range that ends past the object is cut at its end; an empty
  /// range or one starting at or past the end is an error
  async fn read_range(&self, key: &str, range: Range<u64>) -> Result<ObjectReader, StorageError>;

  /// Copies an object to a local file and returns its size. A failed copy removes the partial file
  async fn copy_to_file(&self, key: &str, path: &Path) -> Result<u64, StorageError>;

  /// Deleting a missing key succeeds
  async fn delete(&self, key: &str) -> Result<(), StorageError>;

  /// Objects under `prefix` (whole path segments: `jobs/1` doesn't match `jobs/12`), or all objects
  async fn list(&self, prefix: Option<&str>) -> Result<Vec<ObjectInfo>, StorageError>;

  /// Aborts multipart uploads that started before `before` and never finished, for example because
  /// the server was killed. Returns their number
  async fn abort_unfinished_uploads(&self, before: DateTime<Utc>) -> Result<usize, StorageError>;

  /// Fails with `Unavailable` when storage can't be reached or doesn't answer in time
  async fn check(&self) -> Result<(), StorageError>;
}

pub struct ObjectFileStorage {
  store: Arc<dyn ObjectStore>,
  /// Same bucket without a request timeout, for reads; `get` limits the waits itself. The client's
  /// own read timeout doesn't fit, because it also runs while nobody asks for the next chunk
  reads: Arc<dyn ObjectStore>,
  /// `None` in memory, where an unfinished upload is gone once it is dropped
  uploads: Option<MultipartUploads>,
}

/// Shows only the backend and bucket, never credentials
impl fmt::Debug for ObjectFileStorage {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("ObjectFileStorage")
      .field("store", &self.store.to_string())
      .finish()
  }
}

impl ObjectFileStorage {
  pub fn s3(config: &StorageConfig) -> Result<Self, ServerError> {
    // Set here: `with_client_options` replaces what the builder's `with_allow_http` sets
    let options = ClientOptions::new()
      .with_allow_http(config.endpoint.starts_with("http://"))
      .with_connect_timeout(CONNECT_TIMEOUT);

    let limited = options.clone().with_timeout(REQUEST_TIMEOUT);
    let store = Self::s3_store(config, limited.clone())?;

    Ok(Self {
      uploads: Some(MultipartUploads::new(store.clone(), config, &limited)?),
      store: Arc::new(store),
      reads: Arc::new(Self::s3_store(config, options.with_timeout_disabled())?),
    })
  }

  fn s3_store(config: &StorageConfig, options: ClientOptions) -> Result<AmazonS3, ServerError> {
    let store = AmazonS3Builder::new()
      .with_endpoint(&config.endpoint)
      .with_region(&config.region)
      .with_bucket_name(&config.bucket)
      .with_access_key_id(&config.access_key_id)
      .with_secret_access_key(&config.secret_access_key)
      .with_client_options(options)
      .with_retry(RetryConfig {
        max_retries: MAX_RETRIES,
        retry_timeout: RETRY_TIMEOUT,
        ..RetryConfig::default()
      })
      .build()
      .map_err(|e| StartupError::VarError(format!("Invalid storage configuration: {e}")))?;

    Ok(store)
  }

  /// Used by the test setup; the binary compiles its own module tree
  #[allow(dead_code)]
  pub fn in_memory() -> Self {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());

    Self {
      reads: store.clone(),
      store,
      uploads: None,
    }
  }

  /// Streams `reader` to `key` as a multipart upload; aborts the upload on any error
  pub async fn put_reader<R>(&self, key: &str, reader: R) -> Result<u64, StorageError>
  where
    R: AsyncRead + Unpin + Send,
  {
    let location = parse_key(key)?;
    let upload = self
      .store
      .put_multipart(&location)
      .await
      .map_err(|e| map_error(key, e))?;
    let upload = QuietAbort {
      upload,
      key: key.to_string(),
    };
    let mut writer = WriteMultipart::new_with_chunk_size(Box::new(upload), STORAGE_CHUNK_SIZE);

    match write_parts(&mut writer, reader, key).await {
      Ok(size) => {
        writer.finish().await.map_err(|e| map_error(key, e))?;
        Ok(size)
      }
      Err(err) => {
        // Never fails, see `QuietAbort`
        let _ = writer.abort().await;
        Err(err)
      }
    }
  }

  async fn get(&self, key: &str, options: GetOptions) -> Result<ObjectReader, StorageError> {
    let location = parse_key(key)?;
    let result = timeout(READ_TIMEOUT, self.reads.get_opts(&location, options))
      .await
      .map_err(|_| read_timed_out())?
      .map_err(|e| map_error(key, e))?;
    let size = result.range.end - result.range.start;
    let owned_key = key.to_string();
    let stream = result
      .into_stream()
      .map_err(move |e| map_error(&owned_key, e))
      .boxed();

    Ok(ObjectReader {
      size,
      stream: limit_waits(stream, READ_TIMEOUT),
    })
  }
}

/// Fails with `Unavailable` when `stream` takes longer than `limit` for one chunk. The clock only
/// runs while a chunk is awaited
fn limit_waits(stream: ByteStream, limit: Duration) -> ByteStream {
  try_unfold(stream, move |mut stream| async move {
    let chunk = timeout(limit, stream.try_next())
      .await
      .map_err(|_| read_timed_out())??;

    Ok(chunk.map(|chunk| (chunk, stream)))
  })
  .boxed()
}

fn read_timed_out() -> StorageError {
  StorageError::Unavailable(format!("No data within {READ_TIMEOUT:?}"))
}

/// Logs a failed abort instead of returning it. `WriteMultipart::finish` aborts after an error and
/// returns the abort's error if that fails too. Garage has already aborted an upload it rejected for
/// the quota, so the 404 from the second abort would hide that storage is full
#[derive(Debug)]
struct QuietAbort {
  upload: Box<dyn MultipartUpload>,
  key: String,
}

#[async_trait]
impl MultipartUpload for QuietAbort {
  fn put_part(&mut self, data: PutPayload) -> UploadPart {
    self.upload.put_part(data)
  }

  async fn complete(&mut self) -> object_store::Result<PutResult> {
    self.upload.complete().await
  }

  async fn abort(&mut self) -> object_store::Result<()> {
    match self.upload.abort().await {
      Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
      Err(err) => warn!(key = %self.key, error = %err, "failed aborting multipart upload"),
    }

    Ok(())
  }
}

async fn write_parts<R>(
  writer: &mut WriteMultipart,
  reader: R,
  key: &str,
) -> Result<u64, StorageError>
where
  R: AsyncRead + Unpin + Send,
{
  let mut chunks = ReaderStream::with_capacity(reader, FILE_READ_BUFFER);
  let mut size = 0u64;
  while let Some(chunk) = chunks.next().await {
    let chunk = chunk.map_err(|e| StorageError::Other(format!("Failed reading source: {e}")))?;
    size += chunk.len() as u64;
    writer
      .wait_for_capacity(STORAGE_UPLOAD_CONCURRENCY)
      .await
      .map_err(|e| map_error(key, e))?;
    writer.put(chunk);
  }

  Ok(size)
}

#[async_trait]
impl FileStorage for ObjectFileStorage {
  async fn put_file(&self, key: &str, path: &Path) -> Result<u64, StorageError> {
    let file = File::open(path)
      .await
      .map_err(|e| StorageError::Other(format!("Failed opening source file: {e}")))?;

    self.put_reader(key, file).await
  }

  async fn read(&self, key: &str) -> Result<ObjectReader, StorageError> {
    self.get(key, GetOptions::default()).await
  }

  async fn read_range(&self, key: &str, range: Range<u64>) -> Result<ObjectReader, StorageError> {
    if range.start >= range.end {
      return Err(StorageError::Other(format!(
        "Invalid range {}..{}",
        range.start, range.end
      )));
    }

    self
      .get(key, GetOptions::default().with_range(Some(range)))
      .await
  }

  async fn copy_to_file(&self, key: &str, path: &Path) -> Result<u64, StorageError> {
    let reader = self.read(key).await?;
    let mut file = File::create(path)
      .await
      .map_err(|e| StorageError::Other(format!("Failed creating target file: {e}")))?;

    match write_file(&mut file, reader.stream).await {
      Ok(size) => Ok(size),
      Err(err) => {
        drop(file);
        if let Err(remove_err) = tokio::fs::remove_file(path).await {
          warn!(key, error = %remove_err, "failed removing partial file");
        }
        Err(err)
      }
    }
  }

  async fn delete(&self, key: &str) -> Result<(), StorageError> {
    let location = parse_key(key)?;
    match self.store.delete(&location).await {
      Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
      Err(err) => Err(map_error(key, err)),
    }
  }

  async fn list(&self, prefix: Option<&str>) -> Result<Vec<ObjectInfo>, StorageError> {
    let prefix = prefix.map(parse_key).transpose()?;
    let label = prefix.as_ref().map_or(String::new(), ToString::to_string);

    self
      .store
      .list(prefix.as_ref())
      .map_ok(|meta| ObjectInfo {
        key: meta.location.to_string(),
        size: meta.size,
        last_modified: meta.last_modified,
      })
      .map_err(|e| map_error(&label, e))
      .try_collect()
      .await
  }

  async fn abort_unfinished_uploads(&self, before: DateTime<Utc>) -> Result<usize, StorageError> {
    match &self.uploads {
      Some(uploads) => uploads.abort_older_than(before).await,
      None => Ok(0),
    }
  }

  async fn check(&self) -> Result<(), StorageError> {
    match timeout(CHECK_TIMEOUT, self.read(HEALTHCHECK_KEY)).await {
      Ok(Ok(_) | Err(StorageError::NotFound(_))) => Ok(()),
      Ok(Err(err)) => Err(err),
      Err(_) => Err(StorageError::Unavailable(format!(
        "No answer within {CHECK_TIMEOUT:?}"
      ))),
    }
  }
}

impl FromRef<AppState> for Arc<dyn FileStorage> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.storage.clone()
  }
}

async fn write_file(file: &mut File, mut stream: ByteStream) -> Result<u64, StorageError> {
  let mut size = 0u64;
  while let Some(chunk) = stream.next().await {
    let chunk = chunk?;
    size += chunk.len() as u64;
    file
      .write_all(&chunk)
      .await
      .map_err(|e| StorageError::Other(format!("Failed writing target file: {e}")))?;
  }
  file
    .flush()
    .await
    .map_err(|e| StorageError::Other(format!("Failed writing target file: {e}")))?;

  Ok(size)
}

pub(crate) fn parse_key(key: &str) -> Result<ObjectPath, StorageError> {
  ObjectPath::parse(key).map_err(|e| StorageError::Other(format!("Invalid key: {e}")))
}

/// Sorts an `object_store` error into the storage error kinds. Garage reports a full bucket as a 403
/// with "Bucket size quota is reached" in the body; a 507 counts as full too
pub(crate) fn map_error(key: &str, err: object_store::Error) -> StorageError {
  if let object_store::Error::NotFound { .. } = err {
    return StorageError::NotFound(key.to_string());
  }

  let message = err.to_string();
  let mut current: Option<&(dyn StdError + 'static)> = Some(&err);
  while let Some(source) = current {
    if let Some(retry) = source.downcast_ref::<RetryError>() {
      let body = retry.body().unwrap_or_default().to_ascii_lowercase();
      return match retry.status() {
        Some(status) if status.as_u16() == 507 || body.contains("quota") => {
          StorageError::Full(message)
        }
        Some(status) if status.is_server_error() || status.as_u16() == 429 => {
          StorageError::Unavailable(message)
        }
        Some(_) => StorageError::Other(message),
        None => StorageError::Unavailable(message),
      };
    }
    if source.downcast_ref::<HttpError>().is_some() {
      return StorageError::Unavailable(message);
    }
    current = source.source();
  }

  StorageError::Other(message)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn not_found_maps_to_not_found_with_key() {
    let err = object_store::Error::NotFound {
      path: "jobs/1/source.mp4".to_string(),
      source: "missing".into(),
    };

    assert!(matches!(
      map_error("jobs/1/source.mp4", err),
      StorageError::NotFound(key) if key == "jobs/1/source.mp4"
    ));
  }

  #[test]
  fn unknown_error_maps_to_other() {
    let err = object_store::Error::Generic {
      store: "S3",
      source: "boom".into(),
    };

    assert!(matches!(map_error("key", err), StorageError::Other(_)));
  }

  #[tokio::test]
  async fn only_waiting_for_storage_is_limited() {
    let limit = Duration::from_millis(200);
    let chunks = futures_util::stream::iter([Ok(Bytes::from("a")), Ok(Bytes::from("b"))]);
    let mut stream = limit_waits(chunks.chain(futures_util::stream::pending()).boxed(), limit);

    assert_eq!(stream.try_next().await.unwrap().unwrap(), "a");
    // The client pauses for longer than the limit
    tokio::time::sleep(limit * 2).await;
    assert_eq!(stream.try_next().await.unwrap().unwrap(), "b");
    // Storage sends nothing more
    assert!(matches!(
      stream.try_next().await,
      Err(StorageError::Unavailable(_))
    ));
  }

  #[test]
  fn invalid_key_is_rejected() {
    assert!(matches!(
      parse_key("jobs/../x"),
      Err(StorageError::Other(_))
    ));
    assert!(parse_key("jobs/1/source.mp4").is_ok());
  }
}
