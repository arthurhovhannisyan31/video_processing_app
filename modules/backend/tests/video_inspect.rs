mod common;
use common::utils;

/// Uploads run as a guest and as a signed-in user. Each case checks the response together with the
/// job, file and log rows and the stored objects.
#[cfg(test)]
mod test_video_inspect_api {
  use std::fs;
  use std::sync::Arc;

  use axum::http::StatusCode;
  use axum_test::multipart::{MultipartForm, Part};
  use axum_test::{TestResponse, TestServer};
  use serde_json::json;
  use sqlx::PgPool;
  use uuid::Uuid;
  use video_processing_server::core::app_config::AppConfig;
  use video_processing_server::core::error::{ErrorBody, STORAGE_FULL_MESSAGE, ServerError};
  use video_processing_server::core::storage::{FileStorage, ObjectFileStorage, StorageError};
  use video_processing_server::features::files::model::{FileId, FileKind, NewStoredFile};
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::jobs::model::{JobId, Owner};
  use video_processing_server::features::jobs::repository::PostgresJobRepository;
  use video_processing_server::features::video::inspect::dto::VideoInspectionResponse;
  use video_processing_server::router::routes;

  use crate::common::repositories::{FIRST_EMAIL, UNLIMITED, create_job, guest, new_file, user};
  use crate::common::storage::StubStorage;
  use crate::utils::{
    setup_guest_server, setup_guest_server_with_storage, setup_owner_servers_with_storage,
    with_base_route,
  };

  const INVALID_VIDEO: &str =
    "The file couldn't be inspected. It may be damaged or not a valid MP4 video";
  const INSPECTION_FAILED: &[&str] = &["inspection/start", "inspection/error"];
  const UPLOAD_FAILED: &[&str] = &[
    "inspection/start",
    "inspection/finish",
    "upload/start",
    "upload/error",
  ];

  #[derive(Debug)]
  struct JobRow {
    id: JobId,
    user_id: Option<Uuid>,
    guest_session_id: Option<Uuid>,
    status: String,
    file_name: Option<String>,
    error: Option<String>,
  }

  #[derive(Debug)]
  struct FileRow {
    id: FileId,
    user_id: Option<Uuid>,
    guest_session_id: Option<Uuid>,
    job_id: JobId,
    kind: String,
    name: String,
    size_bytes: i64,
    mime_type: String,
    meta: serde_json::Value,
    path: String,
    is_stored: bool,
  }

  /// All jobs, oldest first
  async fn jobs(pool: &PgPool) -> Vec<JobRow> {
    sqlx::query_as!(
      JobRow,
      r#"
        SELECT id as "id: JobId", user_id, guest_session_id, status, file_name, error
        FROM jobs ORDER BY created_at
      "#
    )
    .fetch_all(pool)
    .await
    .unwrap()
  }

  async fn files(pool: &PgPool) -> Vec<FileRow> {
    sqlx::query_as!(
      FileRow,
      r#"
        SELECT id as "id: FileId", user_id, guest_session_id, job_id as "job_id: JobId", kind,
          name, size_bytes, mime_type, meta, path, stored_at IS NOT NULL as "is_stored!"
        FROM files ORDER BY created_at
      "#
    )
    .fetch_all(pool)
    .await
    .unwrap()
  }

  /// `type/progress` of the job's logs, oldest first
  async fn logs(pool: &PgPool, job_id: JobId) -> Vec<String> {
    sqlx::query_scalar!(
      r#"SELECT type || '/' || progress as "log!" FROM job_logs WHERE job_id = $1 ORDER BY id"#,
      job_id as _
    )
    .fetch_all(pool)
    .await
    .unwrap()
  }

