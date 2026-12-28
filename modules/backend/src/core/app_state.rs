use std::sync::Arc;

use parking_lot::Mutex;
use sqlx::PgPool;

use crate::core::app_config::AppConfig;
use crate::core::email::SmtpEmailSender;
use crate::core::error::ServerError;
use crate::core::jwt::JwtService;
use crate::core::storage::{FileStorage, ObjectFileStorage};
use crate::features::auth::repository::PostgresUserRepository;
use crate::features::auth::service::{AuthService, PasswordResetConfig};
use crate::features::auth::state::AuthState;
use crate::features::files::repository::PostgresFileRepository;
use crate::features::files::service::FileService;
use crate::features::files::state::FileState;
use crate::features::jobs::cleanup::CleanupService;
use crate::features::jobs::repository::PostgresJobRepository;
use crate::features::jobs::service::JobService;
use crate::features::jobs::state::JobState;
use crate::features::system::state::SystemState;
use crate::features::video::connections::WsConnections;
use crate::features::video::service::VideoService;
use crate::features::video::state::VideoState;
use crate::features::video::worker::job_worker::JobWorker;

#[derive(Clone)]
pub struct AppState {
  pub auth_state: Arc<AuthState>,
  pub app_config: Arc<AppConfig>,
  pub video_state: Arc<VideoState>,
  pub file_state: Arc<FileState>,
  pub job_state: Arc<JobState>,
  pub system_state: Arc<SystemState>,
  pub storage: Arc<dyn FileStorage>,
}

impl AppState {
  pub fn new(app_config: AppConfig, pool: PgPool) -> Result<Self, ServerError> {
    let jwt_service = JwtService::new(app_config.jwt_secret.clone())?;
    let users_repo = PostgresUserRepository::new(pool.clone());
    let email_sender = Arc::new(SmtpEmailSender::new(&app_config.smtp)?);
    let storage: Arc<dyn FileStorage> = Arc::new(ObjectFileStorage::s3(&app_config.storage)?);
    let jobs_repo = Arc::new(PostgresJobRepository::new(pool.clone()));
    let files_repo = Arc::new(PostgresFileRepository::new(pool.clone()));
    let file_service = Arc::new(FileService::new(
      files_repo.clone(),
      storage.clone(),
      app_config.quota,
    ));
    let auth_service = AuthService::new(
      users_repo,
      jwt_service.clone(),
      email_sender,
      PasswordResetConfig {
        frontend_url: app_config.frontend_url.clone(),
        token_ttl: app_config.password_reset_ttl,
      },
    );
    let connections = Arc::new(WsConnections::default());
    let job_service = JobService::new(
      jobs_repo.clone(),
      files_repo,
      file_service.clone(),
      connections.clone(),
      app_config.guest_retention,
    );
    let video_service = VideoService::new(jobs_repo.clone(), file_service.clone());
    let cleanup = Arc::new(CleanupService::new(
      jobs_repo.clone(),
      file_service.clone(),
      app_config.storage_retention,
      app_config.guest_retention,
    ));
    let job_worker = Arc::new(JobWorker::new(
      jobs_repo,
      file_service.clone(),
      connections.clone(),
      job_service.queue_signal(),
      job_service.running_jobs(),
      app_config.video.clone(),
    ));

    Ok(Self {
      auth_state: Arc::new(AuthState {
        auth_service,
        jwt_service,
      }),
      video_state: Arc::new(VideoState {
        video_service,
        job_worker,
        connections,
      }),
      file_state: Arc::new(FileState { file_service }),
      job_state: Arc::new(JobState {
        job_service,
        cleanup,
      }),
      app_config: Arc::new(app_config),
      system_state: Arc::new(SystemState {
        db_pool: pool,
        rate_limiters: Arc::new(Mutex::new(vec![])),
      }),
      storage,
    })
  }
}
