mod common;
use common::utils;

/// Preview and download of job files. The error cases use the `create_jobs` fixture, which has rows
/// but no objects; the others store a media fixture first.
#[cfg(test)]
mod test_file_serving {
  use std::path::PathBuf;
  use std::sync::Arc;

  use axum::http::{StatusCode, header};
  use axum_test::{TestResponse, TestServer};
  use serde_json::json;
  use sqlx::PgPool;
  use video_processing_server::core::app_config::StorageConfig;
  use video_processing_server::core::error::{ErrorBody, ServerError};
  use video_processing_server::core::session::SessionId;
  use video_processing_server::core::storage::{FileStorage, ObjectFileStorage};
  use video_processing_server::features::files::model::{FileKind, NewStoredFile, object_key};
  use video_processing_server::features::files::repository::PostgresFileRepository;
  use video_processing_server::features::files::service::FileService;
  use video_processing_server::features::jobs::model::Owner;
  use video_processing_server::features::jobs::repository::PostgresJobRepository;
  use video_processing_server::router::routes;

  use crate::common::constants::MOCK_SESSION_ID;
  use crate::common::repositories::{FIRST_EMAIL, UNLIMITED, create_job, guest, user};
  use crate::utils::{
    get_authorization_token, setup_router_with_storage, setup_user_server_with_storage,
    with_base_route,
  };

  /// Jobs of the first user in the `create_jobs` fixture
  const INSPECTING_JOB: &str = "a0000000-0000-4000-8000-000000000001";
  const READY_JOB: &str = "a0000000-0000-4000-8000-000000000002";
  const EXPIRED_JOB: &str = "a0000000-0000-4000-8000-000000000007";
  const SECOND_USERS_JOB: &str = "b0000000-0000-4000-8000-000000000001";
  const GUEST_JOB: &str = "c0000000-0000-4000-8000-000000000001";

  fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
      .join("tests/fixtures/media")
      .join(name)
  }

  fn in_memory() -> Arc<dyn FileStorage> {
    Arc::new(ObjectFileStorage::in_memory())
  }

  /// Stores a media fixture as `name` in a new job of `owner`; returns the job id and the content
  async fn store(
    pool: &PgPool,
    storage: &Arc<dyn FileStorage>,
    owner: &Owner,
    files: &[(FileKind, &str, &str)],
  ) -> (String, Vec<Vec<u8>>) {
    let job = create_job(&PostgresJobRepository::new(pool.clone()), owner).await;
    let service = FileService::new(
      Arc::new(PostgresFileRepository::new(pool.clone())),
      storage.clone(),
      UNLIMITED,
    );

    let mut contents = vec![];
    for (kind, media, name) in files {
      let path = fixture(media);
      let content = std::fs::read(&path).unwrap();
      let file = NewStoredFile {
        job_id: job.id,
        kind: *kind,
        name: name.to_string(),
        size_bytes: content.len() as i64,
        mime_type: "video/mp4".to_string(),
        meta: json!({}),
        path: object_key(job.id, *kind, "mp4"),
      };
      service.store(owner, file, &path).await.unwrap();
      contents.push(content);
    }

    (job.id.to_string(), contents)
  }

  /// A signed-in client and the id and content of a stored source file
  async fn stored_source(
    pool: &PgPool,
    name: &str,
  ) -> Result<(TestServer, String, Vec<u8>), ServerError> {
    let storage = in_memory();
    let owner = user(pool, FIRST_EMAIL).await;
    let files = [(FileKind::Source, "1_5_mb.mp4", name)];
    let (job_id, mut contents) = store(pool, &storage, &owner, &files).await;
    let server = setup_user_server_with_storage(pool.clone(), storage).await?;

    Ok((server, job_id, contents.remove(0)))
  }

  fn route(job_id: &str, kind: &str) -> String {
    with_base_route(routes::VIDEO_JOBS_BY_ID_FILES)
      .replace("{id}", job_id)
      .replace("{kind}", kind)
  }

  async fn get_range(server: &TestServer, job_id: &str, range: &str) -> TestResponse {
    server
      .get(&route(job_id, "source"))
      .add_header(header::RANGE, range)
      .await
  }

  fn header_value(response: &TestResponse, name: header::HeaderName) -> String {
    response.header(name).to_str().unwrap().to_string()
  }

  fn assert_error(response: &TestResponse, status: StatusCode, message: &str, case: &str) {
    assert_eq!(response.status_code(), status, "{case}");
    assert_eq!(response.json::<ErrorBody>().message, message, "{case}");
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_full_file(pool: PgPool) -> Result<(), ServerError> {
    let (server, job_id, content) = stored_source(&pool, "video.mp4").await?;

    let response = server
      .get(&route(&job_id, "source"))
      // Video isn't compressed, even if the client accepts it
      .add_header(header::ACCEPT_ENCODING, "gzip, br, zstd")
      .await;

    assert_eq!(response.status_code(), StatusCode::OK);
    for (name, expected) in [
      (header::CONTENT_TYPE, "video/mp4"),
      (header::CONTENT_LENGTH, &content.len().to_string()),
      (header::ACCEPT_RANGES, "bytes"),
      (header::CACHE_CONTROL, "private"),
      (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
      (
        header::CONTENT_DISPOSITION,
        "inline; filename=\"video.mp4\"; filename*=UTF-8''video.mp4",
      ),
    ] {
      assert_eq!(header_value(&response, name.clone()), expected, "{name}");
    }
    assert!(response.maybe_header(header::CONTENT_ENCODING).is_none());
    assert!(response.maybe_header(header::CONTENT_RANGE).is_none());
    assert!(response.as_bytes() == &content[..], "content differs");

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_ranges(pool: PgPool) -> Result<(), ServerError> {
    let (server, job_id, content) = stored_source(&pool, "video.mp4").await?;
    let size = content.len();

    for (range, first, end) in [
      ("bytes=0-0".to_string(), 0, 1),
      ("bytes=0-1023".to_string(), 0, 1024),
      ("bytes=500000-600000".to_string(), 500_000, 600_001),
      ("bytes=500000-".to_string(), 500_000, size),
      ("bytes=0-".to_string(), 0, size),
      ("bytes=-1000".to_string(), size - 1000, size),
      (format!("bytes={}-", size - 1), size - 1, size),
      // Past the end: cut
      (
        format!("bytes={}-{}", size - 10, size + 10),
        size - 10,
        size,
      ),
      (format!("bytes=-{}", size + 1), 0, size),
    ] {
      let response = server
        .get(&route(&job_id, "source"))
        .add_header(header::RANGE, &range)
        .add_header(header::ACCEPT_ENCODING, "gzip")
        .await;

      assert_eq!(
        response.status_code(),
        StatusCode::PARTIAL_CONTENT,
        "{range}"
      );
      assert_eq!(
        header_value(&response, header::CONTENT_RANGE),
        format!("bytes {first}-{}/{size}", end - 1)
      );
      assert_eq!(
        header_value(&response, header::CONTENT_LENGTH),
        (end - first).to_string()
      );
      assert_eq!(header_value(&response, header::ACCEPT_RANGES), "bytes");
      assert!(response.maybe_header(header::CONTENT_ENCODING).is_none());
      assert!(
        response.as_bytes() == &content[first..end],
        "{range}: content differs"
      );
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_range_outside_the_file(pool: PgPool) -> Result<(), ServerError> {
    let (server, job_id, content) = stored_source(&pool, "video.mp4").await?;
    let size = content.len();

    for range in [
      format!("bytes={size}-"),
      format!("bytes={size}-{}", size + 5),
      "bytes=-0".to_string(),
    ] {
      let response = get_range(&server, &job_id, &range).await;

      let message = "The requested range is outside the file";
      assert_error(
        &response,
        StatusCode::RANGE_NOT_SATISFIABLE,
        message,
        &range,
      );
      assert_eq!(
        header_value(&response, header::CONTENT_RANGE),
        format!("bytes */{size}")
      );
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_ignored_ranges_return_the_full_file(pool: PgPool) -> Result<(), ServerError> {
    let (server, job_id, content) = stored_source(&pool, "video.mp4").await?;

    let mut responses = vec![];
    for range in ["bytes=0-1,5-6", "bytes=0-1, -5", "items=0-1", "bytes=9-5"] {
      responses.push((range, get_range(&server, &job_id, range).await));
    }
    let conditional = server
      .get(&route(&job_id, "source"))
      .add_header(header::RANGE, "bytes=0-1")
      .add_header(header::IF_RANGE, "\"unknown\"")
      .await;
    responses.push(("If-Range", conditional));

    for (case, response) in responses {
      assert_eq!(response.status_code(), StatusCode::OK, "{case}");
      assert!(response.maybe_header(header::CONTENT_RANGE).is_none());
      assert!(
        response.as_bytes() == &content[..],
        "{case}: content differs"
      );
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_download_and_file_names(pool: PgPool) -> Result<(), ServerError> {
    let name = "мой \"клип\"\r\nX-Injected: 1.mp4";
    let (server, job_id, content) = stored_source(&pool, name).await?;
    let names = "filename=\"___ ______X-Injected: 1.mp4\"; \
      filename*=UTF-8''%D0%BC%D0%BE%D0%B9%20%22%D0%BA%D0%BB%D0%B8%D0%BF%22X-Injected%3A%201.mp4";

    for (query, disposition) in [
      ("?download=true", "attachment"),
      ("?download=false", "inline"),
      ("", "inline"),
    ] {
      let response = server
        .get(&format!("{}{query}", route(&job_id, "source")))
        .await;

      assert_eq!(response.status_code(), StatusCode::OK, "{query}");
      let expected = format!("{disposition}; {names}");
      assert_eq!(
        header_value(&response, header::CONTENT_DISPOSITION),
        expected
      );
      assert!(response.maybe_header("x-injected").is_none());
      assert!(response.as_bytes() == &content[..], "{query}");
    }

    let response = server
      .get(&format!("{}?download=maybe", route(&job_id, "source")))
      .await;
    assert_eq!(response.status_code(), StatusCode::BAD_REQUEST);
    assert!(response.json::<ErrorBody>().message.contains("download"));

    Ok(())
  }

  /// Browsers can't send `Authorization` with `<video>` and downloads, only cookies
  #[sqlx::test(fixtures("create_user"))]
  async fn test_source_and_output_open_with_cookies(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let server = TestServer::new(setup_router_with_storage(pool.clone(), storage.clone()).await?);
    let token = get_authorization_token(&server).await;
    let token = token.strip_prefix("Bearer ").unwrap();
    let files = [
      (FileKind::Source, "sample_av.mp4", "video.mp4"),
      (
        FileKind::Output,
        "vertical_no_audio.mp4",
        "video_output.mp4",
      ),
    ];
    let first_user = user(&pool, FIRST_EMAIL).await;
    let same_guest = Owner::Guest(SessionId(MOCK_SESSION_ID.parse().unwrap()));

    for (owner, cookie) in [
      (first_user, format!("access_token={token}")),
      (same_guest, format!("session={MOCK_SESSION_ID}")),
    ] {
      let (job_id, contents) = store(&pool, &storage, &owner, &files).await;
      for ((kind, _, name), content) in files.iter().zip(contents) {
        let response = server
          .get(&route(&job_id, kind.as_str()))
          .add_header(header::COOKIE, &cookie)
          .await;

        assert_eq!(response.status_code(), StatusCode::OK, "{owner} {kind}");
        let disposition = header_value(&response, header::CONTENT_DISPOSITION);
        assert!(
          disposition.contains(&format!("\"{name}\"")),
          "{disposition}"
        );
        assert!(response.as_bytes() == &content[..], "{owner} {kind}");
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_missing_files(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let files = [(FileKind::Source, "sample_av.mp4", "video.mp4")];
    let (guest_job, _) = store(&pool, &storage, &guest(), &files).await;
    let server = setup_user_server_with_storage(pool, storage).await?;

    for (case, job_id, kind) in [
      ("no output", READY_JOB, "output"),
      ("reservation", INSPECTING_JOB, "source"),
      ("another user", SECOND_USERS_JOB, "source"),
      ("guest", GUEST_JOB, "source"),
      ("guest with a stored object", &guest_job, "source"),
      ("unknown job", MOCK_SESSION_ID, "source"),
      ("not a UUID", "1", "source"),
      ("unknown kind", READY_JOB, "preview"),
    ] {
      let response = server.get(&route(job_id, kind)).await;
      assert_error(&response, StatusCode::NOT_FOUND, "File not found", case);
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_expired_file_is_gone(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server_with_storage(pool, in_memory()).await?;

    // Also with a range that is outside the file
    for range in ["bytes=0-", "bytes=5000-"] {
      let response = get_range(&server, EXPIRED_JOB, range).await;
      let message = "The file has expired and was deleted";
      assert_error(&response, StatusCode::GONE, message, range);
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_missing_object_is_an_internal_error(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server_with_storage(pool, in_memory()).await?;

    for response in [
      server.get(&route(READY_JOB, "source")).await,
      get_range(&server, READY_JOB, "bytes=0-9").await,
    ] {
      let status = StatusCode::INTERNAL_SERVER_ERROR;
      assert_error(&response, status, "Internal server error", "missing object");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_unreachable_storage(pool: PgPool) -> Result<(), ServerError> {
    let storage = ObjectFileStorage::s3(&StorageConfig {
      // Nothing listens on port 1
      endpoint: "http://127.0.0.1:1".to_string(),
      region: "garage".to_string(),
      bucket: "videos".to_string(),
      access_key_id: "id".to_string(),
      secret_access_key: "secret".to_string(),
    })?;
    let server = setup_user_server_with_storage(pool, Arc::new(storage)).await?;

    let response = server.get(&route(READY_JOB, "source")).await;
    assert_eq!(response.status_code(), StatusCode::SERVICE_UNAVAILABLE);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_invalid_token_is_unauthorized(pool: PgPool) -> Result<(), ServerError> {
    let server = TestServer::new(setup_router_with_storage(pool, in_memory()).await?);

    let response = server
      .get(&route(READY_JOB, "source"))
      .add_header(header::AUTHORIZATION, "Bearer invalid")
      .await;
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);

    Ok(())
  }
}
