mod common;

/// Expiry of old jobs and removal of leftovers. Ages come from the `now` passed to the cleanup
#[cfg(test)]
mod test_cleanup {
  use std::sync::Arc;
  use std::time::Duration as StdDuration;

  use axum::http::{StatusCode, header};
  use axum_test::TestServer;
  use chrono::{DateTime, Duration, Utc};
  use serde_json::json;
  use sqlx::PgPool;
  use tempfile::NamedTempFile;
  use tokio_util::sync::CancellationToken;
  use uuid::Uuid;
  use video_processing_server::core::app_config::QuotaConfig;
  use video_processing_server::core::error::{DomainError, ServerError};
  use video_processing_server::core::storage::{FileStorage, ObjectFileStorage};
  use video_processing_server::features::files::model::{FileId, FileKind, StoredFile, object_key};
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::files::service::FileService;
  use video_processing_server::features::jobs::cleanup::{
    CleanupService, CleanupSummary, start_cleanup,
  };
  use video_processing_server::features::jobs::dto::JobListResponse;
  use video_processing_server::features::jobs::model::{
    Job, JobId, JobProgress, JobStatus, JobType, NewJobLog, Owner,
  };
  use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};
  use video_processing_server::router::routes;

  use crate::common::repositories::{
    FIRST_EMAIL, UNLIMITED, count_files, count_logs, guest, new_file, user,
  };
  use crate::common::storage::StubStorage;
  use crate::common::utils::{get_authorization_token, setup_app_with_storage, with_base_route};
  use crate::common::workers::wait_until;

  const USER_DAYS: i64 = 30;
  const GUEST_HOURS: i64 = 24;
  const STATUSES: [JobStatus; 7] = [
    JobStatus::Inspecting,
    JobStatus::Ready,
    JobStatus::Queued,
    JobStatus::Processing,
    JobStatus::Done,
    JobStatus::Error,
    JobStatus::Expired,
  ];

  fn in_memory() -> Arc<dyn FileStorage> {
    Arc::new(ObjectFileStorage::in_memory())
  }

  fn file_service(
    pool: &PgPool,
    storage: &Arc<dyn FileStorage>,
    quota: QuotaConfig,
  ) -> FileService {
    FileService::new(
      Arc::new(PostgresFileRepository::new(pool.clone())),
      storage.clone(),
      quota,
    )
  }

  fn cleanup(pool: &PgPool, storage: &Arc<dyn FileStorage>) -> CleanupService {
    CleanupService::new(
      Arc::new(PostgresJobRepository::new(pool.clone())),
      Arc::new(file_service(pool, storage, UNLIMITED)),
      StdDuration::from_secs(USER_DAYS as u64 * 24 * 3600),
      StdDuration::from_secs(GUEST_HOURS as u64 * 3600),
    )
  }

  /// Late enough for objects stored by the test to be older than an hour
  fn later() -> DateTime<Utc> {
    Utc::now() + Duration::hours(2)
  }

  async fn put(storage: &Arc<dyn FileStorage>, key: &str) {
    let file = NamedTempFile::new().unwrap();
    std::fs::write(file.path(), [0u8; 1024]).unwrap();
    storage.put_file(key, file.path()).await.unwrap();
  }

  async fn keys(storage: &Arc<dyn FileStorage>) -> Vec<String> {
    let objects = storage.list(None).await.unwrap();
    let mut keys: Vec<_> = objects.into_iter().map(|object| object.key).collect();
    keys.sort();
    keys
  }

  /// A job without files, last changed at `updated_at`
  async fn insert_job(
    pool: &PgPool,
    owner: &Owner,
    status: JobStatus,
    updated_at: DateTime<Utc>,
  ) -> JobId {
    let (user_id, guest_session_id) = owner.columns();
    let error = (status == JobStatus::Error).then_some("Broken file");

    sqlx::query_scalar!(
      r#"
        INSERT INTO jobs (user_id, guest_session_id, status, error, created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $5)
        RETURNING id as "id: JobId"
      "#,
      user_id,
      guest_session_id,
      status.as_str(),
      error,
      updated_at,
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  /// A job with a stored source and a log
  async fn insert_stored(
    pool: &PgPool,
    storage: &Arc<dyn FileStorage>,
    owner: &Owner,
    status: JobStatus,
    updated_at: DateTime<Utc>,
  ) -> (JobId, FileId) {
    let id = insert_job(pool, owner, status, updated_at).await;
    let log = NewJobLog::new(JobType::Inspection, JobProgress::Start);
    PostgresJobRepository::new(pool.clone())
      .add_logs(id, &[log])
      .await
      .unwrap();

    let content = NamedTempFile::new().unwrap();
    std::fs::write(content.path(), [0u8; 1024]).unwrap();
    let file = file_service(pool, storage, UNLIMITED)
      .store(owner, new_file(id, FileKind::Source), content.path())
      .await
      .unwrap();

    (id, file.id)
  }

  /// A reservation made at `created_at`
  async fn reserve(
    pool: &PgPool,
    owner: &Owner,
    job_id: JobId,
    kind: FileKind,
    created_at: DateTime<Utc>,
  ) -> FileId {
    let file = PostgresFileRepository::new(pool.clone())
      .reserve(owner, new_file(job_id, kind), &UNLIMITED)
      .await
      .unwrap()
      .unwrap();
    sqlx::query_scalar!(
      "UPDATE files SET created_at = $1 WHERE id = $2 RETURNING id",
      created_at,
      file.id as _
    )
    .fetch_one(pool)
    .await
    .unwrap();

    file.id
  }

  async fn find(pool: &PgPool, owner: &Owner, id: JobId) -> Option<Job> {
    PostgresJobRepository::new(pool.clone())
      .find(owner, id)
      .await
      .unwrap()
  }

  async fn files(pool: &PgPool, owner: &Owner, id: JobId) -> Vec<StoredFile> {
    PostgresFileRepository::new(pool.clone())
      .find_for_jobs(owner, &[id])
      .await
      .unwrap()
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_retention_of_every_status(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let now = later();
    let second = Duration::seconds(1);
    let cases = [
      (user(&pool, FIRST_EMAIL).await, Duration::days(USER_DAYS)),
      (guest(), Duration::hours(GUEST_HOURS)),
    ];

    let mut jobs = vec![];
    for (owner, retention) in &cases {
      for status in STATUSES {
        // Covered by its own test, and guests are never `expired`
        if matches!(status, JobStatus::Inspecting | JobStatus::Expired) {
          continue;
        }
        for (is_old, age) in [(false, *retention - second), (true, *retention + second)] {
          let (id, _) = insert_stored(&pool, &storage, owner, status, now - age).await;
          jobs.push((owner, status, is_old, id));
        }
      }
    }

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(
      summary,
      CleanupSummary {
        expired_jobs: 3,
        deleted_guest_jobs: 3,
        orphaned_objects: 6,
        ..CleanupSummary::default()
      }
    );

    let objects = keys(&storage).await;
    for (owner, status, is_old, id) in jobs {
      let case = format!("{owner}, {status}, old: {is_old}");
      let is_active = matches!(status, JobStatus::Queued | JobStatus::Processing);
      let is_removed = is_old && !is_active;
      let key = object_key(id, FileKind::Source, "mp4");
      assert_eq!(objects.contains(&key), !is_removed, "{case}");

      let job = find(&pool, owner, id).await;
      if is_removed && matches!(owner, Owner::Guest(_)) {
        assert!(job.is_none(), "{case}");
        assert_eq!(count_files(&pool, id).await, 0, "{case}");
        assert_eq!(count_logs(&pool, id).await, 0, "{case}");
        continue;
      }
      let job = job.unwrap();
      let file = files(&pool, owner, id).await.remove(0);
      assert_eq!(file.deleted_at.is_some(), is_removed, "{case}");
      assert_eq!(count_logs(&pool, id).await, 1, "{case}");
      if is_removed {
        assert_eq!(job.status, JobStatus::Expired, "{case}");
        assert_eq!(job.error, None, "{case}");
        assert_eq!(file.meta, json!({ "duration_seconds": 1.5 }), "{case}");
      } else {
        assert_eq!(job.status, status, "{case}");
      }
    }

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(summary, CleanupSummary::default());
    assert_eq!(keys(&storage).await, objects);

    Ok(())
  }

  /// Through the API, with the cleanup that is part of the app state
  #[sqlx::test(fixtures("create_user"))]
  async fn test_expired_job_stays_listed(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = user(&pool, FIRST_EMAIL).await;
    let (id, _) = insert_stored(
      &pool,
      &storage,
      &owner,
      JobStatus::Ready,
      Utc::now() - Duration::days(20_000),
    )
    .await;
    let (router, app_state) = setup_app_with_storage(pool.clone(), storage.clone()).await?;
    let server = TestServer::new(router);
    let token = get_authorization_token(&server).await;

    app_state.job_state.cleanup.run(later()).await;

    let list = server
      .get(&with_base_route(routes::VIDEO_JOBS))
      .add_header(header::AUTHORIZATION, token.clone())
      .await
      .json::<JobListResponse>();
    assert_eq!(list.total, 1);
    assert_eq!(list.items[0].summary.id, id);
    assert_eq!(list.items[0].summary.status, JobStatus::Expired);
    let file = server
      .get(&with_base_route(&format!("/video/jobs/{id}/files/source")))
      .add_header(header::AUTHORIZATION, token)
      .await;
    assert_eq!(file.status_code(), StatusCode::GONE);
    assert!(keys(&storage).await.is_empty());

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_cleanup_frees_quota(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let now = later();
    let old = now - Duration::days(USER_DAYS + 1);
    // One stored file fills each limit
    let full = QuotaConfig {
      user_limit: 1024,
      guest_limit: i64::MAX,
      guest_total_limit: 1024,
    };
    let service = file_service(&pool, &storage, full);
    let owner = user(&pool, FIRST_EMAIL).await;
    insert_stored(&pool, &storage, &owner, JobStatus::Done, old).await;
    insert_stored(&pool, &storage, &guest(), JobStatus::Done, old).await;
    assert!(matches!(
      service.check_space(&owner).await,
      Err(DomainError::OwnerQuotaExceeded)
    ));
    assert!(matches!(
      service.check_space(&guest()).await,
      Err(DomainError::GuestQuotaExceeded)
    ));

    cleanup(&pool, &storage).run(now).await;

    service.check_space(&owner).await?;
    service.check_space(&guest()).await?;

    Ok(())
  }

  /// A retry that has locked the job wins; the cleanup neither waits for it nor expires the job
  #[sqlx::test(fixtures("create_user"))]
  async fn test_job_being_queued_is_skipped(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let now = later();
    let old = now - Duration::days(USER_DAYS + 1);
    let owners = [user(&pool, FIRST_EMAIL).await, guest()];
    for owner in &owners {
      insert_stored(&pool, &storage, owner, JobStatus::Error, old).await;
    }

    let mut tx = pool.begin().await?;
    sqlx::query_scalar!("SELECT id FROM jobs FOR UPDATE")
      .fetch_all(&mut *tx)
      .await?;
    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(summary, CleanupSummary::default());
    tx.rollback().await?;

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!((summary.expired_jobs, summary.deleted_guest_jobs), (1, 1));

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_retry_against_expiry(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let now = later();
    let old = now - Duration::days(USER_DAYS + 1);
    let mut jobs = vec![];
    for i in 0..20 {
      // A guest can have one active job, so each job gets its own guest
      let owner = match i % 2 {
        0 => user(&pool, FIRST_EMAIL).await,
        _ => guest(),
      };
      let (id, file_id) = insert_stored(&pool, &storage, &owner, JobStatus::Error, old).await;
      jobs.push((owner, id, file_id));
    }

    let retries = jobs.iter().map(|(owner, _, file_id)| {
      let repository = PostgresJobRepository::new(pool.clone());
      let (owner, file_id) = (owner.clone(), *file_id);
      tokio::spawn(async move { repository.enqueue(&owner, file_id, json!({})).await })
    });
    let retries: Vec<_> = retries.collect();
    cleanup(&pool, &storage).run(now).await;

    let objects = keys(&storage).await;
    for ((owner, id, _), retry) in jobs.iter().zip(retries) {
      let result = retry.await?;
      let is_queued = result.is_ok();
      let job = find(&pool, owner, *id).await;
      let key = object_key(*id, FileKind::Source, "mp4");
      assert_eq!(objects.contains(&key), is_queued, "{owner}");
      if is_queued {
        assert_eq!(job.unwrap().status, JobStatus::Queued, "{owner}");
        assert!(files(&pool, owner, *id).await[0].is_available(), "{owner}");
      } else if matches!(owner, Owner::User(_)) {
        assert!(matches!(result, Err(DomainError::FileExpired)));
        assert_eq!(job.unwrap().status, JobStatus::Expired);
      } else {
        assert!(matches!(result, Err(DomainError::FileNotFound)));
        assert!(job.is_none());
      }
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_abandoned_uploads(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let repository = PostgresJobRepository::new(pool.clone());
    let owner = guest();
    let now = Utc::now();
    let limit = now - Duration::minutes(15);
    let second = Duration::seconds(1);
    let start = |step| NewJobLog::new(step, JobProgress::Start);

    let young = insert_job(&pool, &owner, JobStatus::Inspecting, limit + second).await;
    let mut old = vec![];
    for (logs, step) in [
      (vec![], JobType::Inspection),
      (vec![start(JobType::Inspection)], JobType::Inspection),
      (
        vec![start(JobType::Inspection), start(JobType::Upload)],
        JobType::Upload,
      ),
    ] {
      let id = insert_job(&pool, &owner, JobStatus::Inspecting, limit - second).await;
      repository.add_logs(id, &logs).await?;
      old.push((id, step));
    }

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(summary.abandoned_uploads, 3);

    let job = find(&pool, &owner, young).await.unwrap();
    assert_eq!(job.status, JobStatus::Inspecting);
    for (id, step) in old {
      let job = find(&pool, &owner, id).await.unwrap();
      assert_eq!(job.status, JobStatus::Error);
      assert!(job.error.is_some());
      let last = repository.list_logs(&owner, id).await?.pop().unwrap();
      assert_eq!((last.job_type, last.progress), (step, JobProgress::Error));
      assert_eq!(last.details, job.error);
    }

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(summary, CleanupSummary::default());

    Ok(())
  }

  #[sqlx::test]
  async fn test_stale_reservations(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = guest();
    let now = Utc::now();
    let limit = now - Duration::minutes(15);
    let second = Duration::seconds(1);

    let mut cases = vec![];
    for status in STATUSES {
      for (is_old, created_at) in [(false, limit + second), (true, limit - second)] {
        let id = insert_job(&pool, &owner, status, now).await;
        reserve(&pool, &owner, id, FileKind::Output, created_at).await;
        cases.push((status, is_old, id));
      }
    }
    // A stored file isn't a reservation, however old it is
    let (stored, file_id) = insert_stored(&pool, &storage, &owner, JobStatus::Ready, now).await;
    sqlx::query_scalar!(
      "UPDATE files SET created_at = $1 WHERE id = $2 RETURNING id",
      limit - Duration::days(1),
      file_id as _
    )
    .fetch_one(&pool)
    .await?;

    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(summary.stale_reservations, STATUSES.len() - 1);
    for (status, is_old, id) in cases {
      let is_kept = !is_old || status == JobStatus::Processing;
      let count = count_files(&pool, id).await;
      assert_eq!(count, i64::from(is_kept), "{status}, old: {is_old}");
    }
    assert_eq!(count_files(&pool, stored).await, 1);

    Ok(())
  }

  #[sqlx::test]
  async fn test_orphaned_objects(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = guest();
    // Rows are young in both runs, only the age of the objects matters
    let now = Utc::now() + Duration::hours(1);
    let mut kept = vec!["other/file.mp4".to_string()];
    let mut orphaned = vec![
      object_key(JobId(Uuid::new_v4()), FileKind::Source, "mp4"),
      "jobs/unknown/file.mp4".to_string(),
    ];
    for status in STATUSES {
      let (id, _) = insert_stored(&pool, &storage, &owner, status, now).await;
      kept.push(object_key(id, FileKind::Source, "mp4"));
      // Left from an attempt that couldn't delete it; an active job may be about to replace it
      let output = object_key(id, FileKind::Output, "mp4");
      match status {
        JobStatus::Inspecting | JobStatus::Queued | JobStatus::Processing => kept.push(output),
        _ => orphaned.push(output),
      }
    }
    // The upload is done, but not confirmed yet
    let id = insert_job(&pool, &owner, JobStatus::Ready, now).await;
    reserve(&pool, &owner, id, FileKind::Source, now).await;
    kept.push(object_key(id, FileKind::Source, "mp4"));
    for key in kept.iter().chain(&orphaned) {
      put(&storage, key).await;
    }
    kept.sort();

    let modified = storage.list(None).await.unwrap();
    let oldest = modified.iter().map(|object| object.last_modified).min();
    let newest = modified.iter().map(|object| object.last_modified).max();
    let hour = Duration::hours(1);
    let summary = cleanup(&pool, &storage).run(oldest.unwrap() + hour).await;
    assert_eq!(summary, CleanupSummary::default());

    let past_limit = newest.unwrap() + hour + Duration::milliseconds(1);
    let summary = cleanup(&pool, &storage).run(past_limit).await;
    assert_eq!(summary.orphaned_objects, orphaned.len());
    assert_eq!(keys(&storage).await, kept);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_failing_storage(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let broken: Arc<dyn FileStorage> = StubStorage::with_broken_delete(storage.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let now = later();
    let old = now - Duration::days(USER_DAYS + 1);
    for owner in [&owner, &guest()] {
      insert_stored(&pool, &storage, owner, JobStatus::Done, old).await;
    }

    let summary = cleanup(&pool, &broken).run(now).await;
    assert_eq!(
      summary,
      CleanupSummary {
        expired_jobs: 1,
        deleted_guest_jobs: 1,
        failed_steps: 1,
        ..CleanupSummary::default()
      }
    );
    assert_eq!(keys(&storage).await.len(), 2);

    // Storage is back
    let summary = cleanup(&pool, &storage).run(now).await;
    assert_eq!(
      summary,
      CleanupSummary {
        orphaned_objects: 2,
        ..CleanupSummary::default()
      }
    );
    assert!(keys(&storage).await.is_empty());

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_more_jobs_than_one_batch(pool: PgPool) -> Result<(), ServerError> {
    let Owner::User(user_id) = user(&pool, FIRST_EMAIL).await else {
      unreachable!()
    };
    let now = Utc::now();
    sqlx::query_scalar!(
      "INSERT INTO jobs (user_id, status, updated_at)
       SELECT $1, status, $2 FROM generate_series(1, 205), (VALUES ('done'), ('inspecting')) s (status)
       RETURNING id",
      user_id.0,
      now - Duration::days(USER_DAYS + 1),
    )
    .fetch_all(&pool)
    .await?;

    let summary = cleanup(&pool, &in_memory()).run(now).await;
    assert_eq!(
      (summary.expired_jobs, summary.abandoned_uploads),
      (205, 205)
    );

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_task_starts_at_once_and_stops_on_shutdown(pool: PgPool) -> Result<(), ServerError> {
    let owner = user(&pool, FIRST_EMAIL).await;
    let old = Utc::now() - Duration::days(USER_DAYS + 1);
    let shutdown = CancellationToken::new();
    let id = insert_job(&pool, &owner, JobStatus::Done, old).await;
    let interval = StdDuration::from_millis(50);
    let service = Arc::new(cleanup(&pool, &in_memory()));
    let task = start_cleanup(service, interval, shutdown.clone());

    let is_expired = async |id| find(&pool, &owner, id).await.unwrap().status == JobStatus::Expired;
    wait_until(|| is_expired(id)).await;
    // Found by a later run
    let id = insert_job(&pool, &owner, JobStatus::Done, old).await;
    wait_until(|| is_expired(id)).await;

    shutdown.cancel();
    tokio::time::timeout(StdDuration::from_secs(5), task)
      .await
      .expect("cleanup didn't stop")?;

    Ok(())
  }
}
