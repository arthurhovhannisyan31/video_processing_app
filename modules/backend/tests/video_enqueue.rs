mod common;
use common::utils;

/// Which jobs `POST /video/jobs` queues, for whom, and how many at once. The `create_jobs` fixture
/// has two users, two guests and jobs in every status.
#[cfg(test)]
mod test_video_enqueue_api {
  use std::sync::Arc;
  use std::time::Duration;

  use axum::http::{StatusCode, header};
  use axum_test::multipart::{MultipartForm, Part};
  use axum_test::{TestResponse, TestServer};
  use serde_json::Value;
  use sqlx::PgPool;
  use tokio::time::timeout;
  use uuid::Uuid;
  use video_processing_server::core::error::{ErrorBody, ServerError};
  use video_processing_server::core::storage::ObjectFileStorage;
  use video_processing_server::features::files::model::FileId;
  use video_processing_server::features::files::repository::PostgresFileRepository;
  use video_processing_server::features::files::service::FileService;
  use video_processing_server::features::jobs::repository::PostgresJobRepository;
  use video_processing_server::features::jobs::service::JobService;
  use video_processing_server::features::video::connections::WsConnections;
  use video_processing_server::router::routes;

  use crate::common::repositories::{FIRST_EMAIL, UNLIMITED, user};
  use crate::utils::{
    processing_payload, setup_owner_servers, setup_router, setup_user_server, with_base_route,
  };

  const FIRST_GUEST: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
  const SECOND_GUEST: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
  const NOT_FOUND: &str = "File not found";
  const ALREADY_QUEUED: &str = "The video is already queued or being processed";

  /// Id of a job in the fixture: `a` and `b` for the users, `c` and `d` for the guests
  fn job_id(owner: char, number: u8) -> Uuid {
    format!("{owner}0000000-0000-4000-8000-{number:012}")
      .parse()
      .unwrap()
  }

