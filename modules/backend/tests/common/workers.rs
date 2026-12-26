//! Runs workers on demand, so that tests don't depend on timing
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use video_processing_server::core::app_config::{AppConfig, QuotaConfig, VideoConfig};
use video_processing_server::core::storage::FileStorage;
use video_processing_server::features::files::model::{FileKind, NewStoredFile, object_key};
use video_processing_server::features::files::repository::PostgresFileRepository;
use video_processing_server::features::files::service::FileService;
use video_processing_server::features::jobs::model::{Job, JobId, JobStatus, Owner};
use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};
use video_processing_server::features::jobs::running::RunningJobs;
use video_processing_server::features::video::progress::{JobUpdate, ProgressReporter};
use video_processing_server::features::video::worker::job_worker::JobWorker;

use super::repositories::{UNLIMITED, create_job};

type OnUpdate = Box<dyn Fn(&JobUpdate) + Send + Sync>;

/// Keeps every update and passes it to a callback
pub struct Updates {
  pub all: Mutex<Vec<(Owner, JobUpdate)>>,
  on_update: OnUpdate,
}

impl ProgressReporter for Updates {
  fn report_progress(&self, owner: &Owner, update: JobUpdate) {
    self.report_status(owner, update);
  }

  fn report_status(&self, owner: &Owner, update: JobUpdate) {
    (self.on_update)(&update);
    self.all.lock().push((owner.clone(), update));
  }
}

/// Everything a worker needs; change the fields before `build`
pub struct WorkerSetup {
  pub pool: PgPool,
  pub storage: Arc<dyn FileStorage>,
  pub quota: QuotaConfig,
  pub config: VideoConfig,
  pub on_update: OnUpdate,
  pub running: Arc<RunningJobs>,
}

impl WorkerSetup {
  #[allow(dead_code)]
  pub fn new(pool: &PgPool, storage: Arc<dyn FileStorage>) -> Self {
    Self {
      pool: pool.clone(),
      storage,
      quota: UNLIMITED,
      config: AppConfig::from_env().unwrap().video,
      on_update: Box::new(|_| {}),
      running: Arc::new(RunningJobs::default()),
    }
  }

  #[allow(dead_code)]
  pub fn build(self) -> (Arc<JobWorker>, Arc<Updates>) {
    let updates = Arc::new(Updates {
      all: Mutex::new(vec![]),
      on_update: self.on_update,
    });
    let files = FileService::new(
      Arc::new(PostgresFileRepository::new(self.pool.clone())),
      self.storage,
      self.quota,
    );
    let worker = JobWorker::new(
      Arc::new(PostgresJobRepository::new(self.pool)),
      Arc::new(files),
      updates.clone(),
      Arc::new(Notify::new()),
      self.running,
      self.config,
    );

    (Arc::new(worker), updates)
  }

  /// Processes the oldest queued job to the end
  #[allow(dead_code)]
  pub async fn run_next(self) -> Option<JobId> {
    let (worker, _) = self.build();
    worker.run_next(&CancellationToken::new()).await.unwrap()
  }
}

#[allow(dead_code)]
pub fn x264_options() -> Value {
  json!({
    "operation": "compress", "codec": "libx264", "preset": "superfast", "quality": "28",
    "format": "mp4",
  })
}

/// A queued job of `owner` whose source is stored
#[allow(dead_code)]
pub async fn queue_job(
  pool: &PgPool,
  storage: &Arc<dyn FileStorage>,
  owner: &Owner,
  content: &[u8],
  options: Value,
) -> JobId {
  let jobs = PostgresJobRepository::new(pool.clone());
  let job = create_job(&jobs, owner).await;
  jobs.set_file_name(job.id, "clip.mp4").await.unwrap();

  let dir = TempDir::new().unwrap();
  let path = dir.path().join("source.mp4");
  std::fs::write(&path, content).unwrap();
  let source = NewStoredFile {
    job_id: job.id,
    kind: FileKind::Source,
    name: "clip.mp4".to_string(),
    size_bytes: content.len() as i64,
    mime_type: "video/mp4".to_string(),
    meta: json!({
      "duration_seconds": 1.0, "file_size_bytes": content.len(), "video_streams": [],
      "audio_streams": [],
    }),
    path: object_key(job.id, FileKind::Source, "mp4"),
  };
  let files = FileService::new(
    Arc::new(PostgresFileRepository::new(pool.clone())),
    storage.clone(),
    UNLIMITED,
  );
  let file = files.store(owner, source, &path).await.unwrap();

  sqlx::query_scalar!(
    "UPDATE jobs SET status = 'ready' WHERE id = $1 RETURNING status",
    job.id as _
  )
  .fetch_one(pool)
  .await
  .unwrap();

  jobs.enqueue(owner, file.id, options).await.unwrap().id
}

#[allow(dead_code)]
pub async fn get_job(pool: &PgPool, owner: &Owner, id: JobId) -> Job {
  PostgresJobRepository::new(pool.clone())
    .find(owner, id)
    .await
    .unwrap()
    .unwrap()
}

/// Puts a job in `processing` as if the server had died during that attempt
#[allow(dead_code)]
pub async fn set_interrupted(pool: &PgPool, id: JobId, attempts: i32) {
  sqlx::query_scalar!(
    "UPDATE jobs SET status = $1, attempts = $2, started_at = NOW() WHERE id = $3 RETURNING id",
    JobStatus::Processing.as_str(),
    attempts,
    id as _
  )
  .fetch_one(pool)
  .await
  .unwrap();
}

/// Waits until `check` holds, for tests with background workers
#[allow(dead_code)]
pub async fn wait_until<F, Fut>(check: F)
where
  F: Fn() -> Fut,
  Fut: Future<Output = bool>,
{
  let poll = async {
    while !check().await {
      tokio::time::sleep(Duration::from_millis(20)).await;
    }
  };
  tokio::time::timeout(Duration::from_secs(30), poll)
    .await
    .expect("condition isn't met in time");
}
