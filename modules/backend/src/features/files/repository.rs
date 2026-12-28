use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use tracing::error;
use uuid::Uuid;

use crate::core::app_config::QuotaConfig;
use crate::core::error::DomainError;
use crate::features::files::constants::FILES_JOB_KIND_CONSTRAINT;
use crate::features::files::model::{FileId, FileKind, NewStoredFile, StoredFile, object_job_id};
use crate::features::jobs::locks::{lock_guest_total, lock_owner};
use crate::features::jobs::model::{JobId, Owner};

#[async_trait]
pub trait FileRepository: Send + Sync {
  /// Inserts a reservation (`stored_at` unset) with the owner copied from the job, if it fits the
  /// owner's limit and, for guests, the limit of all guests together. Parallel calls can't exceed
  /// either limit. Returns `None` when the job doesn't exist or doesn't belong to `owner`.
  async fn reserve(
    &self,
    owner: &Owner,
    file: NewStoredFile,
    quota: &QuotaConfig,
  ) -> Result<Option<StoredFile>, DomainError>;
  /// Fails with the same quota errors as `reserve` when there is no space left at all. Only a
  /// quick check before work starts: it takes no lock and reserves nothing.
  async fn check_space(&self, owner: &Owner, quota: &QuotaConfig) -> Result<(), DomainError>;
  /// Confirms a reservation once its object is stored. Returns `false` if the row is gone.
  async fn mark_stored(&self, id: FileId) -> Result<bool, DomainError>;
  /// Files of all the given jobs, reservations and deleted files included; the source of a job comes
  /// before its output. Files of another owner are left out.
  async fn find_for_jobs(
    &self,
    owner: &Owner,
    job_ids: &[JobId],
  ) -> Result<Vec<StoredFile>, DomainError>;
  /// Removes a row, for example a reservation whose upload failed
  async fn delete(&self, id: FileId) -> Result<bool, DomainError>;
  /// Removes reservations made before `before`, unless their job is being processed. Returns their
  /// number
  async fn delete_stale_reservations(&self, before: DateTime<Utc>) -> Result<usize, DomainError>;
  /// Those of the object keys that no file uses: there is no row, or it is marked as deleted. Leaves
  /// out keys of active jobs, which may be about to store an object there
  async fn find_orphaned(&self, keys: &[String]) -> Result<Vec<String>, DomainError>;
}

struct FileRow {
  id: FileId,
  user_id: Option<Uuid>,
  guest_session_id: Option<Uuid>,
  job_id: JobId,
  kind: FileKind,
  name: String,
  size_bytes: i64,
  mime_type: String,
  meta: serde_json::Value,
  path: String,
  stored_at: Option<DateTime<Utc>>,
  deleted_at: Option<DateTime<Utc>>,
  created_at: DateTime<Utc>,
}

impl TryFrom<FileRow> for StoredFile {
  type Error = DomainError;

  fn try_from(row: FileRow) -> Result<Self, Self::Error> {
    Ok(StoredFile {
      id: row.id,
      owner: Owner::from_columns(row.user_id, row.guest_session_id)?,
      job_id: row.job_id,
      kind: row.kind,
      name: row.name,
      size_bytes: row.size_bytes,
      mime_type: row.mime_type,
      meta: row.meta,
      path: row.path,
      stored_at: row.stored_at,
      deleted_at: row.deleted_at,
      created_at: row.created_at,
    })
  }
}

#[derive(Clone)]
pub struct PostgresFileRepository {
  pool: PgPool,
}

impl PostgresFileRepository {
  pub fn new(pool: PgPool) -> Self {
    Self { pool }
  }
}

#[async_trait]
impl FileRepository for PostgresFileRepository {
  async fn reserve(
    &self,
    owner: &Owner,
    file: NewStoredFile,
    quota: &QuotaConfig,
  ) -> Result<Option<StoredFile>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();
    let mut tx = self.pool.begin().await?;