  async fn file_id(pool: &PgPool, job_id: Uuid, kind: &str) -> Uuid {
    sqlx::query_scalar!(
      "SELECT id FROM files WHERE job_id = $1 AND kind = $2",
      job_id,
      kind
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  async fn set_status(pool: &PgPool, job_id: Uuid, status: &str) {
    sqlx::query_scalar!(
      "UPDATE jobs SET status = $1, error = NULL WHERE id = $2 RETURNING id",
      status,
      job_id
    )
    .fetch_one(pool)
    .await
    .unwrap();
  }

  /// The whole row, to notice any change
  async fn job_row(pool: &PgPool, job_id: Uuid) -> Value {
    sqlx::query_scalar!(
      r#"SELECT to_jsonb(jobs) as "job!" FROM jobs WHERE id = $1"#,
      job_id
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  /// A guest with another ready job, so that it has two
  async fn add_guest_job(pool: &PgPool) -> Uuid {
    let job_id = job_id('c', 3);
    sqlx::query_scalar!(
      "INSERT INTO jobs (id, guest_session_id, status) VALUES ($1, $2::TEXT::UUID, 'ready') \
       RETURNING id",
      job_id,
      FIRST_GUEST
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query_scalar!(
      "INSERT INTO files (guest_session_id, job_id, kind, name, size_bytes, mime_type, path, \
       stored_at) \
       VALUES ($1::TEXT::UUID, $2, 'source', 'third.mp4', 1000, 'video/mp4', 'third', NOW()) \
       RETURNING id",
      FIRST_GUEST,
      job_id
    )
    .fetch_one(pool)
    .await
    .unwrap();

    job_id
  }

  async fn guest_server(pool: &PgPool, session_id: &str) -> Result<TestServer, ServerError> {
    let mut server = TestServer::new(setup_router(pool.clone()).await?);
    server.add_header(header::COOKIE, format!("session={session_id}"));
    server.add_header(header::ORIGIN, crate::utils::allowed_origin());

    Ok(server)
  }

  async fn enqueue(server: &TestServer, file_id: Uuid) -> TestResponse {
    server
      .post(&with_base_route(routes::VIDEO_JOBS))
      .json(&processing_payload(&file_id.to_string()))
      .await
  }

  fn assert_error(response: &TestResponse, status: StatusCode, message: &str) {
    assert_eq!(response.status_code(), status, "{message}");
    assert_eq!(response.json::<ErrorBody>().message, message);
  }

  /// One response is 202 and the other 409 with `message`
  fn assert_one_accepted(responses: [TestResponse; 2], message: &str) {
    let [first, second] = &responses;
    let (accepted, rejected) = if first.status_code() == StatusCode::ACCEPTED {
      (first, second)
    } else {
      (second, first)
    };
    assert_eq!(accepted.status_code(), StatusCode::ACCEPTED);
    assert_error(rejected, StatusCode::CONFLICT, message);
  }

  // Statuses

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_ready_job_is_queued(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let id = job_id('a', 2);
    let source = file_id(&pool, id, "source").await;

    let response = enqueue(&server, source).await;
    assert_eq!(response.status_code(), StatusCode::ACCEPTED);
    let job = response.json::<Value>();
    assert_eq!(job["id"], id.to_string());
    assert_eq!(job["status"], "queued");
    assert_eq!(job["source"]["id"], source.to_string());
    assert_eq!(job["options"]["codec"], "libx264");
    assert!(job["queued_at"].is_string());
    assert!(!response.text().contains("jobs/"));

    // The response is the same job that the details route returns
    let details = server
      .get(&with_base_route(routes::VIDEO_JOBS_BY_ID).replace("{id}", &id.to_string()))
      .await;
    assert_eq!(details.json::<Value>(), job);

    let row = job_row(&pool, id).await;
    assert_eq!(row["status"], "queued");
    assert_eq!(row["updated_at"], row["queued_at"]);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_failed_job_is_queued_again_and_reset(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let id = job_id('a', 5);
    sqlx::query_scalar!(
      "UPDATE jobs SET status = 'error', error = 'Processing failed', attempts = 3 WHERE id = $1 \
       RETURNING id",
      id
    )
    .fetch_one(&pool)
    .await?;
    let before = job_row(&pool, id).await;

    let response = enqueue(&server, file_id(&pool, id, "source").await).await;
    assert_eq!(response.status_code(), StatusCode::ACCEPTED);

    let row = job_row(&pool, id).await;
    assert_eq!(row["status"], "queued");
    assert_eq!(row["attempts"], 0);
    for field in ["error", "started_at", "finished_at"] {
      assert_eq!(row[field], Value::Null, "{field}");
    }
    assert_ne!(row["queued_at"], before["queued_at"]);
    assert_eq!(row["options"]["quality"], "23");

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_other_statuses(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let conflict = StatusCode::CONFLICT;
    let cases = [
      (
        1,
        conflict,
        "The video is still being uploaded. Try again once it is ready",
      ),
      (3, conflict, ALREADY_QUEUED),
      (4, conflict, ALREADY_QUEUED),
      (
        5,
        conflict,
        "The video has already been processed. Upload it again to use other options",
      ),
      (7, StatusCode::GONE, "The file has expired and was deleted"),
    ];

    for (number, status, message) in cases {
      let id = job_id('a', number);
      let before = job_row(&pool, id).await;
      let response = enqueue(&server, file_id(&pool, id, "source").await).await;
      assert_error(&response, status, message);
      assert_eq!(job_row(&pool, id).await, before);
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_failed_job_without_stored_source(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;

    // The source of 01 is only reserved, that of 07 is deleted
    for number in [1, 7] {
      let id = job_id('a', number);
      set_status(&pool, id, "error").await;
      let before = job_row(&pool, id).await;

      let response = enqueue(&server, file_id(&pool, id, "source").await).await;
      assert_error(
        &response,
        StatusCode::CONFLICT,
        "The uploaded video isn't stored any more. Upload it again",
      );
      assert_eq!(job_row(&pool, id).await, before);
    }

    Ok(())
  }

  // Ownership

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_unknown_and_output_files(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let output = file_id(&pool, job_id('a', 5), "output").await;

    for file in [Uuid::new_v4(), output, job_id('a', 2)] {
      assert_error(
        &enqueue(&server, file).await,
        StatusCode::NOT_FOUND,
        NOT_FOUND,
      );
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_files_of_other_owners(pool: PgPool) -> Result<(), ServerError> {
    let servers = [
      ('a', setup_user_server(pool.clone()).await?),
      ('c', guest_server(&pool, FIRST_GUEST).await?),
      ('d', guest_server(&pool, SECOND_GUEST).await?),
    ];
    // A job of each owner that could be queued, except for its owner's sake
    let jobs = [('a', 2), ('b', 1), ('c', 1), ('d', 1)];
    set_status(&pool, job_id('d', 1), "ready").await;

    for (owner, server) in &servers {
      for (other, number) in jobs.iter().filter(|(other, _)| other != owner) {
        let id = job_id(*other, *number);
        let response = enqueue(server, file_id(&pool, id, "source").await).await;
        assert_error(&response, StatusCode::NOT_FOUND, NOT_FOUND);
        assert_eq!(job_row(&pool, id).await["status"], "ready");
      }
    }

    Ok(())
  }

  // Parallel requests and the limit for guests

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_identical_parallel_requests(pool: PgPool) -> Result<(), ServerError> {
    let user = setup_user_server(pool.clone()).await?;
    let guest = guest_server(&pool, FIRST_GUEST).await?;

    for (server, id) in [(user, job_id('a', 2)), (guest, job_id('c', 1))] {
      let source = file_id(&pool, id, "source").await;
      let (first, second) = tokio::join!(enqueue(&server, source), enqueue(&server, source));
      assert_one_accepted([first, second], ALREADY_QUEUED);
    }

    Ok(())
  }

  const GUEST_LIMIT: &str = "Guests can process one video at a time. Wait until the current one is \
                             finished, or sign in to process several";

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_guest_has_one_active_job(pool: PgPool) -> Result<(), ServerError> {
    let server = guest_server(&pool, FIRST_GUEST).await?;
    let active = job_id('c', 1);
    let other = add_guest_job(&pool).await;
    let other_source = file_id(&pool, other, "source").await;

    for status in ["queued", "processing"] {
      set_status(&pool, active, status).await;
      let response = enqueue(&server, other_source).await;
      assert_error(&response, StatusCode::CONFLICT, GUEST_LIMIT);
      assert_eq!(job_row(&pool, other).await["status"], "ready");
    }

    // Another guest isn't affected
    let second_guest = guest_server(&pool, SECOND_GUEST).await?;
    set_status(&pool, job_id('d', 1), "ready").await;
    let source = file_id(&pool, job_id('d', 1), "source").await;
    let response = enqueue(&second_guest, source).await;
    assert_eq!(response.status_code(), StatusCode::ACCEPTED);

    set_status(&pool, active, "done").await;
    let response = enqueue(&server, other_source).await;
    assert_eq!(response.status_code(), StatusCode::ACCEPTED);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_guest_limit_with_parallel_requests(pool: PgPool) -> Result<(), ServerError> {
    let server = guest_server(&pool, FIRST_GUEST).await?;
    let first = file_id(&pool, job_id('c', 1), "source").await;
    let other = add_guest_job(&pool).await;
    let second = file_id(&pool, other, "source").await;

    let (first, second) = tokio::join!(enqueue(&server, first), enqueue(&server, second));
    assert_one_accepted([first, second], GUEST_LIMIT);

    Ok(())
  }

  /// The user already has a queued and a running job in the fixture
  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_user_can_have_several_active_jobs(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let first = file_id(&pool, job_id('a', 2), "source").await;
    let second = file_id(&pool, job_id('a', 8), "source").await;

    let (first, second) = tokio::join!(enqueue(&server, first), enqueue(&server, second));
    assert_eq!(first.status_code(), StatusCode::ACCEPTED);
    assert_eq!(second.status_code(), StatusCode::ACCEPTED);

    Ok(())
  }

  // Whole flow

  #[sqlx::test(fixtures("create_user"))]
  async fn test_inspected_upload_can_be_queued(pool: PgPool) -> Result<(), ServerError> {
    let video: &[u8] = include_bytes!("./fixtures/media/sample_av.mp4");

    for (owner, server) in setup_owner_servers(pool).await? {
      let part = Part::bytes(video)
        .file_name("sample_av.mp4")
        .mime_type("video/mp4");
      let upload = server
        .post(&with_base_route(routes::VIDEO_INSPECT))
        .multipart(MultipartForm::new().add_part("video", part))
        .await
        .json::<Value>();
      let source = upload["file_id"].as_str().unwrap().parse().unwrap();

      let response = enqueue(&server, source).await;
      assert_eq!(response.status_code(), StatusCode::ACCEPTED, "{owner}");
      let job = response.json::<Value>();
      assert_eq!(job["id"], upload["job_id"], "{owner}");
      assert_eq!(job["owner"], owner);
      assert_eq!(job["expires_at"].is_string(), owner == "guest");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_only_queued_jobs_wake_the_workers(pool: PgPool) -> Result<(), ServerError> {
    let files = Arc::new(PostgresFileRepository::new(pool.clone()));
    let storage = Arc::new(ObjectFileStorage::in_memory());
    let service = JobService::new(
      Arc::new(PostgresJobRepository::new(pool.clone())),
      files.clone(),
      Arc::new(FileService::new(files, storage, UNLIMITED)),
      Arc::new(WsConnections::default()),
      Duration::from_secs(3600),
    );
    let owner = user(&pool, FIRST_EMAIL).await;
    let source = FileId(file_id(&pool, job_id('a', 2), "source").await);
    let signal = service.queue_signal();

    service.enqueue(&owner, source, Value::Null).await?;
    timeout(Duration::from_secs(1), signal.notified())
      .await
      .expect("a queued job wakes a worker");

    service
      .enqueue(&owner, source, Value::Null)
      .await
      .unwrap_err();
    let woken = timeout(Duration::from_millis(50), signal.notified()).await;
    assert!(woken.is_err(), "a refused request wakes nobody");

    Ok(())
  }
}
