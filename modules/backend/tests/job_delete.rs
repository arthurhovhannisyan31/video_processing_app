mod common;
use common::utils;

/// `DELETE /video/jobs/{id}` in every status, and while an upload or a worker is busy with the job
#[cfg(test)]
mod test_job_delete {
  use std::sync::{Arc, OnceLock};
  use std::time::Duration;

  use axum::http::{HeaderName, StatusCode, header};
  use axum_test::multipart::{MultipartForm, Part};
  use axum_test::{TestResponse, TestServer};
  use serde_json::Value;
  use sqlx::PgPool;
  use tempfile::NamedTempFile;
  use tokio::time::timeout;
  use tokio_util::sync::CancellationToken;
  use uuid::Uuid;
  use video_processing_server::core::app_config::QuotaConfig;
  use video_processing_server::core::app_state::AppState;
  use video_processing_server::core::error::{DomainError, ErrorBody, ServerError};
  use video_processing_server::core::session::SessionId;
  use video_processing_server::core::storage::{FileStorage, ObjectFileStorage};
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::jobs::model::{JobId, JobStatus, Owner};
  use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};
  use video_processing_server::features::jobs::running::RunningJobs;
  use video_processing_server::router::routes;

  use crate::common::repositories::{FIRST_EMAIL, UNLIMITED, guest, user};
  use crate::common::storage::StubStorage;
  use crate::common::workers::{WorkerSetup, get_job, queue_job, x264_options};
  use crate::utils::{
    allowed_origin, get_authorization_token, setup_app_with_storage, with_base_route,
  };

  const VIDEO: &[u8] = include_bytes!("./fixtures/media/sample_av.mp4");
  const LONG_VIDEO: &[u8] = include_bytes!("./fixtures/media/3_4_mb.mp4");
  const FIRST_GUEST: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

  type Headers = Vec<(HeaderName, String)>;

  fn in_memory() -> Arc<dyn FileStorage> {
    Arc::new(ObjectFileStorage::in_memory())
  }

  async fn app(
    pool: &PgPool,
    storage: Arc<dyn FileStorage>,
  ) -> Result<(TestServer, AppState), ServerError> {
    let (router, app_state) = setup_app_with_storage(pool.clone(), storage).await?;

    Ok((TestServer::new(router), app_state))
  }

  async fn user_headers(server: &TestServer) -> Headers {
    vec![(header::AUTHORIZATION, get_authorization_token(server).await)]
  }

  fn guest_headers(session: &str) -> Headers {
    vec![
      (header::COOKIE, format!("session={session}")),
      (header::ORIGIN, allowed_origin()),
    ]
  }

  async fn delete(server: &TestServer, headers: &Headers, id: &str) -> TestResponse {
    let route = with_base_route(routes::VIDEO_JOBS_BY_ID).replace("{id}", id);
    let mut request = server.delete(&route);
    for (name, value) in headers {
      request = request.add_header(name.clone(), value.clone());
    }

    request.await
  }

  fn assert_not_found(response: &TestResponse, case: &str) {
    assert_eq!(response.status_code(), StatusCode::NOT_FOUND, "{case}");
    let body = response.json::<ErrorBody>();
    assert_eq!(body.message, "Job not found", "{case}");
  }

  /// Number of job, file and log rows, of one job or of all
  async fn rows(pool: &PgPool, id: Option<Uuid>) -> i64 {
    sqlx::query_scalar!(
      r#"SELECT (SELECT COUNT(*) FROM jobs WHERE $1::uuid IS NULL OR id = $1)
           + (SELECT COUNT(*) FROM files WHERE $1::uuid IS NULL OR job_id = $1)
           + (SELECT COUNT(*) FROM job_logs WHERE $1::uuid IS NULL OR job_id = $1) as "rows!""#,
      id
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  async fn keys(storage: &Arc<dyn FileStorage>) -> Vec<String> {
    let objects = storage.list(None).await.unwrap();
    let mut keys: Vec<_> = objects.into_iter().map(|object| object.key).collect();
    keys.sort();
    keys
  }

  async fn assert_nothing_left(pool: &PgPool, storage: &Arc<dyn FileStorage>) {
    assert_eq!(rows(pool, None).await, 0);
    assert_eq!(keys(storage).await, Vec::<String>::new());
  }

  /// Every file row of the fixture gets its object
  async fn store_fixture_objects(pool: &PgPool, storage: &Arc<dyn FileStorage>) {
    let content = NamedTempFile::new().unwrap();
    let paths = sqlx::query_scalar!("SELECT path FROM files")
      .fetch_all(pool)
      .await
      .unwrap();
    for path in paths {
      storage.put_file(&path, content.path()).await.unwrap();
    }
  }

  // Requests

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_every_status(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    store_fixture_objects(&pool, &storage).await;
    let (server, _) = app(&pool, storage.clone()).await?;
    let owners = [
      (user(&pool, FIRST_EMAIL).await, user_headers(&server).await),
      (
        Owner::Guest(SessionId(FIRST_GUEST.parse().unwrap())),
        guest_headers(FIRST_GUEST),
      ),
    ];
    let jobs = PostgresJobRepository::new(pool.clone());
    let mut statuses = vec![];

    for (owner, headers) in owners {
      for job in jobs.list(&owner, 100, 0).await? {
        let id = job.id.to_string();
        let other_keys: Vec<_> = keys(&storage)
          .await
          .into_iter()
          .filter(|key| !key.contains(&id))
          .collect();
        let (all, of_job) = (rows(&pool, None).await, rows(&pool, Some(job.id.0)).await);

        let response = delete(&server, &headers, &id).await;
        assert_eq!(response.status_code(), StatusCode::NO_CONTENT, "{job:?}");
        assert!(response.as_bytes().is_empty());
        assert_eq!(rows(&pool, Some(job.id.0)).await, 0);
        assert_eq!(rows(&pool, None).await, all - of_job, "others are kept");
        assert_eq!(keys(&storage).await, other_keys);

        assert_not_found(&delete(&server, &headers, &id).await, "second delete");
        statuses.push(job.status);
      }
      assert_eq!(jobs.count(&owner).await?, 0);
    }
    for status in [
      JobStatus::Inspecting,
      JobStatus::Ready,
      JobStatus::Queued,
      JobStatus::Processing,
      JobStatus::Done,
      JobStatus::Error,
      JobStatus::Expired,
    ] {
      assert!(statuses.contains(&status), "{status}");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_refused_requests_delete_nothing(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    store_fixture_objects(&pool, &storage).await;
    let before = (rows(&pool, None).await, keys(&storage).await);
    let (server, _) = app(&pool, storage.clone()).await?;
    let user = user_headers(&server).await;
    let guest = guest_headers(FIRST_GUEST);

    for (case, headers, id) in [
      (
        "another user",
        &user,
        "b0000000-0000-4000-8000-000000000001",
      ),
      (
        "user, guest job",
        &user,
        "c0000000-0000-4000-8000-000000000001",
      ),
      (
        "guest, user job",
        &guest,
        "a0000000-0000-4000-8000-000000000002",
      ),
      (
        "another guest",
        &guest,
        "d0000000-0000-4000-8000-000000000001",
      ),
      ("unknown job", &user, "e0000000-0000-4000-8000-000000000001"),
      ("not a UUID", &user, "one"),
    ] {
      assert_not_found(&delete(&server, headers, id).await, case);
    }

    let own_job = "c0000000-0000-4000-8000-000000000001";
    let no_origin = delete(&server, &guest[..1].to_vec(), own_job).await;
    assert_eq!(no_origin.status_code(), StatusCode::FORBIDDEN);
    let invalid = vec![(header::AUTHORIZATION, "Bearer invalid".to_string())];
    let invalid = delete(&server, &invalid, own_job).await;
    assert_eq!(invalid.status_code(), StatusCode::UNAUTHORIZED);

    assert_eq!((rows(&pool, None).await, keys(&storage).await), before);

    Ok(())
  }

  /// The objects stay for cleanup, but the owner has the space back
  #[sqlx::test]
  async fn test_failing_storage(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let session = Uuid::new_v4();
    let owner = Owner::Guest(SessionId(session));
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let (server, _) = app(&pool, StubStorage::with_broken_delete(storage.clone())).await?;
    let files = PostgresFileRepository::new(pool.clone());
    let quota = QuotaConfig {
      guest_limit: VIDEO.len() as i64,
      guest_total_limit: VIDEO.len() as i64,
      ..UNLIMITED
    };
    let full = files.check_space(&owner, &quota).await;
    assert!(matches!(full, Err(DomainError::OwnerQuotaExceeded)));

    let headers = guest_headers(&session.to_string());
    let response = delete(&server, &headers, &id.to_string()).await;
    assert_eq!(response.status_code(), StatusCode::NO_CONTENT);
    assert_eq!(rows(&pool, None).await, 0);
    assert_eq!(keys(&storage).await.len(), 1);
    files.check_space(&owner, &quota).await?;

    Ok(())
  }

  // Work in progress

  #[sqlx::test(fixtures("create_user"))]
  async fn test_queued_job_never_starts(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = user(&pool, FIRST_EMAIL).await;
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let (server, app_state) = app(&pool, storage.clone()).await?;

    let headers = user_headers(&server).await;
    delete(&server, &headers, &id.to_string())
      .await
      .assert_status(StatusCode::NO_CONTENT);
    let worker = &app_state.video_state.job_worker;
    assert_eq!(worker.run_next(&CancellationToken::new()).await?, None);
    assert_nothing_left(&pool, &storage).await;

    Ok(())
  }

  /// The encoding would take much longer than the test waits
  #[sqlx::test(fixtures("create_user"))]
  async fn test_running_job_is_stopped(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = user(&pool, FIRST_EMAIL).await;
    let mut slow = x264_options();
    slow["codec"] = "libvpx-vp9".into();
    slow["quality"] = "24".into();
    slow["format"] = "webm".into();
    let id = queue_job(&pool, &storage, &owner, LONG_VIDEO, slow).await;
    let next = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let (server, app_state) = app(&pool, storage.clone()).await?;
    let headers = user_headers(&server).await;
    let mut updates = app_state
      .video_state
      .connections
      .connect(owner.clone())
      .unwrap();
    let worker = app_state.video_state.job_worker.clone();
    let shutdown = CancellationToken::new();

    let delete_running = async {
      // The first update is sent before ffmpeg starts, the second one by ffmpeg
      for _ in 0..2 {
        assert_eq!(updates.recv().await.unwrap().status, JobStatus::Processing);
      }
      delete(&server, &headers, &id.to_string())
        .await
        .assert_status(StatusCode::NO_CONTENT);
    };
    let run = async {
      let (result, ()) = tokio::join!(worker.run_next(&shutdown), delete_running);
      result
    };
    let result = timeout(Duration::from_secs(5), run).await;
    assert_eq!(result.expect("the worker is free soon")?, Some(id));
    assert_eq!(rows(&pool, Some(id.0)).await, 0);
    let id = id.to_string();
    assert!(!keys(&storage).await.iter().any(|key| key.contains(&id)));

    assert_eq!(worker.run_next(&shutdown).await?, Some(next));
    assert_eq!(get_job(&pool, &owner, next).await.status, JobStatus::Done);

    Ok(())
  }

  /// The worker has just stored the output and hasn't confirmed it yet
  #[sqlx::test]
  async fn test_worker_stores_output_during_deletion(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = guest();
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let state: Arc<OnceLock<AppState>> = Arc::default();
    let (hook_state, hook_owner) = (state.clone(), owner.clone());
    let stub = StubStorage::with_after_put(storage.clone(), move || {
      let (state, owner) = (hook_state.clone(), hook_owner.clone());
      async move {
        let jobs = &state.get().unwrap().job_state.job_service;
        jobs.delete(&owner, id).await.unwrap();
        Ok(())
      }
    });
    let (_server, app_state) = app(&pool, stub).await?;
    assert!(state.set(app_state.clone()).is_ok());

    let worker = &app_state.video_state.job_worker;
    let claimed = worker.run_next(&CancellationToken::new()).await?;
    assert_eq!(claimed, Some(id));
    assert_nothing_left(&pool, &storage).await;

    Ok(())
  }

  /// The deletion has already removed the other objects when the output appears, and the cancelled
  /// worker is the only one left to remove it
  #[sqlx::test]
  async fn test_output_stored_after_deletion(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = guest();
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let running = Arc::new(RunningJobs::default());
    let (hook_pool, hook_storage) = (pool.clone(), storage.clone());
    let (hook_owner, hook_running) = (owner.clone(), running.clone());
    let stub = StubStorage::with_after_put(storage.clone(), move || {
      let (pool, storage) = (hook_pool.clone(), hook_storage.clone());
      let (owner, running) = (hook_owner.clone(), hook_running.clone());
      async move {
        let jobs = PostgresJobRepository::new(pool);
        assert!(jobs.delete(&owner, id).await.unwrap());
        storage.delete(&format!("jobs/{id}/source.mp4")).await?;
        assert!(running.cancel(id));
        std::future::pending().await
      }
    });
    let mut setup = WorkerSetup::new(&pool, stub);
    setup.running = running;
    setup.run_next().await;
    assert_nothing_left(&pool, &storage).await;

    Ok(())
  }

  /// The job is deleted over the API while its upload is being stored
  #[sqlx::test(fixtures("create_user"))]
  async fn test_deletion_during_upload(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = user(&pool, FIRST_EMAIL).await;
    let state: Arc<OnceLock<AppState>> = Arc::default();
    let (hook_state, hook_pool) = (state.clone(), pool.clone());
    let stub = StubStorage::with_after_put(storage.clone(), move || {
      let (state, pool, owner) = (hook_state.clone(), hook_pool.clone(), owner.clone());
      async move {
        let id = sqlx::query_scalar!(r#"SELECT id as "id: JobId" FROM jobs"#)
          .fetch_one(&pool)
          .await
          .unwrap();
        let jobs = &state.get().unwrap().job_state.job_service;
        jobs.delete(&owner, id).await.unwrap();
        Ok(())
      }
    });
    let (server, app_state) = app(&pool, stub).await?;
    assert!(state.set(app_state).is_ok());
    let token = get_authorization_token(&server).await;

    let form = MultipartForm::new().add_part("video", Part::bytes(VIDEO).file_name("video.mp4"));
    let response = server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .add_header(header::AUTHORIZATION, token)
      .multipart(form)
      .await;
    assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
    assert_eq!(response.json::<Value>()["message"], "Job not found");
    assert_nothing_left(&pool, &storage).await;

    Ok(())
  }
}