  async fn last_log_details(pool: &PgPool, job_id: JobId) -> Option<String> {
    sqlx::query_scalar!(
      "SELECT details FROM job_logs WHERE job_id = $1 ORDER BY id DESC LIMIT 1",
      job_id as _
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  fn media(file_name: &str) -> Vec<u8> {
    fs::read(format!("./tests/fixtures/media/{file_name}")).unwrap()
  }

  fn video_form(file_bytes: &[u8], file_name: &str) -> MultipartForm {
    let part_bytes = Part::bytes(file_bytes.to_vec())
      .file_name(file_name.to_string())
      .mime_type("video/mp4");
    MultipartForm::new().add_part("video", part_bytes)
  }

  async fn upload(server: &TestServer, form: MultipartForm) -> TestResponse {
    server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .multipart(form)
      .await
  }

  fn assert_error(response: &TestResponse, status: StatusCode, message: &str) {
    assert_eq!(response.status_code(), status);
    assert_eq!(
      response.json::<ErrorBody>(),
      ErrorBody {
        message: message.to_string()
      }
    );
  }

  /// The job belongs to the user of the fixture, or to the guest session of the response's cookie
  async fn assert_owner(pool: &PgPool, owner: &str, response: &TestResponse, job: &JobRow) {
    let expected = match owner {
      "user" => user(pool, FIRST_EMAIL).await.columns(),
      _ => {
        let session = response.cookie("session").value().to_string();
        (None, Some(Uuid::parse_str(&session).unwrap()))
      }
    };
    assert_eq!((job.user_id, job.guest_session_id), expected, "{owner}");
  }

  /// Uploads the file as each owner and checks the job, its source file, logs and stored object
  async fn assert_success_for_owners(pool: PgPool, file_name: &str) -> Result<(), ServerError> {
    let storage = Arc::new(ObjectFileStorage::in_memory());
    let bytes = media(file_name);
    let servers = setup_owner_servers_with_storage(pool.clone(), storage.clone()).await?;

    for (index, (owner, server)) in servers.iter().enumerate() {
      let response = upload(server, video_form(&bytes, file_name)).await;
      response.assert_status_ok();
      let body = response.json::<VideoInspectionResponse>();
      assert_eq!(body.original_file_name, file_name);
      assert_eq!(body.file_size_bytes as usize, bytes.len());

      let jobs = jobs(&pool).await;
      assert_eq!(jobs.len(), index + 1);
      let job = &jobs[index];
      assert_eq!(job.id, body.job_id);
      assert_eq!(job.status, "ready");
      assert_eq!(job.file_name.as_deref(), Some(file_name));
      assert_eq!(job.error, None);
      assert_owner(&pool, owner, &response, job).await;
      assert_eq!(
        logs(&pool, job.id).await,
        [
          "inspection/start",
          "inspection/finish",
          "upload/start",
          "upload/finish"
        ]
      );

      let files = files(&pool).await;
      assert_eq!(files.len(), index + 1);
      let file = &files[index];
      assert_eq!(file.id, body.file_id);
      assert_eq!(file.job_id, job.id);
      assert_eq!(
        (file.user_id, file.guest_session_id),
        (job.user_id, job.guest_session_id)
      );
      assert_eq!(file.kind, "source");
      assert_eq!(file.name, file_name);
      assert_eq!(file.size_bytes as usize, bytes.len());
      assert_eq!(file.mime_type, "video/mp4");
      assert!(file.is_stored);
      assert_eq!(file.path, format!("jobs/{}/source.mp4", job.id));
      assert_eq!(
        file.meta,
        json!({
          "duration_seconds": body.duration_seconds,
          "file_size_bytes": body.file_size_bytes,
          "video_streams": body.video_streams,
          "audio_streams": body.audio_streams,
        })
      );
      assert_eq!(storage.read(&file.path).await?.size as usize, bytes.len());
    }

    Ok(())
  }

  /// What a failed upload must answer and leave behind
  struct Failure<'a> {
    status: StatusCode,
    message: &'a str,
    /// Reason stored in the job; the same as `message` unless that one hides it
    reason: &'a str,
    file_name: Option<&'a str>,
    logs: &'a [&'a str],
  }

  impl<'a> Failure<'a> {
    fn bad_request(message: &'a str, file_name: Option<&'a str>) -> Self {
      Self {
        status: StatusCode::BAD_REQUEST,
        message,
        reason: message,
        file_name,
        logs: INSPECTION_FAILED,
      }
    }

