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
use crate::features::system::state::SystemState;
use crate::features::video::service::VideoService;
use crate::features::video::state::VideoState;

#[derive(Clone)]
pub struct AppState {
  pub auth_state: Arc<AuthState>,
  pub app_config: Arc<AppConfig>,
  pub video_state: Arc<VideoState>,
  pub system_state: Arc<SystemState>,
  pub storage: Arc<dyn FileStorage>,
  // Used by the binary from ticket 06 (upload and inspection) onwards
  #[allow(dead_code)]
  pub file_service: Arc<FileService>,
}

impl AppState {
  pub fn new(app_config: AppConfig, pool: PgPool) -> Result<Self, ServerError> {
    let jwt_service = JwtService::new(app_config.jwt_secret.clone())?;
    let users_repo = PostgresUserRepository::new(pool.clone());
    let email_sender = Arc::new(SmtpEmailSender::new(&app_config.smtp)?);
    let storage: Arc<dyn FileStorage> = Arc::new(ObjectFileStorage::s3(&app_config.storage)?);
    let file_service = FileService::new(
      Arc::new(PostgresFileRepository::new(pool.clone())),
      storage.clone(),
      app_config.quota,
    );
    let auth_service = AuthService::new(
      users_repo,
      jwt_service.clone(),
      email_sender,
      PasswordResetConfig {
        frontend_url: app_config.frontend_url.clone(),
        token_ttl: app_config.password_reset_ttl,
      },
    );
    Ok(Self {
      auth_state: Arc::new(AuthState {
        auth_service,
        jwt_service,
      }),
      video_state: Arc::from(VideoState {
        video_service: VideoService::new(app_config.video.max_concurrent_jobs),
      }),
      app_config: Arc::new(app_config),
      system_state: Arc::new(SystemState {
        db_pool: pool,
        rate_limiters: Arc::new(Mutex::new(vec![])),
      }),
      storage,
      file_service: Arc::new(file_service),
    })
  }
}
