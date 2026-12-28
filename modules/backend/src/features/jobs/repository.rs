use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tracing::error;
use uuid::Uuid;

use crate::core::error::DomainError;
use crate::features::files::model::{FileId, FileKind};
use crate::features::jobs::locks::lock_owner;
use crate::features::jobs::model::{
  Job, JobId, JobLog, JobProgress, JobStatus, JobType, NewJobLog, Owner, StatusTransition,
};

#[async_trait]
pub trait JobRepository: Send + Sync {
  /// Creates a job in `inspecting` and writes the optional first log row in the same transaction
  async fn create(&self, owner: &Owner, log: Option<NewJobLog>) -> Result<Job, DomainError>;
  async fn find(&self, owner: &Owner, id: JobId) -> Result<Option<Job>, DomainError>;
  /// One page of the owner's jobs, newest first; jobs with the same timestamp are ordered by id
  async fn list(&self, owner: &Owner, limit: i64, offset: i64) -> Result<Vec<Job>, DomainError>;
  /// Number of all jobs of the owner
  async fn count(&self, owner: &Owner) -> Result<i64, DomainError>;
  /// Applies the transition only if the job is still in `transition.from`, together with its
  /// log row. Sets `finished_at` when processing ends, and clears `started_at` of a job that goes
  /// back to the queue. Returns `false`, writing nothing, when the job is gone or in another status.
  /// Not scoped by owner: callers check ownership first, workers have none.
  async fn transition(&self, id: JobId, transition: StatusTransition) -> Result<bool, DomainError>;
  /// Moves the job of a source file from `ready` or `error` to `queued` with new `options`, and
  /// resets what is left of an earlier attempt. Fails, changing nothing, with `FileNotFound` when
  /// the owner has no such source file, `FileExpired` when the job has expired,
  /// `GuestJobLimitReached` when a guest already has an active job, and with the other `Job*`
  /// errors when the job can't be queued in its current state.
  async fn enqueue(
    &self,
    owner: &Owner,
    source_id: FileId,
    options: serde_json::Value,
  ) -> Result<Job, DomainError>;
  /// Moves the oldest queued job to `processing` for a new attempt and logs its start. Jobs that
  /// another worker is claiming are skipped. Not scoped by owner, like `transition`
  async fn claim(&self) -> Result<Option<Job>, DomainError>;
  /// Jobs of all owners in `processing`
  async fn list_processing(&self) -> Result<Vec<Job>, DomainError>;
  /// Saves the name shown to the user. Returns `false` when the job is gone.
  async fn set_file_name(&self, id: JobId, file_name: &str) -> Result<bool, DomainError>;
  /// Writes the logs in order, all or none. Fails with `JobNotFound` when the job is gone.
  async fn add_logs(&self, id: JobId, logs: &[NewJobLog]) -> Result<Vec<JobLog>, DomainError>;
  /// Logs of the job, oldest first; empty when the job doesn't belong to `owner`
  async fn list_logs(&self, owner: &Owner, id: JobId) -> Result<Vec<JobLog>, DomainError>;
  /// The last log of each of the jobs; jobs without logs or of another owner are left out
  async fn find_latest_logs(
    &self,
    owner: &Owner,
    ids: &[JobId],
  ) -> Result<Vec<JobLog>, DomainError>;
  /// Deletes the job with its files and logs. Returns `false` if there was nothing to delete.
  async fn delete(&self, owner: &Owner, id: JobId) -> Result<bool, DomainError>;
  /// Moves up to `limit` user jobs in `ready`, `done` or `error`, last changed before `before`, to
  /// `expired` and marks their files as deleted. Returns the number of jobs. Skips jobs that are
  /// locked, for example because they are being queued
  async fn expire_user_jobs(&self, before: DateTime<Utc>, limit: i64)
  -> Result<usize, DomainError>;
  /// Deletes guest jobs, with their files and logs, chosen like in `expire_user_jobs`
  async fn delete_guest_jobs(
    &self,
    before: DateTime<Utc>,
    limit: i64,
  ) -> Result<usize, DomainError>;
  /// Moves up to `limit` jobs that have been in `inspecting` since before `before` to `error`, and
  /// logs the step they stopped at with `message`. Returns their number
  async fn fail_abandoned(
    &self,
    before: DateTime<Utc>,
    limit: i64,
    message: &str,
  ) -> Result<usize, DomainError>;
}

