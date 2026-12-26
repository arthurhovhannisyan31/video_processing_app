mod common;

#[cfg(test)]
mod test_files_repository {
  use std::time::Duration;

  use serde_json::json;
  use sqlx::PgPool;
  use video_processing_server::core::error::DomainError;
  use video_processing_server::features::files::model::FileKind;
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::jobs::model::Owner;
  use video_processing_server::features::jobs::repository::PostgresJobRepository;

  use crate::common::repositories::{
    FIRST_EMAIL, SECOND_EMAIL, UNLIMITED, constraint, count_files, create_job, guest, new_file,
    user,
  };

  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn test_file_reservation_lifecycle(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let other = user(&pool, SECOND_EMAIL).await;
    let job = create_job(&jobs, &owner).await;

    let file = files
      .reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED)
      .await?
      .unwrap();
    assert_eq!(file.owner, owner);
    assert_eq!(file.kind, FileKind::Source);
    assert_eq!(file.stored_at, None);
    assert_eq!(file.meta, json!({ "duration_seconds": 1.5 }));

    assert!(files.mark_stored(file.id).await?);
    assert!(!files.mark_stored(file.id).await?);
    let found = files.find_for_jobs(&owner, &[job.id]).await?;
    assert_eq!(found.len(), 1);
    assert!(found[0].stored_at.is_some());
    assert!(files.find_for_jobs(&other, &[job.id]).await?.is_empty());

    assert!(files.delete(file.id).await?);
    assert!(!files.delete(file.id).await?);
    assert!(files.find_for_jobs(&owner, &[job.id]).await?.is_empty());

    Ok(())
  }

  /// The insert finds the job, waits for its deletion and then has nothing to refer to
  #[sqlx::test]
  async fn test_reserve_during_job_deletion(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = guest();
    let job = create_job(&jobs, &owner).await;

    let mut tx = pool.begin().await?;
    sqlx::query_scalar!("DELETE FROM jobs RETURNING id")
      .fetch_one(&mut *tx)
      .await?;
    let reserve = files.reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED);
    let commit = async {
      tokio::time::sleep(Duration::from_millis(300)).await;
      tx.commit().await
    };
    let (reserved, committed) = tokio::join!(reserve, commit);
    committed?;
    assert_eq!(reserved?, None);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn test_file_owner_comes_from_job(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = guest();
    let job = create_job(&jobs, &owner).await;

    let other_user = user(&pool, SECOND_EMAIL).await;
    let other_guest = guest();
    assert_eq!(
      files
        .reserve(&other_user, new_file(job.id, FileKind::Source), &UNLIMITED)
        .await?,
      None
    );
    assert_eq!(
      files
        .reserve(&other_guest, new_file(job.id, FileKind::Source), &UNLIMITED)
        .await?,
      None
    );
    assert_eq!(count_files(&pool, job.id).await, 0);

    let file = files
      .reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED)
      .await?
      .unwrap();
    assert_eq!(file.owner, owner);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_job_cant_have_two_files_of_same_kind(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    let owner = user(&pool, FIRST_EMAIL).await;
    let job = create_job(&jobs, &owner).await;

    files
      .reserve(&owner, new_file(job.id, FileKind::Source), &UNLIMITED)
      .await?;
    let mut duplicate = new_file(job.id, FileKind::Source);
    duplicate.path = format!("jobs/{}/other.mp4", job.id);
    let result = files.reserve(&owner, duplicate, &UNLIMITED).await;
    assert!(matches!(result, Err(DomainError::FileAlreadyExists)));

    files
      .reserve(&owner, new_file(job.id, FileKind::Output), &UNLIMITED)
      .await?;
    assert_eq!(count_files(&pool, job.id).await, 2);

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

    let kind = sqlx::query_scalar!(
      r#"
        INSERT INTO files (user_id, job_id, kind, name, size_bytes, mime_type, path)
        VALUES ($1, $2, 'preview', 'video.mp4', 1, 'video/mp4', 'jobs/key')
        RETURNING id
      "#,
      user_id.clone() as _,
      job.id as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(constraint(&kind).as_deref(), Some("chk_files_kind"));

    let file_owners = sqlx::query_scalar!(
      r#"
        INSERT INTO files (job_id, kind, name, size_bytes, mime_type, path)
        VALUES ($1, 'source', 'video.mp4', 1, 'video/mp4', 'jobs/key')
        RETURNING id
      "#,
      job.id as _
    )
    .fetch_one(&pool)
    .await
    .unwrap_err();
    assert_eq!(constraint(&file_owners).as_deref(), Some("chk_files_owner"));

    Ok(())
  }
}
