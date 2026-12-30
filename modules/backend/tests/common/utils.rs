use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum_test::TestServer;
use cookie::CookieJar;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sqlx::PgPool;
use video_processing_server::core::app_config::AppConfig;
use video_processing_server::core::app_state::AppState;
use video_processing_server::core::email::MockEmailSender;
use video_processing_server::core::error::ServerError;
use video_processing_server::core::jwt::{Claims, JwtService};
use video_processing_server::core::session::build_session_store;
use video_processing_server::core::storage::{FileStorage, ObjectFileStorage};
use video_processing_server::features::auth::dto::{AuthRequest, AuthResponse};
use video_processing_server::features::auth::repository::PostgresUserRepository;
use video_processing_server::features::auth::service::{AuthService, PasswordResetConfig};
use video_processing_server::features::auth::state::AuthState;
use video_processing_server::features::files::repository::PostgresFileRepository;
use video_processing_server::features::files::service::FileService;
use video_processing_server::features::files::state::FileState;
use video_processing_server::features::jobs::cleanup::CleanupService;
use video_processing_server::features::jobs::model::Owner;
use video_processing_server::features::jobs::repository::PostgresJobRepository;
use video_processing_server::features::jobs::service::JobService;
use video_processing_server::features::jobs::state::JobState;
use video_processing_server::features::system::state::SystemState;
use video_processing_server::features::video::connections::WsConnections;
use video_processing_server::features::video::service::VideoService;
use video_processing_server::features::video::state::VideoState;
use video_processing_server::features::video::worker::job_worker::JobWorker;
use video_processing_server::router::{build_router, routes};

use super::constants::MOCK_SESSION_ID;
use super::repositories::{FIRST_EMAIL, user};

#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_router(pool: PgPool) -> Result<Router, ServerError> {
  let (router, _) = setup_router_with_email(pool).await?;

  Ok(router)
}

#[allow(dead_code)]
pub async fn setup_server(pool: PgPool) -> Result<TestServer, ServerError> {
  Ok(TestServer::new(setup_router(pool).await?))
}

/// Same as `setup_router`, also returns the email sender capturing sent emails
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_router_with_email(
  pool: PgPool,
) -> Result<(Router, MockEmailSender), ServerError> {
  let (router, _, email_sender) = build_test_app(
    pool,
    AppConfig::from_env()?,
    Arc::new(ObjectFileStorage::in_memory()),
  )
  .await?;

  Ok((router, email_sender))
}

