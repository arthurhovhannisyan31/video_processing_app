use video_processing_server::core::app_config::AppConfig;
use video_processing_server::core::app_state::AppState;
use video_processing_server::core::database::{create_db_pool, run_migrations};
use video_processing_server::core::error::ServerError;
use video_processing_server::core::governor::rate_limiters_cleanup;
use video_processing_server::core::logging::init_logging;
use video_processing_server::core::session::build_session_store;
use video_processing_server::http::init_http_server;

fn main() -> Result<(), ServerError> {
  init_logging()?;

  let app_config = AppConfig::from_env()?;

  let _guard = sentry::init(
    sentry::ClientOptions::new()
      .dsn(&app_config.sentry_dsn)
      .maybe_release(sentry::release_name!())
      .send_default_pii(false),
  );

  tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()?
    .block_on(async { app(app_config).await })
    .inspect_err(|err| {
      sentry::capture_error(&err);
    })?;

  Ok(())
}

async fn app(app_config: AppConfig) -> Result<(), ServerError> {
  let pool = create_db_pool(&app_config.database_url, app_config.db_max_connections).await?;
  let session_store = build_session_store(pool.clone(), &app_config).await?;

  run_migrations(&pool).await?;

  let app_state = AppState::new(app_config, pool.clone())?;
  rate_limiters_cleanup(app_state.system_state.rate_limiters.clone());

  init_http_server(app_state, session_store)
    .await
    .inspect_err(|err| {
      sentry::capture_error(&err);
    })
}
