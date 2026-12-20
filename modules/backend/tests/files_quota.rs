mod common;

#[cfg(test)]
mod test_files_quota {
  use std::collections::HashSet;
  use std::ops::Range;
  use std::path::{Path, PathBuf};
  use std::sync::Arc;
  use std::time::Duration;

  use async_trait::async_trait;
  use axum::body::to_bytes;
  use axum::http::StatusCode;
  use axum::response::IntoResponse;
  use futures_util::future::join_all;
  use sqlx::PgPool;
  use tempfile::TempDir;
  use tokio::time::timeout;
  use video_processing_server::core::app_config::QuotaConfig;
  use video_processing_server::core::error::{DomainError, ErrorBody, ServerError};
  use video_processing_server::core::storage::{
    FileStorage, ObjectFileStorage, ObjectInfo, ObjectReader, StorageError,
  };
  use video_processing_server::features::files::model::{FileId, FileKind, NewStoredFile};
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::files::service::FileService;
  use video_processing_server::features::jobs::model::{JobId, Owner};
  use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};

  use crate::common::repositories::{
    FIRST_EMAIL, SECOND_EMAIL, UNLIMITED, count_files, create_job, guest, new_file, user,
  };

  const QUOTA: QuotaConfig = QuotaConfig {
    user_limit: 100,
    guest_limit: 40,
    guest_total_limit: 100,
  };

  fn sized_file(job_id: JobId, size_bytes: i64) -> NewStoredFile {
    NewStoredFile {
      size_bytes,
      ..new_file(job_id, FileKind::Source)
    }
  }

  /// Reserves `size_bytes` for a new job of `owner`
  async fn reserve(pool: &PgPool, owner: &Owner, size_bytes: i64) -> Result<FileId, DomainError> {
    let job = create_job(&PostgresJobRepository::new(pool.clone()), owner).await;

    PostgresFileRepository::new(pool.clone())
      .reserve(owner, sized_file(job.id, size_bytes), &QUOTA)
      .await
      .map(|file| file.unwrap().id)
  }

  fn assert_owner_full(result: Result<FileId, DomainError>) {
    assert!(
      matches!(result, Err(DomainError::OwnerQuotaExceeded)),
      "{result:?}"
    );
  }

  fn assert_guests_full(result: Result<FileId, DomainError>) {
    assert!(
      matches!(result, Err(DomainError::GuestQuotaExceeded)),
      "{result:?}"
    );
  }

  fn service(pool: &PgPool, storage: Arc<dyn FileStorage>, quota: QuotaConfig) -> FileService {
    FileService::new(
      Arc::new(PostgresFileRepository::new(pool.clone())),
      storage,
      quota,
    )
  }

  fn source(dir: &TempDir, size: usize) -> PathBuf {
    let path = dir.path().join("source.mp4");
    std::fs::write(&path, vec![7u8; size]).unwrap();
    path
  }

  async fn is_stored(pool: &PgPool, id: FileId) -> bool {
    sqlx::query_scalar!(
      r#"SELECT stored_at IS NOT NULL as "stored!" FROM files WHERE id = $1"#,
      id as _
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  /// What `StubStorage` does in `put_file`
  enum OnPut {
    /// Fails like a full bucket
    Full,
    /// Reserves for the same owner during the upload, then stores the file
    ReserveForSameOwner(PgPool, Owner),
    /// Deletes the job during the upload, then stores the file
    DeleteJob(PgPool, Owner, JobId),
  }

  struct StubStorage {
    inner: ObjectFileStorage,
    on_put: OnPut,
  }

  impl StubStorage {
    fn new(on_put: OnPut) -> Arc<Self> {
      Arc::new(Self {
        inner: ObjectFileStorage::in_memory(),
        on_put,
      })
    }
  }

  #[async_trait]
  impl FileStorage for StubStorage {
    async fn put_file(&self, key: &str, path: &Path) -> Result<u64, StorageError> {
      match &self.on_put {
        OnPut::Full => return Err(StorageError::Full("quota reached".to_string())),
        OnPut::ReserveForSameOwner(pool, owner) => {
          timeout(Duration::from_secs(5), reserve(pool, owner, 1))
            .await
            .expect("locks are released before the upload")
            .unwrap();
        }
        OnPut::DeleteJob(pool, owner, job_id) => {
          let jobs = PostgresJobRepository::new(pool.clone());
          assert!(jobs.delete(owner, *job_id).await.unwrap());
        }
      }

      self.inner.put_file(key, path).await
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
      self.inner.delete(key).await
    }

    async fn list(&self, prefix: Option<&str>) -> Result<Vec<ObjectInfo>, StorageError> {
      self.inner.list(prefix).await
    }

    async fn check(&self) -> Result<(), StorageError> {
      self.inner.check().await
    }
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_exact_fit_is_accepted_and_one_byte_more_rejected(
    pool: PgPool,
  ) -> Result<(), DomainError> {
    let first_user = user(&pool, FIRST_EMAIL).await;

    for (owner, limit) in [(first_user, QUOTA.user_limit), (guest(), QUOTA.guest_limit)] {
      assert_owner_full(reserve(&pool, &owner, limit + 1).await);
      reserve(&pool, &owner, limit - 10).await?;
      assert_owner_full(reserve(&pool, &owner, 11).await);
      reserve(&pool, &owner, 10).await?;
      assert_owner_full(reserve(&pool, &owner, 1).await);
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_guest_total_fits_exactly(pool: PgPool) -> Result<(), DomainError> {
    reserve(&pool, &guest(), 40).await?;
    reserve(&pool, &guest(), 40).await?;

    assert_guests_full(reserve(&pool, &guest(), 21).await);
    reserve(&pool, &guest(), 20).await?;
    assert_guests_full(reserve(&pool, &guest(), 1).await);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_deleted_files_dont_count(pool: PgPool) -> Result<(), DomainError> {
    for (owner, limit) in [
      (user(&pool, FIRST_EMAIL).await, QUOTA.user_limit),
      (guest(), QUOTA.guest_limit),
    ] {
      let id = reserve(&pool, &owner, limit).await?;
      assert_owner_full(reserve(&pool, &owner, 1).await);

      sqlx::query_scalar!(
        r#"UPDATE files SET deleted_at = NOW() WHERE id = $1 RETURNING id"#,
        id as _
      )
      .fetch_one(&pool)
      .await?;
      reserve(&pool, &owner, limit).await?;
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn test_owners_dont_affect_each_other(pool: PgPool) -> Result<(), DomainError> {
    let first = user(&pool, FIRST_EMAIL).await;
    let second = user(&pool, SECOND_EMAIL).await;

    // A full user leaves the guest total untouched
    reserve(&pool, &first, 100).await?;
    for size in [40, 40, 20] {
      reserve(&pool, &guest(), size).await?;
    }
    assert_guests_full(reserve(&pool, &guest(), 1).await);

    // A full guest total doesn't limit users
    reserve(&pool, &second, 100).await?;
    assert_owner_full(reserve(&pool, &first, 1).await);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_parallel_reservations_stay_within_owner_limit(
    pool: PgPool,
  ) -> Result<(), DomainError> {
    for (owner, fits) in [(user(&pool, FIRST_EMAIL).await, 10), (guest(), 4)] {
      let results = join_all((0..20).map(|_| {
        let (pool, owner) = (pool.clone(), owner.clone());
        async move {
          tokio::spawn(async move { reserve(&pool, &owner, 10).await })
            .await
            .unwrap()
        }
      }))
      .await;

      let (stored, rejected): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
      assert_eq!(stored.len(), fits);
      rejected.into_iter().for_each(assert_owner_full);
    }

    Ok(())
  }

  /// Races for the last free slot many times, with the jobs created up front, because a single
  /// round can pass by luck without the lock
  #[sqlx::test]
  async fn test_parallel_guests_stay_within_guest_total(pool: PgPool) -> Result<(), DomainError> {
    let jobs = PostgresJobRepository::new(pool.clone());
    let files = PostgresFileRepository::new(pool.clone());
    for size in [40, 40, 10] {
      reserve(&pool, &guest(), size).await?;
    }
    let mut guests = Vec::new();
    for _ in 0..5 {
      let owner = guest();
      let job = create_job(&jobs, &owner).await;
      guests.push((owner, job.id));
    }

    for round in 0..30 {
      let results = join_all(guests.iter().cloned().map(|(owner, job_id)| {
        let files = files.clone();
        async move {
          tokio::spawn(async move { files.reserve(&owner, sized_file(job_id, 10), &QUOTA).await })
            .await
            .unwrap()
            .map(|file| file.unwrap().id)
        }
      }))
      .await;

      let (stored, rejected): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
      assert_eq!(stored.len(), 1, "round {round}");
      rejected.into_iter().for_each(assert_guests_full);
      for id in stored {
        assert!(files.delete(id?).await?);
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_store_confirms_reservation(pool: PgPool) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    let source = source(&dir, 40);
    let storage = Arc::new(ObjectFileStorage::in_memory());
    let service = service(&pool, storage.clone(), QUOTA);

    for owner in [user(&pool, FIRST_EMAIL).await, guest()] {
      let job = create_job(&PostgresJobRepository::new(pool.clone()), &owner).await;
      let file = sized_file(job.id, 40);
      let key = file.path.clone();

      let id = service.store(&owner, file, &source).await?;
      assert!(is_stored(&pool, id).await);
      assert_eq!(storage.read(&key).await?.size, 40);
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_store_rejects_job_of_another_owner(pool: PgPool) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    let storage = Arc::new(ObjectFileStorage::in_memory());
    let job = create_job(&PostgresJobRepository::new(pool.clone()), &guest()).await;

    let result = service(&pool, storage.clone(), QUOTA)
      .store(&guest(), sized_file(job.id, 10), &source(&dir, 10))
      .await;

    assert!(
      matches!(result, Err(ServerError::Domain(DomainError::JobNotFound))),
      "{result:?}"
    );
    assert!(storage.list(None).await?.is_empty());

    Ok(())
  }

  #[sqlx::test]
  async fn test_full_storage_releases_reservation(pool: PgPool) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    let owner = guest();
    let job = create_job(&PostgresJobRepository::new(pool.clone()), &owner).await;

    let result = service(&pool, StubStorage::new(OnPut::Full), QUOTA)
      .store(&owner, sized_file(job.id, 40), &source(&dir, 40))
      .await;

    assert!(
      matches!(result, Err(ServerError::Storage(StorageError::Full(_)))),
      "{result:?}"
    );
    assert_eq!(count_files(&pool, job.id).await, 0);
    // The whole limit is free again
    reserve(&pool, &owner, QUOTA.guest_limit).await?;

    Ok(())
  }

  #[sqlx::test]
  async fn test_no_lock_is_held_during_upload(pool: PgPool) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    // A guest, so that both locks are covered
    let owner = guest();
    let job = create_job(&PostgresJobRepository::new(pool.clone()), &owner).await;
    let storage = StubStorage::new(OnPut::ReserveForSameOwner(pool.clone(), owner.clone()));

    let id = service(&pool, storage, QUOTA)
      .store(&owner, sized_file(job.id, 10), &source(&dir, 10))
      .await?;
    assert!(is_stored(&pool, id).await);

    Ok(())
  }

  #[sqlx::test]
  async fn test_job_deleted_during_upload_leaves_no_object(
    pool: PgPool,
  ) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    let owner = guest();
    let job = create_job(&PostgresJobRepository::new(pool.clone()), &owner).await;
    let storage = StubStorage::new(OnPut::DeleteJob(pool.clone(), owner.clone(), job.id));

    let result = service(&pool, storage.clone(), QUOTA)
      .store(&owner, sized_file(job.id, 10), &source(&dir, 10))
      .await;

    assert!(
      matches!(result, Err(ServerError::Domain(DomainError::JobNotFound))),
      "{result:?}"
    );
    assert!(storage.list(None).await?.is_empty());

    Ok(())
  }

  #[sqlx::test]
  async fn test_wrong_reserved_size_is_rejected(pool: PgPool) -> Result<(), ServerError> {
    let dir = TempDir::new()?;
    let owner = guest();
    let job = create_job(&PostgresJobRepository::new(pool.clone()), &owner).await;
    let storage = Arc::new(ObjectFileStorage::in_memory());

    let result = service(&pool, storage.clone(), UNLIMITED)
      .store(&owner, sized_file(job.id, 10), &source(&dir, 11))
      .await;

    assert!(
      matches!(result, Err(ServerError::Domain(DomainError::Internal(_)))),
      "{result:?}"
    );
    assert_eq!(count_files(&pool, job.id).await, 0);
    assert!(storage.list(None).await?.is_empty());

    Ok(())
  }

  #[tokio::test]
  async fn test_limit_errors_have_different_helpful_messages() {
    let cases: [(ServerError, StatusCode, &str); 3] = [
      (
        DomainError::OwnerQuotaExceeded.into(),
        StatusCode::CONFLICT,
        "Delete some of your files",
      ),
      (
        DomainError::GuestQuotaExceeded.into(),
        StatusCode::CONFLICT,
        "Sign in",
      ),
      (
        StorageError::Full("bucket details".to_string()).into(),
        StatusCode::INSUFFICIENT_STORAGE,
        "try again later",
      ),
    ];

    let mut messages = HashSet::new();
    for (err, status, advice) in cases {
      let response = err.into_response();
      assert_eq!(response.status(), status);
      let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
      let message = serde_json::from_slice::<ErrorBody>(&body).unwrap().message;
      assert!(message.contains(advice), "{message}");
      assert!(!message.contains("bucket details"));
      messages.insert(message);
    }
    assert_eq!(messages.len(), 3);
  }
}