    // Each sum runs after its lock as a separate statement, so it sees what the previous holder
    // committed
    lock_owner(&mut tx, owner).await?;
    ensure_fits_owner(&mut tx, owner, file.size_bytes, quota).await?;
    if matches!(owner, Owner::Guest(_)) {
      lock_guest_total(&mut tx).await?;
      ensure_fits_guest_total(&mut tx, file.size_bytes, quota).await?;
    }

    let row = sqlx::query_as!(
      FileRow,
      r#"
        INSERT INTO files (user_id, guest_session_id, job_id, kind, name, size_bytes, mime_type,
          meta, path)
        SELECT jobs.user_id, jobs.guest_session_id, jobs.id, $1, $2, $3, $4, $5, $6
        FROM jobs
        WHERE jobs.id = $7 AND (jobs.user_id = $8 OR jobs.guest_session_id = $9)
        RETURNING id as "id: FileId", user_id, guest_session_id, job_id as "job_id: JobId",
          kind as "kind: FileKind", name, size_bytes, mime_type, meta, path, stored_at,
          deleted_at, created_at
      "#,
      file.kind.as_str(),
      file.name,
      file.size_bytes,
      file.mime_type,
      file.meta,
      file.path,
      file.job_id as _,
      user_id,
      guest_session_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .or_else(|err| {
      let db_error = err.as_database_error();
      if db_error.and_then(|db| db.constraint()) == Some(FILES_JOB_KIND_CONSTRAINT) {
        return Err(DomainError::FileAlreadyExists);
      }
      // The job was found, but its deletion was committed before the insert
      if db_error.is_some_and(|db| db.is_foreign_key_violation()) {
        return Ok(None);
      }
      error!(job_id = %file.job_id, error = %err, "Failed to create file");
      Err(DomainError::SqlxError(err))
    })?;
    if row.is_none() {
      return Ok(None);
    }
    tx.commit().await?;

    row.map(StoredFile::try_from).transpose()
  }

  async fn check_space(&self, owner: &Owner, quota: &QuotaConfig) -> Result<(), DomainError> {
    let mut conn = self.pool.acquire().await?;
    // No space left means that not even one byte fits
    ensure_fits_owner(&mut conn, owner, 1, quota).await?;
    if matches!(owner, Owner::Guest(_)) {
      ensure_fits_guest_total(&mut conn, 1, quota).await?;
    }

    Ok(())
  }

  async fn mark_stored(&self, id: FileId) -> Result<bool, DomainError> {
    let updated = sqlx::query_scalar!(
      r#"
        UPDATE files
        SET stored_at = NOW()
        WHERE id = $1 AND stored_at IS NULL AND deleted_at IS NULL
        RETURNING id as "id: FileId"
      "#,
      id as _,
    )
    .fetch_optional(&self.pool)
    .await
    .inspect_err(|err| error!(file_id = %id, error = %err, "Failed to confirm stored file"))?;

    Ok(updated.is_some())
  }

  async fn find_for_jobs(
    &self,
    owner: &Owner,
    job_ids: &[JobId],
  ) -> Result<Vec<StoredFile>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();
    let job_ids: Vec<Uuid> = job_ids.iter().map(|id| id.0).collect();

    let rows = sqlx::query_as!(
      FileRow,
      r#"
        SELECT id as "id: FileId", user_id, guest_session_id, job_id as "job_id: JobId",
          kind as "kind: FileKind", name, size_bytes, mime_type, meta, path, stored_at,
          deleted_at, created_at
        FROM files
        WHERE job_id = ANY($1) AND (user_id = $2 OR guest_session_id = $3)
        ORDER BY job_id, kind DESC
      "#,
      &job_ids,
      user_id,
      guest_session_id,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(%owner, error = %err, "Failed to find job files"))?;