struct JobRow {
  id: JobId,
  user_id: Option<Uuid>,
  guest_session_id: Option<Uuid>,
  status: JobStatus,
  file_name: Option<String>,
  options: Option<serde_json::Value>,
  error: Option<String>,
  attempts: i32,
  queued_at: Option<DateTime<Utc>>,
  started_at: Option<DateTime<Utc>>,
  finished_at: Option<DateTime<Utc>>,
  created_at: DateTime<Utc>,
  updated_at: DateTime<Utc>,
}

/// What decides whether a job can be queued
struct QueueCandidate {
  id: JobId,
  status: JobStatus,
  is_source_stored: bool,
}

impl TryFrom<JobRow> for Job {
  type Error = DomainError;

  fn try_from(row: JobRow) -> Result<Self, Self::Error> {
    Ok(Job {
      id: row.id,
      owner: Owner::from_columns(row.user_id, row.guest_session_id)?,
      status: row.status,
      file_name: row.file_name,
      options: row.options,
      error: row.error,
      attempts: row.attempts,
      queued_at: row.queued_at,
      started_at: row.started_at,
      finished_at: row.finished_at,
      created_at: row.created_at,
      updated_at: row.updated_at,
    })
  }
}

#[derive(Clone)]
pub struct PostgresJobRepository {
  pool: PgPool,
}

impl PostgresJobRepository {
  pub fn new(pool: PgPool) -> Self {
    Self { pool }
  }
}

#[async_trait]
impl JobRepository for PostgresJobRepository {
  async fn create(&self, owner: &Owner, log: Option<NewJobLog>) -> Result<Job, DomainError> {
    let (user_id, guest_session_id) = owner.columns();
    let mut tx = self.pool.begin().await?;

    let row = sqlx::query_as!(
      JobRow,
      r#"
        INSERT INTO jobs (user_id, guest_session_id, status)
        VALUES ($1, $2, $3)
        RETURNING id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
      "#,
      user_id,
      guest_session_id,
      JobStatus::Inspecting.as_str(),
    )
    .fetch_one(&mut *tx)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to create job"))?;

    if let Some(log) = log {
      insert_log(&mut tx, row.id, &log).await?;
    }
    tx.commit().await?;

    row.try_into()
  }

  async fn find(&self, owner: &Owner, id: JobId) -> Result<Option<Job>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();

    let row = sqlx::query_as!(
      JobRow,
      r#"
        SELECT id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
        FROM jobs
        WHERE id = $1 AND (user_id = $2 OR guest_session_id = $3)
      "#,
      id as _,
      user_id,
      guest_session_id,
    )
    .fetch_optional(&self.pool)
    .await
    .inspect_err(|err| error!(job_id = %id, error = %err, "Failed to find job"))?;

