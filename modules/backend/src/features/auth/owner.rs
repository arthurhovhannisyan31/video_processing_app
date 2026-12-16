//! Resolves every video request to one `Owner`: a signed-in user from the JWT, or a guest from the
//! session cookie.
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use axum::middleware::Next;
use axum::response::Response;
use tracing::{debug, warn};

use crate::core::app_state::AppState;
use crate::core::error::ApplicationError;
use crate::core::session::SessionId;
use crate::features::auth::constants::{ACCESS_TOKEN_COOKIE, SESSION_COOKIE_NAME};
use crate::features::auth::middleware::{TokenSource, authenticate, find_token, get_cookie};
use crate::features::jobs::model::Owner;

/// Puts the request's `Owner` into the request extensions.
///
/// - a valid JWT (Bearer header, else the `access_token` cookie) makes the request a user
/// - a JWT that is present but invalid, expired or revoked is a 401, never a guest
/// - without a JWT, the request is a guest identified by the session cookie
///
/// Requests authenticated by a cookie must come from an allowed `Origin` when they change state or
/// open a WebSocket, otherwise they get a 403. Bearer requests are exempt: browsers never attach
/// that header on their own.
pub async fn resolve_owner(
  State(app_state): State<AppState>,
  request: Request,
  next: Next,
) -> Result<Response, ApplicationError> {
  let (mut parts, body) = request.into_parts();

  let token = find_token(&parts.headers)?;
  let is_bearer = matches!(token, Some(TokenSource::Header(_)));
  let owner = match token {
    Some(token) => {
      let user = authenticate(
        token.token(),
        &app_state.auth_state.jwt_service,
        &app_state.auth_state.auth_service,
      )
      .await?;
      Owner::User(user.id)
    }
    None => Owner::Guest(SessionId::from_request_parts(&mut parts, &app_state).await?),
  };

  if !is_bearer
    && has_auth_cookie(&parts.headers)
    && needs_origin_check(&parts)
    && !is_allowed_origin(&parts.headers, &app_state.app_config.cors_origins)
  {
    warn!(owner = %owner, method = %parts.method, "Cookie request from a disallowed origin");
    return Err(ApplicationError::Forbidden);
  }

  debug!(owner = %owner, "Resolved request owner");
  parts.extensions.insert(owner);

  Ok(next.run(Request::from_parts(parts, body)).await)
}

impl<S: Send + Sync> FromRequestParts<S> for Owner {
  type Rejection = ApplicationError;

  async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
    parts
      .extensions
      .get::<Owner>()
      .cloned()
      .ok_or_else(|| ApplicationError::Internal("Owner middleware is not applied".to_string()))
  }
}

fn has_auth_cookie(headers: &HeaderMap) -> bool {
  get_cookie(headers, ACCESS_TOKEN_COOKIE).is_some()
    || get_cookie(headers, SESSION_COOKIE_NAME).is_some()
}

/// State-changing methods and WebSocket upgrades
fn needs_origin_check(parts: &Parts) -> bool {
  let changes_state = matches!(
    parts.method,
    Method::POST | Method::PUT | Method::PATCH | Method::DELETE
  );
  let is_websocket = parts
    .headers
    .get(header::UPGRADE)
    .and_then(|value| value.to_str().ok())
    .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));

  changes_state || is_websocket
}

fn is_allowed_origin(headers: &HeaderMap, allowed_origins: &[String]) -> bool {
  let Some(origin) = headers
    .get(header::ORIGIN)
    .and_then(|value| value.to_str().ok())
  else {
    return false;
  };

  allowed_origins
    .iter()
    .any(|allowed| allowed.trim_end_matches('/') == origin)
}

#[cfg(test)]
mod tests {
  use axum::http::{HeaderValue, Request};

  use super::*;

  fn parts(method: Method, headers: &[(header::HeaderName, &'static str)]) -> Parts {
    let mut builder = Request::builder().method(method).uri("/api/video/ws");
    for (name, value) in headers {
      builder = builder.header(name, HeaderValue::from_static(value));
    }
    builder.body(()).unwrap().into_parts().0
  }

  #[test]
  fn origin_check_for_state_changing_methods() {
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
      assert!(needs_origin_check(&parts(method, &[])));
    }
    assert!(!needs_origin_check(&parts(Method::GET, &[])));
  }

  #[test]
  fn origin_check_for_websocket_upgrade() {
    assert!(needs_origin_check(&parts(
      Method::GET,
      &[(header::UPGRADE, "WebSocket")]
    )));
  }

  #[test]
  fn allowed_origin_matches_exactly() {
    let allowed = vec!["http://localhost:3000/".to_string()];
    let with_origin = |origin| {
      let mut headers = HeaderMap::new();
      headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
      headers
    };

    assert!(is_allowed_origin(
      &with_origin("http://localhost:3000"),
      &allowed
    ));
    assert!(!is_allowed_origin(
      &with_origin("http://localhost:3001"),
      &allowed
    ));
    assert!(!is_allowed_origin(&with_origin("null"), &allowed));
    assert!(!is_allowed_origin(&HeaderMap::new(), &allowed));
  }

  #[test]
  fn detects_auth_cookies() {
    let with_cookie = |cookie| {
      let mut headers = HeaderMap::new();
      headers.insert(header::COOKIE, HeaderValue::from_static(cookie));
      headers
    };

    assert!(has_auth_cookie(&with_cookie("session=abc")));
    assert!(has_auth_cookie(&with_cookie("access_token=abc")));
    assert!(!has_auth_cookie(&with_cookie("theme=dark")));
    assert!(!has_auth_cookie(&HeaderMap::new()));
  }
}