    fn invalid_video(file_name: &'a str) -> Self {
      Self {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: "Internal server error",
        reason: INVALID_VIDEO,
        file_name: Some(file_name),
        logs: INSPECTION_FAILED,
      }
    }
  }

  async fn assert_failed_job(pool: &PgPool, job: &JobRow, expected: &Failure<'_>) {
    assert_eq!(job.status, "error");
    assert_eq!(job.error.as_deref(), Some(expected.reason));
    assert_eq!(job.file_name.as_deref(), expected.file_name);
    assert_eq!(logs(pool, job.id).await, expected.logs);
    assert_eq!(
      last_log_details(pool, job.id).await.as_deref(),
      Some(expected.reason)
    );
  }

  /// Sends the form as each owner: the job ends in `error`, with no file row and no object
  async fn assert_failure_for_owners(
    pool: PgPool,
    storage: Arc<dyn FileStorage>,
    form: impl Fn() -> MultipartForm,
    expected: Failure<'_>,
  ) -> Result<(), ServerError> {
    let servers = setup_owner_servers_with_storage(pool.clone(), storage.clone()).await?;

    for (index, (owner, server)) in servers.iter().enumerate() {
      let response = upload(server, form()).await;
      assert_error(&response, expected.status, expected.message);

      let jobs = jobs(&pool).await;
      assert_eq!(jobs.len(), index + 1);
      assert_owner(&pool, owner, &response, &jobs[index]).await;
      assert_failed_job(&pool, &jobs[index], &expected).await;
    }
    assert!(files(&pool).await.is_empty());
    assert!(storage.list(None).await?.is_empty());

    Ok(())
  }

  fn in_memory() -> Arc<dyn FileStorage> {
    Arc::new(ObjectFileStorage::in_memory())
  }

  /// Uses up `size_bytes` of the owner's space, whatever the limits are
  async fn use_space(pool: &PgPool, owner: &Owner, size_bytes: i64) {
    let job = create_job(&PostgresJobRepository::new(pool.clone()), owner).await;
    let file = NewStoredFile {
      size_bytes,
      ..new_file(job.id, FileKind::Source)
    };
    PostgresFileRepository::new(pool.clone())
      .reserve(owner, file, &UNLIMITED)
      .await
      .unwrap()
      .unwrap();
  }

  // Successful uploads

  #[sqlx::test(fixtures("create_user"))]
  async fn test_success_correct_video_file_1(pool: PgPool) -> Result<(), ServerError> {
    assert_success_for_owners(pool, "dual_audio_tracks.mp4").await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_success_correct_video_file_2(pool: PgPool) -> Result<(), ServerError> {
    assert_success_for_owners(pool, "sample_av.mp4").await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_success_correct_video_file_3(pool: PgPool) -> Result<(), ServerError> {
    assert_success_for_owners(pool, "vertical_no_audio.mp4").await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_success_correct_video_file_4(pool: PgPool) -> Result<(), ServerError> {
    assert_success_for_owners(pool, "3_4_mb.mp4").await
  }

  /// Pins current behavior: files without a video stream are accepted (test report issue #2)
  #[sqlx::test]
  async fn test_audio_only_content_as_mp4(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool).await?;
    let response = upload(
      &server,
      video_form(&media("audio_only.m4a"), "audio_only.mp4"),
    )
    .await;

    response.assert_status_ok();
    let body = response.json::<VideoInspectionResponse>();
    assert!(body.video_streams.is_empty());
    assert!(!body.audio_streams.is_empty());

    Ok(())
  }

  #[sqlx::test]
  async fn test_same_name_creates_separate_jobs(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool.clone()).await?;
    let bytes = media("sample_av.mp4");

    let mut bodies = Vec::new();
    for _ in 0..2 {
      let response = upload(&server, video_form(&bytes, "same.mp4")).await;
      response.assert_status_ok();
      bodies.push(response.json::<VideoInspectionResponse>());
    }
    assert_ne!(bodies[0].job_id, bodies[1].job_id);
    assert_ne!(bodies[0].file_id, bodies[1].file_id);

    let jobs = jobs(&pool).await;
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].guest_session_id, jobs[1].guest_session_id);
    let files = files(&pool).await;
    assert_eq!(files.len(), 2);
    assert_ne!(files[0].path, files[1].path);