/// Same as `setup_router`, also returns the state, to run the job worker and send job updates
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_app(pool: PgPool) -> Result<(Router, AppState), ServerError> {
  setup_app_with_storage(pool, Arc::new(ObjectFileStorage::in_memory())).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_app_with_storage(
  pool: PgPool,
  storage: Arc<dyn FileStorage>,
) -> Result<(Router, AppState), ServerError> {
  let (router, app_state, _) = build_test_app(pool, AppConfig::from_env()?, storage).await?;

  Ok((router, app_state))
}

/// Same as `setup_router`, with the given config instead of the one from the environment
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_router_with_config(
  pool: PgPool,
  app_config: AppConfig,
) -> Result<Router, ServerError> {
  let storage = Arc::new(ObjectFileStorage::in_memory());
  let (router, _, _) = build_test_app(pool, app_config, storage).await?;

  Ok(router)
}

/// Same as `setup_router`, with the given file storage instead of the in-memory one
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_router_with_storage(
  pool: PgPool,
  storage: Arc<dyn FileStorage>,
) -> Result<Router, ServerError> {
  let (router, _, _) = build_test_app(pool, AppConfig::from_env()?, storage).await?;

  Ok(router)
}

#[cfg(test)]
#[allow(dead_code)]
async fn build_test_app(
  pool: PgPool,
  app_config: AppConfig,
  storage: Arc<dyn FileStorage>,
) -> Result<(Router, AppState, MockEmailSender), ServerError> {
  let session_store = build_session_store(pool.clone(), &app_config).await?;

  let email_sender = MockEmailSender::default();
  let jwt_service = JwtService::new(app_config.jwt_secret.clone())?;
  let users_repo = PostgresUserRepository::new(pool.clone());
  let auth_service = AuthService::new(
    users_repo,
    jwt_service.clone(),
    Arc::new(email_sender.clone()),
    PasswordResetConfig {
      frontend_url: app_config.frontend_url.clone(),
      token_ttl: app_config.password_reset_ttl,
    },
  );
  let jobs_repo = Arc::new(PostgresJobRepository::new(pool.clone()));
  let files_repo = Arc::new(PostgresFileRepository::new(pool.clone()));
  let file_service = Arc::new(FileService::new(
    files_repo.clone(),
    storage.clone(),
    app_config.quota,
  ));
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
  // Not started: tests run it on demand, or build their own with `common/workers.rs`
  let job_worker = Arc::new(JobWorker::new(
    jobs_repo,
    file_service.clone(),
    connections.clone(),
    job_service.queue_signal(),
    job_service.running_jobs(),
    app_config.video.clone(),
  ));
  let app_state = AppState {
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
  };

  let router = build_router(app_state.clone(), session_store)?;

  Ok((router, app_state, email_sender))
}

#[cfg(test)]
#[allow(dead_code)]
pub fn with_base_route(path: &str) -> String {
  format!("/api/{}", path.strip_prefix("/").unwrap())
}

/// Body of `POST /video/jobs` with valid options
#[cfg(test)]
#[allow(dead_code)]
pub fn processing_payload(file_id: &str) -> Value {
  json!({
    "file_id": file_id,
    "operation": "compress",
    "codec": "libx264",
    "preset": "medium",
    "quality": "23",
    "format": "mp4",
  })
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn get_authorization_token(server: &TestServer) -> String {
  get_authorization_token_of(server, FIRST_EMAIL).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn get_authorization_token_of(server: &TestServer, email: &str) -> String {
  let authentication_request = AuthRequest {
    email: email.into(),
    password: "Testtest1!".into(),
  };

  let response = server
    .post(&with_base_route(routes::LOGIN))
    .add_header("X-Forwarded-For", "127.0.0.1")
    .json(&json!(authentication_request))
    .expect_success()
    .await;
  let auth_response = response.json::<AuthResponse>();

  format!("Bearer {}", auth_response.token)
}

#[cfg(test)]
#[allow(dead_code)]
pub fn get_session_cookie_jar() -> CookieJar {
  let mut jar = CookieJar::new();

  jar.add(("session", MOCK_SESSION_ID));

  jar
}

/// First origin of `BACKEND_CORS_ORIGINS`; cookie requests that change state must send it
#[cfg(test)]
#[allow(dead_code)]
pub fn allowed_origin() -> String {
  AppConfig::from_env()
    .unwrap()
    .cors_origins
    .first()
    .expect("BACKEND_CORS_ORIGINS has at least one origin")
    .clone()
}

/// A browser-like guest: keeps the session cookie between requests and sends an allowed Origin
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_guest_server(pool: PgPool) -> Result<TestServer, ServerError> {
  setup_guest_server_with_storage(pool, Arc::new(ObjectFileStorage::in_memory())).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_guest_server_with_storage(
  pool: PgPool,
  storage: Arc<dyn FileStorage>,
) -> Result<TestServer, ServerError> {
  let mut server = TestServer::builder()
    .save_cookies()
    .http_transport()
    .build(setup_router_with_storage(pool, storage).await?);
  server.add_header(header::ORIGIN, allowed_origin());

  Ok(server)
}

/// A signed-in client sending `Authorization: Bearer`. Needs the `create_user` fixture.
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_user_server(pool: PgPool) -> Result<TestServer, ServerError> {
  setup_user_server_with_storage(pool, Arc::new(ObjectFileStorage::in_memory())).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_user_server_with_storage(
  pool: PgPool,
  storage: Arc<dyn FileStorage>,
) -> Result<TestServer, ServerError> {
  let mut server = TestServer::builder()
    .http_transport()
    .build(setup_router_with_storage(pool, storage).await?);
  let token = get_authorization_token(&server).await;
  server.add_header(header::AUTHORIZATION, token);

  Ok(server)
}

/// A guest and a signed-in server, for tests that must pass for both owner kinds.
/// Needs the `create_user` fixture.
#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_owner_servers(
  pool: PgPool,
) -> Result<Vec<(&'static str, TestServer)>, ServerError> {
  setup_owner_servers_with_storage(pool, Arc::new(ObjectFileStorage::in_memory())).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn setup_owner_servers_with_storage(
  pool: PgPool,
  storage: Arc<dyn FileStorage>,
) -> Result<Vec<(&'static str, TestServer)>, ServerError> {
  Ok(vec![
    (
      "guest",
      setup_guest_server_with_storage(pool.clone(), storage.clone()).await?,
    ),
    ("user", setup_user_server_with_storage(pool, storage).await?),
  ])
}

/// A JWT for the `create_user` user, signed with `secret` and with the given `iat` / `exp`
/// (unix seconds)
#[cfg(test)]
#[allow(dead_code)]
pub async fn build_token(pool: &PgPool, secret: &str, iat: i64, exp: i64) -> String {
  let Owner::User(user_id) = user(pool, FIRST_EMAIL).await else {
    unreachable!("users are never guests")
  };
  let claims = Claims {
    user_id,
    username: "testtest".to_string(),
    iat: iat as usize,
    exp: exp as usize,
  };

  jsonwebtoken::encode(
    &jsonwebtoken::Header::default(),
    &claims,
    &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()).unwrap(),
  )
  .unwrap()
}

/// The configured JWT secret, to sign tokens the server accepts
#[cfg(test)]
#[allow(dead_code)]
pub fn jwt_secret() -> String {
  AppConfig::from_env().unwrap().jwt_secret
}