    rows.into_iter().map(StoredFile::try_from).collect()
  }

  async fn delete(&self, id: FileId) -> Result<bool, DomainError> {
    let deleted = sqlx::query_scalar!(
      r#"DELETE FROM files WHERE id = $1 RETURNING id as "id: FileId""#,
      id as _,
    )
    .fetch_optional(&self.pool)
    .await
    .inspect_err(|err| error!(file_id = %id, error = %err, "Failed to delete file"))?;

    Ok(deleted.is_some())
  }

  async fn delete_stale_reservations(&self, before: DateTime<Utc>) -> Result<usize, DomainError> {
    let deleted = sqlx::query_scalar!(
      r#"
        DELETE FROM files
        USING jobs
        WHERE jobs.id = files.job_id AND files.stored_at IS NULL AND files.created_at < $1
          AND jobs.status <> 'processing'
        RETURNING files.id as "id: FileId"
      "#,
      before,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to delete stale reservations"))?;

    Ok(deleted.len())
  }

  async fn find_orphaned(&self, keys: &[String]) -> Result<Vec<String>, DomainError> {
    let job_ids: Vec<Option<Uuid>> = keys
      .iter()
      .map(|key| object_job_id(key).map(|id| id.0))
      .collect();

    let orphaned = sqlx::query_scalar!(
      r#"
        SELECT object.key as "key!"
        FROM UNNEST($1::text[], $2::uuid[]) AS object (key, job_id)
        WHERE NOT EXISTS (
            SELECT 1 FROM files WHERE files.path = object.key AND files.deleted_at IS NULL
          )
          AND NOT EXISTS (
            SELECT 1 FROM jobs
            WHERE jobs.id = object.job_id AND jobs.status IN ('inspecting', 'queued', 'processing')
          )
      "#,
      keys,
      &job_ids as _,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to find orphaned objects"))?;

    Ok(orphaned)
  }
}

async fn ensure_fits_owner(
  conn: &mut PgConnection,
  owner: &Owner,
  size_bytes: i64,
  quota: &QuotaConfig,
) -> Result<(), DomainError> {
  let limit = match owner {
    Owner::User(_) => quota.user_limit,
    Owner::Guest(_) => quota.guest_limit,
  };
  if size_bytes > limit - owner_usage(conn, owner).await? {
    return Err(DomainError::OwnerQuotaExceeded);
  }

  Ok(())
}

async fn ensure_fits_guest_total(
  conn: &mut PgConnection,
  size_bytes: i64,
  quota: &QuotaConfig,
) -> Result<(), DomainError> {
  if size_bytes > quota.guest_total_limit - guest_total_usage(conn).await? {
    return Err(DomainError::GuestQuotaExceeded);
  }

  Ok(())
}

/// Bytes of all files of the owner that aren't deleted, reservations included
async fn owner_usage(conn: &mut PgConnection, owner: &Owner) -> Result<i64, DomainError> {
  let (user_id, guest_session_id) = owner.columns();

  let used = sqlx::query_scalar!(
    r#"
      SELECT COALESCE(SUM(size_bytes), 0)::BIGINT as "used!"
      FROM files
      WHERE (user_id = $1 OR guest_session_id = $2) AND deleted_at IS NULL
    "#,
    user_id,
    guest_session_id,
  )
  .fetch_one(conn)
  .await
  .inspect_err(|err| error!(%owner, error = %err, "Failed to read storage usage"))?;

  Ok(used)
}

/// Same as `owner_usage`, for all guests together
async fn guest_total_usage(conn: &mut PgConnection) -> Result<i64, DomainError> {
  let used = sqlx::query_scalar!(
    r#"
      SELECT COALESCE(SUM(size_bytes), 0)::BIGINT as "used!"
      FROM files
      WHERE guest_session_id IS NOT NULL AND deleted_at IS NULL
    "#,
  )
  .fetch_one(conn)
  .await
  .inspect_err(|err| error!(error = %err, "Failed to read guest storage usage"))?;

  Ok(used)
}
