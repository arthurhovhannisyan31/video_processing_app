use std::time::Duration;

use axum_session::SessionStore;
use axum_session_sqlx::SessionPgPool;
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::core::app_state::AppState;
use crate::core::error::ServerError;
use crate::router::build_router;

/// How long open requests may go on after shutdown starts. Together with `WORKERS_STOP_TIMEOUT` it
/// has to stay below the 10 seconds after which Docker kills the container
const REQUESTS_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Serves until `shutdown` is cancelled, then accepts no more requests and lets open ones finish
pub async fn init_http_server(
  app_state: AppState,
  session_store: SessionStore<SessionPgPool>,
  shutdown: CancellationToken,
) -> Result<(), ServerError> {
  let socket_addr = app_state.app_config.socket_addr;

  let root_router = build_router(app_state, session_store)?;
  let listener = TcpListener::bind(socket_addr).await?;
  let server =
    axum::serve(listener, root_router).with_graceful_shutdown(shutdown.clone().cancelled_owned());
  let drain_timeout = async {
    shutdown.cancelled().await;
    sleep(REQUESTS_DRAIN_TIMEOUT).await;
  };

  tokio::select! {
    result = server => result?,
    // A paused video can keep its connection open for as long as it likes
    _ = drain_timeout => warn!("Open requests were cut off by the shutdown"),
  }

  Ok(())
}
