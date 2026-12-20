//! Helpers for repository tests of jobs and files
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;
use video_processing_server::core::app_config::QuotaConfig;
use video_processing_server::core::session::SessionId;
use video_processing_server::features::auth::model::UserId;
use video_processing_server::features::files::model::{FileKind, NewStoredFile};
use video_processing_server::features::jobs::model::{Job, JobId, Owner};
use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};

/// Email of the user in the `create_user` fixture
#[allow(dead_code)]
pub const FIRST_EMAIL: &str = "test@test.com";
/// Email of the user in the `create_second_user` fixture
#[allow(dead_code)]
pub const SECOND_EMAIL: &str = "second@test.com";

#[allow(dead_code)]
pub async fn user(pool: &PgPool, email: &str) -> Owner {
  let id = sqlx::query_scalar!(
    r#"SELECT id as "id: UserId" FROM users WHERE email = $1"#,
    email
  )
  .fetch_one(pool)
  .await
  .unwrap();

  Owner::User(id)
}

/// A new guest with a random session id
#[allow(dead_code)]
pub fn guest() -> Owner {
  Owner::Guest(SessionId(Uuid::new_v4()))
}

#[allow(dead_code)]
pub async fn create_job(repo: &PostgresJobRepository, owner: &Owner) -> Job {
  repo.create(owner, None).await.unwrap()
}

/// Limits no test file reaches
#[allow(dead_code)]
pub const UNLIMITED: QuotaConfig = QuotaConfig {
  user_limit: i64::MAX,
  guest_limit: i64::MAX,
  guest_total_limit: i64::MAX,
};

#[allow(dead_code)]
pub fn new_file(job_id: JobId, kind: FileKind) -> NewStoredFile {
  NewStoredFile {
    job_id,
    kind,
    name: "video.mp4".to_string(),
    size_bytes: 1024,
    mime_type: "video/mp4".to_string(),
    meta: json!({ "duration_seconds": 1.5 }),
    path: format!("jobs/{job_id}/{kind}.mp4"),
  }
}

/// Name of the constraint a database error violated
#[allow(dead_code)]
pub fn constraint(err: &sqlx::Error) -> Option<String> {
  err
    .as_database_error()
    .and_then(|db| db.constraint())
    .map(str::to_string)
}

#[allow(dead_code)]
pub async fn count_files(pool: &PgPool, job_id: JobId) -> i64 {
  sqlx::query_scalar!(
    r#"SELECT COUNT(*) as "count!" FROM files WHERE job_id = $1"#,
    job_id as _
  )
  .fetch_one(pool)
  .await
  .unwrap()
}

#[allow(dead_code)]
pub async fn count_logs(pool: &PgPool, job_id: JobId) -> i64 {
  sqlx::query_scalar!(
    r#"SELECT COUNT(*) as "count!" FROM job_logs WHERE job_id = $1"#,
    job_id as _
  )
  .fetch_one(pool)
  .await
  .unwrap()
}