    row.map(Job::try_from).transpose()
  }

  async fn list(&self, owner: &Owner, limit: i64, offset: i64) -> Result<Vec<Job>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();

    let rows = sqlx::query_as!(
      JobRow,
      r#"
        SELECT id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
        FROM jobs
        WHERE user_id = $1 OR guest_session_id = $2
        ORDER BY created_at DESC, id
        LIMIT $3 OFFSET $4
      "#,
      user_id,
      guest_session_id,
      limit,
      offset,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(%owner, error = %err, "Failed to list jobs"))?;

    rows.into_iter().map(Job::try_from).collect()
  }

  async fn count(&self, owner: &Owner) -> Result<i64, DomainError> {
    let (user_id, guest_session_id) = owner.columns();

    let total = sqlx::query_scalar!(
      r#"SELECT COUNT(*) as "total!" FROM jobs WHERE user_id = $1 OR guest_session_id = $2"#,
      user_id,
      guest_session_id,
    )
    .fetch_one(&self.pool)
    .await
    .inspect_err(|err| error!(%owner, error = %err, "Failed to count jobs"))?;

    Ok(total)
  }

  async fn transition(&self, id: JobId, transition: StatusTransition) -> Result<bool, DomainError> {
    let error_message = match transition.to {
      JobStatus::Error => transition.error,
      _ => None,
    };
    let mut tx = self.pool.begin().await?;

    let updated = sqlx::query_scalar!(
      r#"
        UPDATE jobs
        SET status = $1, error = $2, updated_at = NOW(),
          started_at = CASE WHEN $1 = 'queued' THEN NULL ELSE started_at END,
          finished_at = CASE
            WHEN status = 'processing' AND $1 IN ('done', 'error') THEN NOW()
            ELSE finished_at
          END
        WHERE id = $3 AND status = $4
        RETURNING id as "id: JobId"
      "#,
      transition.to.as_str(),
      error_message,
      id as _,
      transition.from.as_str(),
    )
    .fetch_optional(&mut *tx)
    .await
    .inspect_err(|err| error!(job_id = %id, error = %err, "Failed to update job status"))?;

    if updated.is_none() {
      return Ok(false);
    }
    if let Some(log) = transition.log {
      insert_log(&mut tx, id, &log).await?;
    }
    tx.commit().await?;

    Ok(true)
  }

  async fn enqueue(
    &self,
    owner: &Owner,
    source_id: FileId,
    options: serde_json::Value,
  ) -> Result<Job, DomainError> {
    let (user_id, guest_session_id) = owner.columns();
    let is_guest = matches!(owner, Owner::Guest(_));
    let mut tx = self.pool.begin().await?;

    // Parallel requests of a guest could otherwise both find no active job
    if is_guest {
      lock_owner(&mut tx, owner).await?;
    }

    // The row lock makes a parallel request for the same job wait and then see it as queued
    let job = sqlx::query_as!(
      QueueCandidate,
      r#"
        SELECT jobs.id as "id: JobId", jobs.status as "status: JobStatus",
          (files.stored_at IS NOT NULL AND files.deleted_at IS NULL) as "is_source_stored!"
        FROM files
        JOIN jobs ON jobs.id = files.job_id
        WHERE files.id = $1 AND files.kind = $2
          AND (jobs.user_id = $3 OR jobs.guest_session_id = $4)
        FOR UPDATE OF jobs
      "#,
      source_id as _,
      FileKind::Source.as_str(),
      user_id,
      guest_session_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .inspect_err(|err| error!(file_id = %source_id, error = %err, "Failed to find job to queue"))?
    .ok_or(DomainError::FileNotFound)?;

    match job.status {
      JobStatus::Ready | JobStatus::Error => {}
      JobStatus::Inspecting => return Err(DomainError::JobNotReady),
      JobStatus::Queued | JobStatus::Processing => return Err(DomainError::JobAlreadyQueued),
      JobStatus::Done => return Err(DomainError::JobAlreadyDone),
      JobStatus::Expired => return Err(DomainError::FileExpired),
    }
    if !job.is_source_stored {
      return Err(DomainError::JobSourceMissing);
    }
    if is_guest && has_active_job(&mut tx, owner).await? {
      return Err(DomainError::GuestJobLimitReached);
    }

    let row = sqlx::query_as!(
      JobRow,
      r#"
        UPDATE jobs
        SET status = $1, options = $2, error = NULL, attempts = 0, queued_at = NOW(),
          started_at = NULL, finished_at = NULL, updated_at = NOW()
        WHERE id = $3 AND status IN ($4, $5)
        RETURNING id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
      "#,
      JobStatus::Queued.as_str(),
      options,
      job.id as _,
      JobStatus::Ready.as_str(),
      JobStatus::Error.as_str(),
    )
    .fetch_optional(&mut *tx)
    .await
    .inspect_err(|err| error!(job_id = %job.id, error = %err, "Failed to queue job"))?
    .ok_or(DomainError::JobAlreadyQueued)?;
    tx.commit().await?;

    row.try_into()
  }

  async fn claim(&self) -> Result<Option<Job>, DomainError> {
    let mut tx = self.pool.begin().await?;

    let row = sqlx::query_as!(
      JobRow,
      r#"
        UPDATE jobs
        SET status = $1, started_at = NOW(), attempts = attempts + 1, updated_at = NOW()
        WHERE id = (
          SELECT id FROM jobs
          WHERE status = 'queued'
          ORDER BY queued_at, id
          LIMIT 1
          FOR UPDATE SKIP LOCKED
        )
        RETURNING id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
      "#,
      JobStatus::Processing.as_str(),
    )
    .fetch_optional(&mut *tx)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to claim job"))?;
    let Some(row) = row else {
      return Ok(None);
    };

    let start = NewJobLog::new(JobType::Processing, JobProgress::Start);
    insert_log(&mut tx, row.id, &start).await?;
    let job = row.try_into()?;
    tx.commit().await?;

    Ok(Some(job))
  }

  async fn list_processing(&self) -> Result<Vec<Job>, DomainError> {
    let rows = sqlx::query_as!(
      JobRow,
      r#"
        SELECT id as "id: JobId", user_id, guest_session_id, status as "status: JobStatus",
          file_name, options, error, attempts, queued_at, started_at, finished_at, created_at,
          updated_at
        FROM jobs
        WHERE status = $1
        ORDER BY queued_at, id
      "#,
      JobStatus::Processing.as_str(),
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to list jobs in processing"))?;

    rows.into_iter().map(Job::try_from).collect()
  }

  async fn set_file_name(&self, id: JobId, file_name: &str) -> Result<bool, DomainError> {
    let updated = sqlx::query_scalar!(
      r#"UPDATE jobs SET file_name = $1 WHERE id = $2 RETURNING id as "id: JobId""#,
      file_name,
      id as _,
    )
    .fetch_optional(&self.pool)
    .await
    .inspect_err(|err| error!(job_id = %id, error = %err, "Failed to save job file name"))?;

    Ok(updated.is_some())
  }

  async fn add_logs(&self, id: JobId, logs: &[NewJobLog]) -> Result<Vec<JobLog>, DomainError> {
    let mut rows = Vec::with_capacity(logs.len());
    let mut tx = self.pool.begin().await?;
    for log in logs {
      rows.push(insert_log(&mut tx, id, log).await?);
    }
    tx.commit().await?;

    Ok(rows)
  }

  async fn list_logs(&self, owner: &Owner, id: JobId) -> Result<Vec<JobLog>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();

    let rows = sqlx::query_as!(
      JobLog,
      r#"
        SELECT job_logs.id, job_logs.job_id as "job_id: JobId",
          job_logs.type as "job_type: JobType", job_logs.progress as "progress: JobProgress",
          job_logs.details, job_logs.created_at
        FROM job_logs
        JOIN jobs ON jobs.id = job_logs.job_id
        WHERE job_logs.job_id = $1 AND (jobs.user_id = $2 OR jobs.guest_session_id = $3)
        ORDER BY job_logs.id
      "#,
      id as _,
      user_id,
      guest_session_id,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(job_id = %id, error = %err, "Failed to list job logs"))?;

    Ok(rows)
  }

  async fn find_latest_logs(
    &self,
    owner: &Owner,
    ids: &[JobId],
  ) -> Result<Vec<JobLog>, DomainError> {
    let (user_id, guest_session_id) = owner.columns();
    let ids: Vec<Uuid> = ids.iter().map(|id| id.0).collect();

    // Reads one index entry per job, however long its history is
    let rows = sqlx::query_as!(
      JobLog,
      r#"
        SELECT latest.id, latest.job_id as "job_id: JobId", latest.type as "job_type: JobType",
          latest.progress as "progress: JobProgress", latest.details, latest.created_at
        FROM jobs
        CROSS JOIN LATERAL (
          SELECT * FROM job_logs WHERE job_id = jobs.id ORDER BY id DESC LIMIT 1
        ) latest
        WHERE jobs.id = ANY($1) AND (jobs.user_id = $2 OR jobs.guest_session_id = $3)
      "#,
      &ids,
      user_id,
      guest_session_id,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(%owner, error = %err, "Failed to find latest job logs"))?;

    Ok(rows)
  }

  async fn delete(&self, owner: &Owner, id: JobId) -> Result<bool, DomainError> {
    let (user_id, guest_session_id) = owner.columns();

    let deleted = sqlx::query_scalar!(
      r#"
        DELETE FROM jobs
        WHERE id = $1 AND (user_id = $2 OR guest_session_id = $3)
        RETURNING id as "id: JobId"
      "#,
      id as _,
      user_id,
      guest_session_id,
    )
    .fetch_optional(&self.pool)
    .await
    .inspect_err(|err| error!(job_id = %id, error = %err, "Failed to delete job"))?;

    Ok(deleted.is_some())
  }

  async fn expire_user_jobs(
    &self,
    before: DateTime<Utc>,
    limit: i64,
  ) -> Result<usize, DomainError> {
    // `ARRAY` makes Postgres run the locking subquery once, otherwise it could exceed the limit
    let expired = sqlx::query_scalar!(
      r#"
        WITH expired AS (
          UPDATE jobs
          SET status = 'expired', error = NULL, updated_at = NOW()
          WHERE id = ANY(ARRAY(
            SELECT id FROM jobs
            WHERE user_id IS NOT NULL AND status IN ('ready', 'done', 'error') AND updated_at < $1
            ORDER BY updated_at
            LIMIT $2
            FOR UPDATE SKIP LOCKED
          ))
          RETURNING id
        ), deleted_files AS (
          UPDATE files
          SET deleted_at = NOW()
          FROM expired
          WHERE files.job_id = expired.id AND files.deleted_at IS NULL
        )
        SELECT id as "id: JobId" FROM expired
      "#,
      before,
      limit,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to expire user jobs"))?;

    Ok(expired.len())
  }

  async fn delete_guest_jobs(
    &self,
    before: DateTime<Utc>,
    limit: i64,
  ) -> Result<usize, DomainError> {
    let deleted = sqlx::query_scalar!(
      r#"
        DELETE FROM jobs
        WHERE id = ANY(ARRAY(
          SELECT id FROM jobs
          WHERE guest_session_id IS NOT NULL AND status IN ('ready', 'done', 'error')
            AND updated_at < $1
          ORDER BY updated_at
          LIMIT $2
          FOR UPDATE SKIP LOCKED
        ))
        RETURNING id as "id: JobId"
      "#,
      before,
      limit,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to delete old guest jobs"))?;

    Ok(deleted.len())
  }

  async fn fail_abandoned(
    &self,
    before: DateTime<Utc>,
    limit: i64,
    message: &str,
  ) -> Result<usize, DomainError> {
    // The last log is the start of the step that never finished
    let failed = sqlx::query_scalar!(
      r#"
        WITH failed AS (
          UPDATE jobs
          SET status = 'error', error = $3, updated_at = NOW()
          WHERE id = ANY(ARRAY(
            SELECT id FROM jobs
            WHERE status = 'inspecting' AND updated_at < $1
            ORDER BY updated_at
            LIMIT $2
            FOR UPDATE SKIP LOCKED
          ))
          RETURNING id
        )
        INSERT INTO job_logs (job_id, type, progress, details)
        SELECT failed.id,
          COALESCE(
            (SELECT type FROM job_logs WHERE job_id = failed.id ORDER BY id DESC LIMIT 1),
            'inspection'
          ),
          'error', $3
        FROM failed
        RETURNING job_id as "job_id: JobId"
      "#,
      before,
      limit,
      message,
    )
    .fetch_all(&self.pool)
    .await
    .inspect_err(|err| error!(error = %err, "Failed to fail abandoned uploads"))?;

    Ok(failed.len())
  }
}

/// Whether the owner has a job that is queued or being processed
async fn has_active_job(
  tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
  owner: &Owner,
) -> Result<bool, DomainError> {
  let (user_id, guest_session_id) = owner.columns();

  let is_active = sqlx::query_scalar!(
    r#"
      SELECT EXISTS (
        SELECT 1 FROM jobs
        WHERE (user_id = $1 OR guest_session_id = $2) AND status IN ($3, $4)
      ) as "is_active!"
    "#,
    user_id,
    guest_session_id,
    JobStatus::Queued.as_str(),
    JobStatus::Processing.as_str(),
  )
  .fetch_one(&mut **tx)
  .await
  .inspect_err(|err| error!(%owner, error = %err, "Failed to look for active jobs"))?;

  Ok(is_active)
}

async fn insert_log(
  tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
  id: JobId,
  log: &NewJobLog,
) -> Result<JobLog, DomainError> {
  let row = sqlx::query_as!(
    JobLog,
    r#"
      INSERT INTO job_logs (job_id, type, progress, details)
      VALUES ($1, $2, $3, $4)
      RETURNING id, job_id as "job_id: JobId", type as "job_type: JobType",
        progress as "progress: JobProgress", details, created_at
    "#,
    id as _,
    log.job_type.as_str(),
    log.progress.as_str(),
    log.details,
  )
  .fetch_one(&mut **tx)
  .await
  .map_err(|err| {
    let is_job_missing = err
      .as_database_error()
      .is_some_and(|db| db.is_foreign_key_violation());
    if is_job_missing {
      return DomainError::JobNotFound;
    }
    error!(job_id = %id, error = %err, "Failed to write job log");
    DomainError::SqlxError(err)
  })?;

  Ok(row)
}