    Ok(())
  }

  #[sqlx::test]
  async fn test_file_name_cant_affect_object_key(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool.clone()).await?;
    let bytes = media("sample_av.mp4");
    let long_name = format!("{}.mp4", "a".repeat(400));
    let cut_name = format!("{}.mp4", "a".repeat(251));
    let cases = [
      ("../../../etc/evil.mp4", "evil.mp4"),
      ("/absolute/evil.mp4", "evil.mp4"),
      ("..\\..\\evil.mp4", "evil.mp4"),
      ("-i %03d $(id);.mp4", "-i %03d $(id);.mp4"),
      ("видео 🎬.mp4", "видео 🎬.mp4"),
      (long_name.as_str(), cut_name.as_str()),
    ];

    for (index, (sent, shown)) in cases.into_iter().enumerate() {
      let response = upload(&server, video_form(&bytes, sent)).await;
      response.assert_status_ok();
      let body = response.json::<VideoInspectionResponse>();
      assert_eq!(body.original_file_name, shown);

      let jobs = jobs(&pool).await;
      assert_eq!(jobs[index].file_name.as_deref(), Some(shown));
      let files = files(&pool).await;
      assert_eq!(files[index].name, shown);
      assert_eq!(
        files[index].path,
        format!("jobs/{}/source.mp4", body.job_id)
      );
    }

    Ok(())
  }

  // Invalid uploads

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_unsupported_field(pool: PgPool) -> Result<(), ServerError> {
    let bytes = media("audio_only.m4a");
    let form = || {
      let part = Part::bytes(bytes.clone())
        .file_name("audio_only.m4a")
        .mime_type("audio/x-m4a");
      MultipartForm::new().add_part("audio", part)
    };
    let expected = Failure::bad_request("Data error: Field 'audio' is not supported", None);

    assert_failure_for_owners(pool, in_memory(), form, expected).await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_missing_video_field(pool: PgPool) -> Result<(), ServerError> {
    let expected = Failure::bad_request(
      "Multipart form error: Error parsing `multipart/form-data` request",
      None,
    );

    assert_failure_for_owners(pool, in_memory(), MultipartForm::new, expected).await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_unsupported_extensions(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool.clone()).await?;

    // Extension is checked before the content is read, so any bytes work here
    for (index, extension) in ["m4a", "webm", "mov", "txt"].into_iter().enumerate() {
      let file_name = format!("sample.{extension}");
      let message = format!("Data error: File extension is not supported: {extension}");
      let response = upload(&server, video_form(b"content", &file_name)).await;

      assert_error(&response, StatusCode::BAD_REQUEST, &message);
      let jobs = jobs(&pool).await;
      assert_eq!(jobs.len(), index + 1);
      let expected = Failure::bad_request(&message, Some(&file_name));
      assert_failed_job(&pool, &jobs[index], &expected).await;
    }
    assert!(files(&pool).await.is_empty());

    Ok(())
  }

  /// The name is part of the message, which must still fit the job's `error` column
  #[sqlx::test]
  async fn test_fail_very_long_name_without_extension(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool.clone()).await?;
    let response = upload(&server, video_form(b"content", &"a".repeat(3000))).await;
    response.assert_status_bad_request();

    let jobs = jobs(&pool).await;
    assert_eq!(jobs[0].status, "error");
    assert_eq!(jobs[0].error.as_ref().unwrap().len(), 1024);
    assert_eq!(jobs[0].file_name.as_ref().unwrap().len(), 255);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_empty_file(pool: PgPool) -> Result<(), ServerError> {
    let expected = Failure::bad_request("Data error: Form data is empty", Some("empty.mp4"));

    assert_failure_for_owners(pool, in_memory(), || video_form(&[], "empty.mp4"), expected).await
  }

  /// Pins current behavior: invalid media is reported as 500 (test report issue #1). The job has
  /// a reason the user can understand, without ffprobe output or local paths
  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_broken_video_file(pool: PgPool) -> Result<(), ServerError> {
    let bytes = media("broken_truncated.mp4");

    assert_failure_for_owners(
      pool,
      in_memory(),
      || video_form(&bytes, "broken_truncated.mp4"),
      Failure::invalid_video("broken_truncated.mp4"),
    )
    .await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_random_bytes_mp4(pool: PgPool) -> Result<(), ServerError> {
    let bytes: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();

    assert_failure_for_owners(
      pool,
      in_memory(),
      || video_form(&bytes, "fake.mp4"),
      Failure::invalid_video("fake.mp4"),
    )
    .await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_text_content_as_mp4(pool: PgPool) -> Result<(), ServerError> {
    assert_failure_for_owners(
      pool,
      in_memory(),
      || video_form(b"plain text notes", "notes.mp4"),
      Failure::invalid_video("notes.mp4"),
    )
    .await
  }

  // Quota

  #[sqlx::test(fixtures("create_user"))]
  async fn test_no_space_left_creates_no_job(pool: PgPool) -> Result<(), ServerError> {
    let quota = AppConfig::from_env()?.quota;
    let bytes = media("sample_av.mp4");
    let servers = setup_owner_servers_with_storage(pool.clone(), in_memory()).await?;

    for (owner, server) in &servers {
      // The first upload gives the guest a session
      let response = upload(server, video_form(&bytes, "first.mp4")).await;
      response.assert_status_ok();
      let jobs_before = jobs(&pool).await;
      let job = jobs_before.last().unwrap();
      let job_owner = Owner::from_columns(job.user_id, job.guest_session_id)?;
      let limit = match job_owner {
        Owner::User(_) => quota.user_limit,
        Owner::Guest(_) => quota.guest_limit,
      };
      use_space(&pool, &job_owner, limit - bytes.len() as i64).await;

      let response = upload(server, video_form(&bytes, "second.mp4")).await;
      assert_error(
        &response,
        StatusCode::CONFLICT,
        "You have used up your storage space. Delete some of your files and try again",
      );
      // Only the job `use_space` made was added
      assert_eq!(jobs(&pool).await.len(), jobs_before.len() + 1, "{owner}");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_full_guest_total_rejects_guests_only(pool: PgPool) -> Result<(), ServerError> {
    let quota = AppConfig::from_env()?.quota;
    use_space(&pool, &guest(), quota.guest_total_limit).await;
    let bytes = media("sample_av.mp4");

    for (owner, server) in setup_owner_servers_with_storage(pool.clone(), in_memory()).await? {
      let response = upload(&server, video_form(&bytes, "video.mp4")).await;
      if owner == "user" {
        response.assert_status_ok();
        continue;
      }
      assert_error(
        &response,
        StatusCode::CONFLICT,
        "Storage shared by all guests is full. Sign in to use your own storage space, or try \
         again later",
      );
      assert_eq!(jobs(&pool).await.len(), 1);
    }

    Ok(())
  }

  /// Some space is left, but not enough for this file
  #[sqlx::test(fixtures("create_user"))]
  async fn test_file_over_quota_fails_the_job(pool: PgPool) -> Result<(), ServerError> {
    let quota = AppConfig::from_env()?.quota;
    let storage = in_memory();
    let servers = setup_owner_servers_with_storage(pool.clone(), storage.clone()).await?;
    let (_, server) = &servers[1];
    use_space(
      &pool,
      &user(&pool, FIRST_EMAIL).await,
      quota.user_limit - 100,
    )
    .await;

    let response = upload(server, video_form(&media("sample_av.mp4"), "video.mp4")).await;

    let message = "You have used up your storage space. Delete some of your files and try again";
    assert_error(&response, StatusCode::CONFLICT, message);
    let jobs = jobs(&pool).await;
    let expected = Failure {
      status: StatusCode::CONFLICT,
      message,
      reason: message,
      file_name: Some("video.mp4"),
      logs: UPLOAD_FAILED,
    };
    assert_failed_job(&pool, &jobs[1], &expected).await;
    assert_eq!(files(&pool).await.len(), 1);
    assert!(storage.list(None).await?.is_empty());

    Ok(())
  }

  // Storage failures

  #[sqlx::test(fixtures("create_user"))]
  async fn test_full_storage_fails_the_job(pool: PgPool) -> Result<(), ServerError> {
    let bytes = media("sample_av.mp4");
    let storage = StubStorage::new(|| async { Err(StorageError::Full("secret".to_string())) });
    let expected = Failure {
      status: StatusCode::INSUFFICIENT_STORAGE,
      message: STORAGE_FULL_MESSAGE,
      reason: STORAGE_FULL_MESSAGE,
      file_name: Some("video.mp4"),
      logs: UPLOAD_FAILED,
    };

    assert_failure_for_owners(pool, storage, || video_form(&bytes, "video.mp4"), expected).await
  }

  #[sqlx::test]
  async fn test_unavailable_storage_fails_the_job(pool: PgPool) -> Result<(), ServerError> {
    let storage =
      StubStorage::new(|| async { Err(StorageError::Unavailable("secret".to_string())) });
    let server = setup_guest_server_with_storage(pool.clone(), storage).await?;

    let response = upload(&server, video_form(&media("sample_av.mp4"), "video.mp4")).await;

    response.assert_status_service_unavailable();
    let jobs = jobs(&pool).await;
    assert_eq!(jobs[0].status, "error");
    assert_eq!(
      jobs[0].error.as_deref(),
      Some("The file couldn't be stored. Please try again later")
    );
    assert_eq!(logs(&pool, jobs[0].id).await, UPLOAD_FAILED);
    assert!(files(&pool).await.is_empty());

    Ok(())
  }

  // Deletion during the upload

  #[sqlx::test(fixtures("create_user"))]
  async fn test_job_deleted_while_storing(pool: PgPool) -> Result<(), ServerError> {
    let stub_pool = pool.clone();
    let storage = StubStorage::new(move || {
      let pool = stub_pool.clone();
      async move {
        sqlx::query_scalar!("DELETE FROM jobs RETURNING id")
          .fetch_all(&pool)
          .await
          .unwrap();
        Ok(())
      }
    });

    assert_deleted_job(pool, storage).await
  }

  /// A trigger deletes the job right after its file is confirmed, just before it becomes `ready`
  #[sqlx::test(fixtures("create_user"))]
  async fn test_job_deleted_after_storing(pool: PgPool) -> Result<(), ServerError> {
    sqlx::raw_sql(
      "CREATE FUNCTION delete_job() RETURNS trigger LANGUAGE plpgsql AS $$
       BEGIN DELETE FROM jobs WHERE id = NEW.job_id; RETURN NULL; END $$;
       CREATE TRIGGER delete_job AFTER UPDATE OF stored_at ON files
       FOR EACH ROW EXECUTE FUNCTION delete_job();",
    )
    .execute(&pool)
    .await?;

    assert_deleted_job(pool, in_memory()).await
  }

  async fn assert_deleted_job(
    pool: PgPool,
    storage: Arc<dyn FileStorage>,
  ) -> Result<(), ServerError> {
    let bytes = media("sample_av.mp4");

    for (_, server) in setup_owner_servers_with_storage(pool.clone(), storage.clone()).await? {
      let response = upload(&server, video_form(&bytes, "video.mp4")).await;
      assert_error(&response, StatusCode::NOT_FOUND, "Job not found");
      assert!(jobs(&pool).await.is_empty());
      assert!(files(&pool).await.is_empty());
      assert!(storage.list(None).await?.is_empty());
    }

    Ok(())
  }
}
