mod common;

#[cfg(test)]
mod test_file_storage {
  use std::io;
  use std::path::PathBuf;
  use std::pin::Pin;
  use std::sync::Arc;
  use std::task::{Context, Poll};

  use axum::Router;
  use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
  use axum::response::IntoResponse;
  use axum::routing::any;
  use chrono::{Duration, Utc};
  use futures_util::TryStreamExt;
  use parking_lot::Mutex;
  use tempfile::TempDir;
  use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
  use tokio::net::TcpListener;
  use video_processing_server::core::app_config::StorageConfig;
  use video_processing_server::core::error::{ApplicationError, ServerError};
  use video_processing_server::core::storage::{
    FileStorage, ObjectFileStorage, ObjectReader, STORAGE_CHUNK_SIZE, StorageError,
  };

  const KEY: &str = "jobs/1/source.mp4";
  const ACCESS_KEY_ID: &str = "GK-test-access-key-id";
  const SECRET_ACCESS_KEY: &str = "test-secret-access-key";

  fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/media/1_5_mb.mp4")
  }

  async fn fixture_bytes() -> Vec<u8> {
    tokio::fs::read(fixture()).await.unwrap()
  }

  async fn collect(reader: ObjectReader) -> Vec<u8> {
    let chunks: Vec<_> = reader.stream.try_collect().await.unwrap();
    chunks.concat()
  }

  async fn stored() -> (ObjectFileStorage, Vec<u8>) {
    let storage = ObjectFileStorage::in_memory();
    let size = storage.put_file(KEY, &fixture()).await.unwrap();
    let bytes = fixture_bytes().await;
    assert_eq!(size, bytes.len() as u64);

    (storage, bytes)
  }

  fn s3_config(endpoint: &str) -> StorageConfig {
    StorageConfig {
      endpoint: endpoint.to_string(),
      region: "garage".to_string(),
      bucket: "videos".to_string(),
      access_key_id: ACCESS_KEY_ID.to_string(),
      secret_access_key: SECRET_ACCESS_KEY.to_string(),
    }
  }

  /// Serves `router` on a free local port and returns its URL
  async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });

    url
  }

  /// Answers like Garage with a full bucket: parts are accepted, completing is refused with a 403,
  /// and the upload is gone by the time the client aborts it
  async fn full_garage(method: Method) -> impl IntoResponse {
    match method {
      Method::PUT => (StatusCode::OK, [(header::ETAG, "\"part\"")], String::new()),
      Method::DELETE => (
        StatusCode::NOT_FOUND,
        [(header::ETAG, "")],
        "<Error><Code>NoSuchUpload</Code></Error>".to_string(),
      ),
      _ => unreachable!("unexpected {method}"),
    }
  }

  async fn full_garage_post(uri: axum::http::Uri) -> impl IntoResponse {
    if uri.query().is_some_and(|q| q.contains("uploadId=")) {
      (
        StatusCode::FORBIDDEN,
        "<Error><Code>AccessDenied</Code><Message>Forbidden: Bucket size quota is reached, \
         maximum total size of objects for this bucket: 1.</Message></Error>",
      )
    } else {
      (
        StatusCode::OK,
        "<InitiateMultipartUploadResult><Bucket>videos</Bucket><Key>k</Key>\
         <UploadId>upload</UploadId></InitiateMultipartUploadResult>",
      )
    }
  }

  fn assert_no_credentials(text: &str) {
    assert!(
      !text.contains(ACCESS_KEY_ID),
      "access key id leaked: {text}"
    );
    assert!(!text.contains(SECRET_ACCESS_KEY), "secret leaked: {text}");
  }

  /// Yields nothing and fails, standing in for a source that breaks mid-upload
  struct FailingReader;

  impl AsyncRead for FailingReader {
    fn poll_read(
      self: Pin<&mut Self>,
      _cx: &mut Context<'_>,
      _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
      Poll::Ready(Err(io::Error::other("source broke")))
    }
  }

  #[tokio::test]
  async fn test_stored_file_reads_back_in_full() {
    let (storage, bytes) = stored().await;

    let reader = storage.read(KEY).await.unwrap();
    assert_eq!(reader.size, bytes.len() as u64);
    assert_eq!(collect(reader).await, bytes);
  }

  #[tokio::test]
  async fn test_stored_file_reads_back_by_range() {
    let (storage, bytes) = stored().await;
    let len = bytes.len() as u64;

    for range in [0..1, 0..1024, 1000..200_000, len - 10..len] {
      let reader = storage.read_range(KEY, range.clone()).await.unwrap();
      let expected = &bytes[range.start as usize..range.end as usize];
      assert_eq!(reader.size, expected.len() as u64);
      assert_eq!(collect(reader).await, expected);
    }

    // A range ending past the object is cut at its end
    let reader = storage.read_range(KEY, len - 5..len + 100).await.unwrap();
    assert_eq!(reader.size, 5);
    assert_eq!(collect(reader).await, &bytes[bytes.len() - 5..]);
  }

  #[tokio::test]
  async fn test_invalid_range_is_an_error() {
    let (storage, _) = stored().await;

    assert!(matches!(
      storage.read_range(KEY, 10..10).await,
      Err(StorageError::Other(_))
    ));
    assert!(
      storage
        .read_range(KEY, 1u64 << 40..(1u64 << 40) + 1)
        .await
        .is_err()
    );
  }

  #[tokio::test]
  async fn test_file_larger_than_one_part_round_trips() {
    let storage = ObjectFileStorage::in_memory();
    let bytes: Vec<u8> = (0..STORAGE_CHUNK_SIZE * 2 + 123)
      .map(|i| (i % 251) as u8)
      .collect();

    let size = storage.put_reader(KEY, bytes.as_slice()).await.unwrap();
    assert_eq!(size, bytes.len() as u64);
    assert_eq!(collect(storage.read(KEY).await.unwrap()).await, bytes);

    let start = STORAGE_CHUNK_SIZE as u64 - 10;
    let reader = storage.read_range(KEY, start..start + 20).await.unwrap();
    assert_eq!(
      collect(reader).await,
      &bytes[start as usize..start as usize + 20]
    );
  }

  #[tokio::test]
  async fn test_copy_to_file_matches_stored_file() {
    let (storage, bytes) = stored().await;
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("copy.mp4");

    let size = storage.copy_to_file(KEY, &target).await.unwrap();
    assert_eq!(size, bytes.len() as u64);
    assert_eq!(tokio::fs::read(&target).await.unwrap(), bytes);
  }

  #[tokio::test]
  async fn test_missing_key_returns_not_found() {
    let storage = ObjectFileStorage::in_memory();
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("copy.mp4");

    assert!(matches!(
      storage.read(KEY).await,
      Err(StorageError::NotFound(key)) if key == KEY
    ));
    assert!(matches!(
      storage.read_range(KEY, 0..10).await,
      Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
      storage.copy_to_file(KEY, &target).await,
      Err(StorageError::NotFound(_))
    ));
    assert!(!target.exists());
  }

  #[tokio::test]
  async fn test_delete() {
    let (storage, _) = stored().await;

    storage.delete(KEY).await.unwrap();
    assert!(matches!(
      storage.read(KEY).await,
      Err(StorageError::NotFound(_))
    ));

    // Deleting a missing key succeeds
    storage.delete(KEY).await.unwrap();
    storage.delete("jobs/never/existed.mp4").await.unwrap();
  }

  #[tokio::test]
  async fn test_failed_upload_leaves_no_readable_object() {
    let storage = ObjectFileStorage::in_memory();

    // Fails after more than one part, so a part was already sent
    let data = vec![7u8; STORAGE_CHUNK_SIZE + 1024];
    let source = data.as_slice().chain(FailingReader);
    assert!(matches!(
      storage.put_reader(KEY, source).await,
      Err(StorageError::Other(_))
    ));
    assert!(matches!(
      storage.read(KEY).await,
      Err(StorageError::NotFound(_))
    ));

    // Fails before anything was read
    assert!(storage.put_reader(KEY, FailingReader).await.is_err());
    assert!(matches!(
      storage.read(KEY).await,
      Err(StorageError::NotFound(_))
    ));

    // Missing source file
    let dir = TempDir::new().unwrap();
    assert!(
      storage
        .put_file(KEY, &dir.path().join("missing.mp4"))
        .await
        .is_err()
    );

    assert!(storage.list(None).await.unwrap().is_empty());
  }

  #[tokio::test]
  async fn test_failed_overwrite_keeps_previous_object() {
    let (storage, bytes) = stored().await;

    assert!(storage.put_reader(KEY, FailingReader).await.is_err());
    assert_eq!(collect(storage.read(KEY).await.unwrap()).await, bytes);
  }

  #[tokio::test]
  async fn test_list_with_last_modified() {
    let storage = ObjectFileStorage::in_memory();
    let before = Utc::now() - Duration::seconds(1);
    for key in [
      "jobs/1/source.mp4",
      "jobs/1/output.mkv",
      "jobs/12/source.mp4",
    ] {
      storage.put_file(key, &fixture()).await.unwrap();
    }
    let size = fixture_bytes().await.len() as u64;

    let mut listed = storage.list(Some("jobs/1")).await.unwrap();
    listed.sort_by(|a, b| a.key.cmp(&b.key));
    let keys: Vec<_> = listed.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["jobs/1/output.mkv", "jobs/1/source.mp4"]);
    for object in &listed {
      assert_eq!(object.size, size);
      assert!(object.last_modified >= before && object.last_modified <= Utc::now());
    }

    assert_eq!(storage.list(None).await.unwrap().len(), 3);
    assert!(storage.list(Some("jobs/2")).await.unwrap().is_empty());
  }

  #[tokio::test]
  async fn test_invalid_key_is_rejected() {
    let storage = ObjectFileStorage::in_memory();

    assert!(matches!(
      storage.put_file("jobs/../escape", &fixture()).await,
      Err(StorageError::Other(_))
    ));
  }

  #[tokio::test]
  async fn test_in_memory_storage_is_available() {
    ObjectFileStorage::in_memory().check().await.unwrap();
  }

  #[tokio::test]
  async fn test_unreachable_storage_is_unavailable_without_credentials_in_errors() {
    // Nothing listens on port 9 locally, so the connection is refused
    let storage = ObjectFileStorage::s3(&s3_config("http://127.0.0.1:9")).unwrap();

    let err = storage.check().await.unwrap_err();
    assert!(matches!(err, StorageError::Unavailable(_)), "{err:?}");
    assert_no_credentials(&err.to_string());
    assert_no_credentials(&format!("{err:?}"));
  }

  #[tokio::test]
  async fn test_full_bucket_is_reported_as_full() {
    let url = serve(Router::new().fallback(any(full_garage).post(full_garage_post))).await;
    let storage = ObjectFileStorage::s3(&s3_config(&url)).unwrap();

    let err = storage.put_file(KEY, &fixture()).await.unwrap_err();
    assert!(matches!(err, StorageError::Full(_)), "{err:?}");
    assert_no_credentials(&err.to_string());
  }

  #[tokio::test]
  async fn test_storage_that_never_answers_is_unavailable() {
    let url = serve(Router::new().fallback(std::future::pending::<StatusCode>)).await;
    let storage = ObjectFileStorage::s3(&s3_config(&url)).unwrap();

    // Less than the 3 s timeout of the container healthcheck
    let result = tokio::time::timeout(std::time::Duration::from_millis(2900), storage.check())
      .await
      .expect("check answers in time");
    assert!(
      matches!(result, Err(StorageError::Unavailable(_))),
      "{result:?}"
    );
  }

  #[test]
  fn test_credentials_never_in_debug_output() {
    let config = s3_config("http://127.0.0.1:9");
    let debug = format!("{config:?} {config:#?}");
    assert_no_credentials(&debug);
    assert!(debug.contains("[redacted]"));

    let storage = ObjectFileStorage::s3(&config).unwrap();
    assert_no_credentials(&format!("{storage:?}"));
  }

  #[test]
  fn test_storage_errors_map_to_responses() {
    let status = |err: StorageError| {
      ApplicationError::from(ServerError::from(err))
        .into_response()
        .status()
    };

    assert_eq!(
      status(StorageError::NotFound(KEY.into())),
      StatusCode::NOT_FOUND
    );
    assert_eq!(
      status(StorageError::Full("quota".into())),
      StatusCode::INSUFFICIENT_STORAGE
    );
    assert_eq!(
      status(StorageError::Unavailable("down".into())),
      StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
      status(StorageError::Other("boom".into())),
      StatusCode::INTERNAL_SERVER_ERROR
    );

    // The key never reaches the client
    match ApplicationError::from(ServerError::from(StorageError::NotFound(KEY.into()))) {
      ApplicationError::NotFound(message) => assert!(!message.contains(KEY)),
      other => panic!("unexpected {other:?}"),
    }
  }

  /// Garage with unfinished uploads, given as (id, age in minutes). It lists `page_size` at a time
  async fn garage_with_uploads(uploads: Vec<(&'static str, i64)>, page_size: usize) -> String {
    let uploads = Arc::new(Mutex::new(uploads));
    let handler = move |method: Method, uri: Uri, headers: HeaderMap| {
      let uploads = uploads.clone();
      async move {
        assert!(headers.contains_key(header::AUTHORIZATION));
        let mut uploads = uploads.lock();
        let query = uri.query().unwrap_or_default();
        if method == Method::DELETE {
          let id = query.strip_prefix("uploadId=").unwrap();
          // Finished between the listing and the abort
          if id == "finished" {
            return (StatusCode::NOT_FOUND, String::new());
          }
          uploads.retain(|(upload, _)| *upload != id);
          return (StatusCode::NO_CONTENT, String::new());
        }

        assert_eq!((uri.path(), query), ("/videos", "uploads="));
        let listed: String = uploads
          .iter()
          .take(page_size)
          .map(|(id, age)| {
            let initiated = (Utc::now() - Duration::minutes(*age)).to_rfc3339();
            format!(
              "<Upload><Key>{KEY}</Key><UploadId>{id}</UploadId><Initiated>{initiated}</Initiated>\
               <StorageClass>STANDARD</StorageClass></Upload>"
            )
          })
          .collect();
        let is_truncated = uploads.len() > page_size;
        let body = format!(
          "<ListMultipartUploadsResult><Bucket>videos</Bucket>\
           <IsTruncated>{is_truncated}</IsTruncated>{listed}</ListMultipartUploadsResult>"
        );

        (StatusCode::OK, body)
      }
    };

    serve(Router::new().fallback(any(handler))).await
  }

  #[tokio::test]
  async fn test_abort_unfinished_uploads() {
    let uploads = vec![
      ("a", 61),
      ("young", 59),
      ("b", 600),
      ("finished", 61),
      ("c", 61),
    ];
    let url = garage_with_uploads(uploads, 3).await;
    let storage = ObjectFileStorage::s3(&s3_config(&url)).unwrap();
    let hour_ago = Utc::now() - Duration::hours(1);

    assert_eq!(storage.abort_unfinished_uploads(hour_ago).await.unwrap(), 3);
    assert_eq!(storage.abort_unfinished_uploads(hour_ago).await.unwrap(), 0);
  }

  #[tokio::test]
  async fn test_abort_unfinished_uploads_reports_errors() {
    // Nothing listens on port 9 locally, so the connection is refused
    let storage = ObjectFileStorage::s3(&s3_config("http://127.0.0.1:9")).unwrap();
    let err = storage
      .abort_unfinished_uploads(Utc::now())
      .await
      .unwrap_err();
    assert!(matches!(err, StorageError::Unavailable(_)), "{err:?}");
    assert_no_credentials(&format!("{err:?}"));

    for (status, is_unavailable) in [
      (StatusCode::SERVICE_UNAVAILABLE, true),
      (StatusCode::FORBIDDEN, false),
    ] {
      let url = serve(Router::new().fallback(any(move || async move { status }))).await;
      let storage = ObjectFileStorage::s3(&s3_config(&url)).unwrap();
      let err = storage
        .abort_unfinished_uploads(Utc::now())
        .await
        .unwrap_err();
      let matched = matches!(err, StorageError::Unavailable(_));
      assert_eq!(matched, is_unavailable, "{err:?}");
    }
  }
}
