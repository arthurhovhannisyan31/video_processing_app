use std::future::pending;
use std::time::Duration;

use tokio::signal;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use video_processing_server::core::app_config::AppConfig;
use video_processing_server::core::app_state::AppState;
use video_processing_server::core::database::{create_db_pool, run_migrations};
use video_processing_server::core::error::ServerError;
use video_processing_server::core::governor::rate_limiters_cleanup;
use video_processing_server::core::logging::init_logging;
use video_processing_server::core::session::build_session_store;
use video_processing_server::features::jobs::cleanup::start_cleanup;
use video_processing_server::features::video::worker::pool::start_workers;
use video_processing_server::http::init_http_server;

/// How long the workers and the cleanup may take after the HTTP server has stopped. They are told to stop at the
/// same time as the server; see `REQUESTS_DRAIN_TIMEOUT` for the limit of both
const WORKERS_STOP_TIMEOUT: Duration = Duration::from_secs(3);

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

  let shutdown = CancellationToken::new();
  tokio::spawn(cancel_on_signal(shutdown.clone()));
  let workers = start_workers(
    app_state.video_state.job_worker.clone(),
    app_state.app_config.video.max_concurrent_jobs,
    shutdown.clone(),
  );
  let cleanup = start_cleanup(
    app_state.job_state.cleanup.clone(),
    app_state.app_config.cleanup_interval,
    shutdown.clone(),
  );

  let result = init_http_server(app_state, session_store, shutdown.clone())
    .await
    .inspect_err(|err| {
      sentry::capture_error(&err);
    });

  // Already cancelled by a signal, but not if the server failed
  shutdown.cancel();
  let stopped = async { tokio::join!(workers, cleanup) };
  if timeout(WORKERS_STOP_TIMEOUT, stopped).await.is_err() {
    warn!("Workers didn't stop in time, their jobs are requeued at the next start");
  }

  result
}

/// Docker stops containers with SIGTERM, a terminal with SIGINT
async fn cancel_on_signal(shutdown: CancellationToken) {
  let interrupt = async {
    if let Err(err) = signal::ctrl_c().await {
      error!(error = %err, "Failed to listen for SIGINT");
      pending::<()>().await;
    }
  };
  #[cfg(unix)]
  let terminate = async {
    match signal::unix::signal(signal::unix::SignalKind::terminate()) {
      Ok(mut stream) => {
        stream.recv().await;
      }
      Err(err) => {
        error!(error = %err, "Failed to listen for SIGTERM");
        pending::<()>().await;
      }
    }
  };
  #[cfg(not(unix))]
  let terminate = pending::<()>();

  tokio::select! {
    _ = interrupt => {}
    _ = terminate => {}
  }
  info!("Shutting down");
  shutdown.cancel();
}
