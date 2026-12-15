use std::fmt::{Debug, Formatter};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_session::{Session, SessionConfig, SessionStore};
use axum_session_sqlx::SessionPgPool;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::error::{ApplicationError, ServerError, StartupError};
use crate::features::auth::constants::SESSION_COOKIE_PATH;

/// Session id of the current request, parsed as a `Uuid`.
///
/// `axum_session` exposes the id as a `String`. Cookies are not signed, so the id is whatever the
/// client sent, and a value that is not a UUID is rejected as a bad request.
///
/// The id is the session cookie, so it has no `Display` and `Debug` hides it: it must never reach
/// logs or responses.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub Uuid);

impl Debug for SessionId {
  fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
    f.write_str("SessionId(***)")
  }
}

impl<S: Send + Sync> FromRequestParts<S> for SessionId {
  type Rejection = ApplicationError;

  async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
    let session = Session::<SessionPgPool>::from_request_parts(parts, state)
      .await
      .map_err(|(_, msg)| ApplicationError::Internal(msg.to_string()))?;

    Uuid::parse_str(&session.get_session_id())
      .map(SessionId)
      .map_err(|_| ApplicationError::BadRequest("Invalid session id".to_string()))
  }
}

pub async fn build_session_store(
  pool: PgPool,
  is_production: bool,
) -> Result<SessionStore<SessionPgPool>, ServerError> {
  let session_config = SessionConfig::default()
    .with_database_initiation(true)
    .with_cookie_path(SESSION_COOKIE_PATH)
    .with_secure(is_production)
    .with_table_name("sessions_table");
  let session_store = SessionStore::<SessionPgPool>::new(Some(pool.clone().into()), session_config)
    .await
    .map_err(StartupError::SessionError)?;

  Ok(session_store)
}
