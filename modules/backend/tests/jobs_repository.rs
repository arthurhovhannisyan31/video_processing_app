mod common;

#[cfg(test)]
mod test_jobs_repository {
  use sqlx::PgPool;
  use uuid::Uuid;
  use video_processing_server::core::error::DomainError;
  use video_processing_server::core::session::SessionId;
  use video_processing_server::features::files::model::FileKind;
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::jobs::model::{
    JobId, JobProgress, JobStatus, JobType, NewJobLog, Owner, StatusTransition,
  };
  use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};

  use crate::common::repositories::{
    FIRST_EMAIL, SECOND_EMAIL, UNLIMITED, constraint, count_files, count_logs, create_job, guest,
    new_file, user,
  };

  fn transition(from: JobStatus, to: JobStatus) -> StatusTransition {
    StatusTransition {
      from,
      to,
      error: None,
      log: None,
    }
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_create_job_with_log(pool: PgPool) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;

    let log = NewJobLog::new(JobType::Inspection, JobProgress::Start);
    let job = repo.create(&owner, Some(log)).await?;

    assert_eq!(job.status, JobStatus::Inspecting);
    assert_eq!(job.owner, owner);
    assert_eq!(job.attempts, 0);
    assert_eq!(job.file_name, None);
    let logs = repo.list_logs(&owner, job.id).await?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].job_type, JobType::Inspection);
    assert_eq!(logs[0].progress, JobProgress::Start);
    assert_eq!(repo.find(&owner, job.id).await?, Some(job));

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn test_jobs_are_scoped_by_owner(pool: PgPool) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let first_user = user(&pool, FIRST_EMAIL).await;
    let second_user = user(&pool, SECOND_EMAIL).await;
    let first_guest = guest();
    let second_guest = guest();

    let user_job = create_job(&repo, &first_user).await;
    let guest_job = create_job(&repo, &first_guest).await;

    assert!(repo.find(&first_user, user_job.id).await?.is_some());
    assert!(repo.find(&first_guest, guest_job.id).await?.is_some());
    // Another user, another guest, and guests and users reading each other's jobs
    assert_eq!(repo.find(&second_user, user_job.id).await?, None);
    assert_eq!(repo.find(&second_guest, guest_job.id).await?, None);
    assert_eq!(repo.find(&first_guest, user_job.id).await?, None);
    assert_eq!(repo.find(&first_user, guest_job.id).await?, None);
    assert_eq!(repo.find(&first_user, JobId(Uuid::new_v4())).await?, None);

    repo
      .add_logs(
        user_job.id,
        &[NewJobLog::new(JobType::Inspection, JobProgress::Start)],
      )
      .await?;
    assert!(repo.list_logs(&second_user, user_job.id).await?.is_empty());
    assert!(repo.list_logs(&first_guest, user_job.id).await?.is_empty());

    assert!(!repo.delete(&second_user, user_job.id).await?);
    assert!(!repo.delete(&first_guest, user_job.id).await?);
    assert!(!repo.delete(&second_guest, guest_job.id).await?);
    assert!(repo.find(&first_user, user_job.id).await?.is_some());

    Ok(())
  }

  #[sqlx::test]
  async fn test_file_name_and_logs_of_missing_job(pool: PgPool) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = guest();
    let job = create_job(&repo, &owner).await;
    let log = NewJobLog::new(JobType::Inspection, JobProgress::Finish);

    assert!(repo.set_file_name(job.id, "video.mp4").await?);
    let saved = repo.find(&owner, job.id).await?.unwrap();
    assert_eq!(saved.file_name.as_deref(), Some("video.mp4"));

    assert!(repo.delete(&owner, job.id).await?);
    assert!(!repo.set_file_name(job.id, "video.mp4").await?);
    let result = repo.add_logs(job.id, &[log]).await;
    assert!(
      matches!(result, Err(DomainError::JobNotFound)),
      "{result:?}"
    );

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_transition_writes_status_and_log(pool: PgPool) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&repo, &owner).await;

    let changed = repo
      .transition(
        job.id,
        StatusTransition {
          log: Some(NewJobLog::new(JobType::Upload, JobProgress::Finish)),
          ..transition(JobStatus::Inspecting, JobStatus::Ready)
        },
      )
      .await?;

    assert!(changed);
    let updated = repo.find(&owner, job.id).await?.unwrap();
    assert_eq!(updated.status, JobStatus::Ready);
    assert!(updated.updated_at > job.updated_at);
    let logs = repo.list_logs(&owner, job.id).await?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].job_type, JobType::Upload);
    assert_eq!(logs[0].progress, JobProgress::Finish);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_transition_from_unexpected_status_changes_nothing(
    pool: PgPool,
  ) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&repo, &owner).await;

    let changed = repo
      .transition(
        job.id,
        StatusTransition {
          error: Some("Too late".to_string()),
          log: Some(NewJobLog::new(JobType::Processing, JobProgress::Error)),
          ..transition(JobStatus::Processing, JobStatus::Error)
        },
      )
      .await?;

    assert!(!changed);
    assert_eq!(repo.find(&owner, job.id).await?, Some(job.clone()));
    assert_eq!(count_logs(&pool, job.id).await, 0);

    let missing = repo
      .transition(
        JobId(Uuid::new_v4()),
        transition(JobStatus::Inspecting, JobStatus::Ready),
      )
      .await?;
    assert!(!missing);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_transition_stores_error_only_for_error_status(
    pool: PgPool,
  ) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&repo, &owner).await;

    let failed = StatusTransition {
      error: Some("File is not a valid MP4".to_string()),
      log: Some(
        NewJobLog::new(JobType::Inspection, JobProgress::Error)
          .with_details("File is not a valid MP4"),
      ),
      ..transition(JobStatus::Inspecting, JobStatus::Error)
    };
    assert!(repo.transition(job.id, failed).await?);
    let errored = repo.find(&owner, job.id).await?.unwrap();
    assert_eq!(errored.error.as_deref(), Some("File is not a valid MP4"));
    let logs = repo.list_logs(&owner, job.id).await?;
    assert_eq!(logs[0].details.as_deref(), Some("File is not a valid MP4"));

    let retried = StatusTransition {
      error: Some("ignored".to_string()),
      ..transition(JobStatus::Error, JobStatus::Queued)
    };
    assert!(repo.transition(job.id, retried).await?);
    assert_eq!(repo.find(&owner, job.id).await?.unwrap().error, None);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_concurrent_transitions_only_one_succeeds(pool: PgPool) -> Result<(), DomainError> {
    let repo = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&repo, &owner).await;

    let log = || Some(NewJobLog::new(JobType::Upload, JobProgress::Finish));
    let first = repo.transition(
      job.id,
      StatusTransition {
        log: log(),
        ..transition(JobStatus::Inspecting, JobStatus::Ready)
      },
    );
    let second = repo.transition(
      job.id,
      StatusTransition {
        log: log(),
        error: Some("Upload failed".to_string()),
        ..transition(JobStatus::Inspecting, JobStatus::Error)
      },
    );
    let (first, second) = tokio::join!(first, second);

    assert!(first? ^ second?);
    assert_eq!(count_logs(&pool, job.id).await, 1);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_deleting_job_removes_files_and_logs(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = jobs
      .create(
        &owner,
        Some(NewJobLog::new(JobType::Inspection, JobProgress::Start)),
      )
      .await?;
    files
      .reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED)
      .await?;

    assert!(jobs.delete(&owner, job.id).await?);
    assert!(!jobs.delete(&owner, job.id).await?);
    assert_eq!(count_files(&pool, job.id).await, 0);
    assert_eq!(count_logs(&pool, job.id).await, 0);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_deleting_user_removes_jobs(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&jobs, &owner).await;
    files
      .reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED)
      .await?;
    let guest_job = create_job(&jobs, &guest()).await;

    sqlx::query_scalar!(
      "DELETE FROM users WHERE email = $1 RETURNING id",
      FIRST_EMAIL
    )
    .fetch_one(&pool)
    .await?;

    let remaining = sqlx::query_scalar!(r#"SELECT id as "id: JobId" FROM jobs"#)
      .fetch_all(&pool)
      .await?;
    assert_eq!(remaining, vec![guest_job.id]);
    assert_eq!(count_files(&pool, job.id).await, 0);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_database_rejects_invalid_values(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let Owner::User(user_id) = owner.clone() else {
      unreachable!()
    };
    let job = create_job(&jobs, &owner).await;

    let status = sqlx::query_scalar!(
      "INSERT INTO jobs (user_id, status) VALUES ($1, 'unknown') RETURNING id",
      user_id.clone() as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(constraint(&status).as_deref(), Some("chk_jobs_status"));

    let both_owners = sqlx::query_scalar!(
      "INSERT INTO jobs (user_id, guest_session_id) VALUES ($1, $2) RETURNING id",
      user_id.clone() as _,
      Uuid::new_v4()
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(constraint(&both_owners).as_deref(), Some("chk_jobs_owner"));

    let no_owner = sqlx::query_scalar!("INSERT INTO jobs DEFAULT VALUES RETURNING id")
      .fetch_one(&pool)
      .await
      .unwrap_err();
    assert_eq!(constraint(&no_owner).as_deref(), Some("chk_jobs_owner"));

    let error_without_status = sqlx::query_scalar!(
      "UPDATE jobs SET error = 'message' WHERE id = $1 RETURNING id",
      job.id as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(
      constraint(&error_without_status).as_deref(),
      Some("chk_jobs_error")
    );

    let log_type = sqlx::query_scalar!(
      "INSERT INTO job_logs (job_id, type, progress) VALUES ($1, 'download', 'start') RETURNING id",
      job.id as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(constraint(&log_type).as_deref(), Some("chk_job_logs_type"));

    let log_progress = sqlx::query_scalar!(
      "INSERT INTO job_logs (job_id, type, progress) VALUES ($1, 'upload', 'done') RETURNING id",
      job.id as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(
      constraint(&log_progress).as_deref(),
      Some("chk_job_logs_progress")
    );

    Ok(())
  }

  #[test]
  fn test_guest_session_id_is_hidden_in_debug() {
    let session_id = Uuid::new_v4();
    let owner = Owner::Guest(SessionId(session_id));

    assert!(!format!("{owner:?}").contains(&session_id.to_string()));
  }
}
