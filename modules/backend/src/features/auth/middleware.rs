use axum::extract::{Request, State};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::Response;
use cookie::Cookie;

use crate::core::app_state::AppState;
use crate::core::error::ApplicationError;
use crate::core::jwt::JwtService;
use crate::features::auth::constants::ACCESS_TOKEN_COOKIE;
use crate::features::auth::dto::AuthenticatedUser;
use crate::features::auth::model::User;
use crate::features::auth::repository::PostgresUserRepository;
use crate::features::auth::service::AuthService;

/// Where the request's JWT came from
#[derive(Debug, PartialEq, Eq)]
pub enum TokenSource {
  /// `Authorization: Bearer <token>`
  Header(String),
  /// The `access_token` cookie
  Cookie(String),
}

impl TokenSource {
  pub fn token(&self) -> &str {
    match self {
      TokenSource::Header(token) | TokenSource::Cookie(token) => token,
    }
  }
}

/// Rejects requests without a valid JWT
#[allow(dead_code)]
pub async fn auth(
  State(app_state): State<AppState>,
  headers: HeaderMap,
  mut request: Request,
  next: Next,
) -> Result<Response, ApplicationError> {
  let token = find_token(&headers)?.ok_or(ApplicationError::Unauthorized)?;
  let authenticated_user = authenticate_user(
    token.token(),
    &app_state.auth_state.jwt_service,
    &app_state.auth_state.auth_service,
  )
  .await?;

  request.extensions_mut().insert(authenticated_user);
  Ok(next.run(request).await)
}

/// Finds the JWT of a request: the `Authorization` header wins over the `access_token` cookie.
///
/// An `Authorization` header that isn't `Bearer <token>` is rejected rather than ignored, so a
/// broken client gets 401 instead of being treated as a guest.
pub fn find_token(headers: &HeaderMap) -> Result<Option<TokenSource>, ApplicationError> {
  if let Some(value) = headers.get(header::AUTHORIZATION) {
    let value = value.to_str().map_err(|_| ApplicationError::Unauthorized)?;
    let (scheme, token) = value
      .split_once(' ')
      .ok_or(ApplicationError::Unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
      return Err(ApplicationError::Unauthorized);
    }

    return Ok(Some(TokenSource::Header(token.trim().to_string())));
  }

  Ok(get_cookie(headers, ACCESS_TOKEN_COOKIE).map(TokenSource::Cookie))
}

/// Value of the first cookie with this name, from any `Cookie` header
pub fn get_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
  headers
    .get_all(header::COOKIE)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(Cookie::split_parse)
    .filter_map(Result::ok)
    .find(|cookie| cookie.name() == name)
    .map(|cookie| cookie.value().to_string())
}

/// Resolves a JWT to its user. Invalid, expired and revoked tokens and unknown users are
/// `Unauthorized`; other failures, such as the database being down, stay internal errors.
pub async fn authenticate(
  token: &str,
  jwt_service: &JwtService,
  auth_service: &AuthService<PostgresUserRepository>,
) -> Result<User, ApplicationError> {
  let claims = jwt_service
    .verify_token(token)
    .map_err(|_| ApplicationError::Unauthorized)?;
  let user = match auth_service.get(claims.user_id).await {
    Ok(user) => user,
    Err(ApplicationError::NotFound(_)) => return Err(ApplicationError::Unauthorized),
    Err(err) => return Err(err),
  };

  // Tokens issued before the latest password change are revoked
  if let Some(password_changed_at) = user.password_changed_at
    && (claims.iat as i64) < password_changed_at.timestamp()
  {
    return Err(ApplicationError::Unauthorized);
  }

  Ok(user)
}

#[allow(dead_code)]
pub async fn authenticate_user(
  token: &str,
  jwt_service: &JwtService,
  auth_service: &AuthService<PostgresUserRepository>,
) -> Result<AuthenticatedUser, ApplicationError> {
  let user = authenticate(token, jwt_service, auth_service).await?;

  Ok(AuthenticatedUser {
    user_id: user.id.to_string(),
    username: user.username,
    email: user.email,
  })
}

#[cfg(test)]
mod tests {
  use axum::http::{HeaderMap, HeaderValue, header};

  use super::*;

  fn headers(pairs: &[(header::HeaderName, &'static str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
      headers.append(name, HeaderValue::from_static(value));
    }
    headers
  }

  #[test]
  fn extracts_bearer_token() {
    let headers = headers(&[(header::AUTHORIZATION, "Bearer abc123")]);
    assert_eq!(
      find_token(&headers).unwrap(),
      Some(TokenSource::Header("abc123".to_string()))
    );
  }

  #[test]
  fn no_token_without_header_and_cookie() {
    assert_eq!(find_token(&HeaderMap::new()).unwrap(), None);
  }

  #[test]
  fn rejects_header_without_scheme() {
    let headers = headers(&[(header::AUTHORIZATION, "abc123")]);
    assert!(matches!(
      find_token(&headers),
      Err(ApplicationError::Unauthorized)
    ));
  }

  #[test]
  fn rejects_non_bearer_scheme() {
    let headers = headers(&[(header::AUTHORIZATION, "Basic abc123")]);
    assert!(matches!(
      find_token(&headers),
      Err(ApplicationError::Unauthorized)
    ));
  }

  #[test]
  fn extracts_cookie_token() {
    let headers = headers(&[(header::COOKIE, "session=s1; access_token=abc123")]);
    assert_eq!(
      find_token(&headers).unwrap(),
      Some(TokenSource::Cookie("abc123".to_string()))
    );
  }

  #[test]
  fn extracts_cookie_token_from_second_cookie_header() {
    let headers = headers(&[
      (header::COOKIE, "session=s1"),
      (header::COOKIE, "access_token=abc123"),
    ]);
    assert_eq!(
      find_token(&headers).unwrap(),
      Some(TokenSource::Cookie("abc123".to_string()))
    );
  }

  #[test]
  fn header_wins_over_cookie() {
    let headers = headers(&[
      (header::AUTHORIZATION, "Bearer from-header"),
      (header::COOKIE, "access_token=from-cookie"),
    ]);
    assert_eq!(
      find_token(&headers).unwrap(),
      Some(TokenSource::Header("from-header".to_string()))
    );
  }

  #[test]
  fn session_cookie_is_not_a_token() {
    let headers = headers(&[(header::COOKIE, "session=s1")]);
    assert_eq!(find_token(&headers).unwrap(), None);
  }
}
