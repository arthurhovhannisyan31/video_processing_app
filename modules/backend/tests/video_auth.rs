mod common;
use common::utils;

/// Owner resolution on video routes: users by JWT (header or cookie), guests by session cookie,
/// and the Origin check for cookie requests. Each case runs on a GET route, a POST route and the
/// WebSocket.
#[cfg(test)]
mod test_video_auth {
  use axum::body::Bytes;
  use axum::http::{HeaderName, StatusCode, header};
  use axum_test::multipart::MultipartForm;
  use axum_test::{TestResponse, TestServer, TestWebSocket, WsMessage};
  use chrono::Utc;
  use cookie::SameSite;
  use sqlx::PgPool;
  use uuid::Uuid;
  use video_processing_server::core::error::ServerError;
  use video_processing_server::router::routes;

  use crate::utils::{
    allowed_origin, build_token, get_authorization_token, jwt_secret, setup_guest_server,
    setup_router, with_base_route,
  };

  const UNKNOWN_ORIGIN: &str = "http://evil.example";

  #[derive(Debug, Clone, Copy, PartialEq)]
  enum Target {
    /// Plain GET on the WebSocket route, without upgrade headers. It isn't state-changing, and once
    /// the owner is resolved the WebSocket extractor rejects it with a 4xx of its own.
    Get,
    /// `POST /video/inspect` with a form the handler rejects as 400 once the owner is resolved
    Post,
    /// WebSocket upgrade on `/video/ws`
    Ws,
  }

  const TARGETS: [Target; 3] = [Target::Get, Target::Post, Target::Ws];

  type Headers = Vec<(HeaderName, String)>;

  async fn server(pool: PgPool) -> Result<TestServer, ServerError> {
    Ok(
      TestServer::builder()
        .http_transport()
        .build(setup_router(pool).await?),
    )
  }

  async fn send(server: &TestServer, target: Target, headers: &Headers) -> TestResponse {
    let ws_route = with_base_route(routes::VIDEO_WEB_SOCKET);
    let mut request = match target {
      Target::Get => server.get(&ws_route),
      Target::Post => server
        .post(&with_base_route(routes::VIDEO_INSPECT))
        .multipart(MultipartForm::new().add_text("unknown", "value")),
      Target::Ws => server.get_websocket(&ws_route),
    };
    for (name, value) in headers {
      request = request.add_header(name.clone(), value.clone());
    }

    request.await
  }

  /// The owner was resolved and the request reached the handler
  fn assert_passed(target: Target, response: &TestResponse, case: &str) {
    let status = response.status_code();
    let passed = match target {
      Target::Get => {
        status.is_client_error()
          && status != StatusCode::UNAUTHORIZED
          && status != StatusCode::FORBIDDEN
      }
      Target::Post => status == StatusCode::BAD_REQUEST,
      Target::Ws => status == StatusCode::SWITCHING_PROTOCOLS,
    };
    assert!(passed, "{case}: {target:?} got {status}");
  }

  fn assert_status(target: Target, response: &TestResponse, expected: StatusCode, case: &str) {
    assert_eq!(
      response.status_code(),
      expected,
      "{case}: {target:?} got {}",
      response.status_code()
    );
  }

  fn bearer(token: &str) -> (HeaderName, String) {
    (header::AUTHORIZATION, format!("Bearer {token}"))
  }

  fn cookie(name: &str, value: &str) -> (HeaderName, String) {
    (header::COOKIE, format!("{name}={value}"))
  }

  fn origin(value: &str) -> (HeaderName, String) {
    (header::ORIGIN, value.to_string())
  }

  async fn connect(server: &TestServer, headers: &Headers) -> TestWebSocket {
    send(server, Target::Ws, headers)
      .await
      .into_websocket()
      .await
  }

  async fn assert_open(ws: &mut TestWebSocket) {
    ws.send_message(WsMessage::Ping(Bytes::new())).await;
    assert!(ws.receive_message().await.is_pong());
  }

  async fn assert_closed_as_duplicate(ws: &mut TestWebSocket) {
    assert!(ws.receive_message().await.is_close());
  }

  async fn valid_token(server: &TestServer) -> String {
    get_authorization_token(server)
      .await
      .trim_start_matches("Bearer ")
      .to_string()
  }

  /// Malformed, expired and wrongly signed tokens
  async fn invalid_tokens(pool: &PgPool) -> Vec<(&'static str, String)> {
    let now = Utc::now().timestamp();
    vec![
      ("malformed", "not-a-jwt".to_string()),
      (
        "expired",
        build_token(pool, &jwt_secret(), now - 7200, now - 3600).await,
      ),
      (
        "wrong signature",
        build_token(pool, "another-secret", now, now + 3600).await,
      ),
    ]
  }

  // Guests

  #[sqlx::test]
  async fn test_no_token_is_guest_with_new_session_cookie(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;

    for target in TARGETS {
      let response = send(&server, target, &vec![]).await;
      assert_passed(target, &response, "no token");

      let session = response
        .maybe_cookie("session")
        .unwrap_or_else(|| panic!("{target:?}: response sets a session cookie"));
      assert_eq!(session.http_only(), Some(true));
      assert_eq!(session.same_site(), Some(SameSite::Lax));
      assert_eq!(session.path(), Some("/api"));
      assert!(session.expires().is_some(), "session cookie is persistent");
      assert!(Uuid::parse_str(session.value()).is_ok());
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_issued_session_cookie_identifies_guest(pool: PgPool) -> Result<(), ServerError> {
    // Keeps the cookie of the first response, like a browser
    let server = setup_guest_server(pool).await?;
    server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .multipart(MultipartForm::new().add_text("unknown", "value"))
      .expect_failure()
      .await;

    let mut first = connect(&server, &vec![]).await;
    assert_open(&mut first).await;
    let mut second = connect(&server, &vec![]).await;
    assert_closed_as_duplicate(&mut second).await;

    Ok(())
  }

  #[sqlx::test]
  async fn test_same_cookie_same_guest_different_cookie_different_guest(
    pool: PgPool,
  ) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let session_a = Uuid::new_v4().to_string();
    let session_b = Uuid::new_v4().to_string();
    let headers_a = vec![cookie("session", &session_a), origin(&allowed_origin())];
    let headers_b = vec![cookie("session", &session_b), origin(&allowed_origin())];

    let mut first_a = connect(&server, &headers_a).await;
    assert_open(&mut first_a).await;

    let mut second_a = connect(&server, &headers_a).await;
    assert_closed_as_duplicate(&mut second_a).await;

    let mut first_b = connect(&server, &headers_b).await;
    assert_open(&mut first_b).await;

    Ok(())
  }

  // Invalid tokens

  #[sqlx::test(fixtures("create_user"))]
  async fn test_invalid_token_is_unauthorized(pool: PgPool) -> Result<(), ServerError> {
    let tokens = invalid_tokens(&pool).await;
    let server = server(pool).await?;

    for (case, token) in tokens {
      for target in TARGETS {
        let via_header = send(&server, target, &vec![bearer(&token)]).await;
        assert_status(target, &via_header, StatusCode::UNAUTHORIZED, case);

        let via_cookie = send(
          &server,
          target,
          &vec![cookie("access_token", &token), origin(&allowed_origin())],
        )
        .await;
        assert_status(target, &via_cookie, StatusCode::UNAUTHORIZED, case);
      }
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_non_bearer_authorization_is_unauthorized(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;

    for value in ["Basic dXNlcjpwYXNz", "temporary-disabled", "Bearer"] {
      for target in TARGETS {
        let response = send(
          &server,
          target,
          &vec![(header::AUTHORIZATION, value.to_string())],
        )
        .await;
        assert_status(target, &response, StatusCode::UNAUTHORIZED, value);
      }
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_empty_access_token_cookie_is_unauthorized(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;

    for target in TARGETS {
      let response = send(
        &server,
        target,
        &vec![cookie("access_token", ""), origin(&allowed_origin())],
      )
      .await;
      assert_status(target, &response, StatusCode::UNAUTHORIZED, "empty cookie");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "password_changed"))]
  async fn test_token_issued_before_password_change_is_unauthorized(
    pool: PgPool,
  ) -> Result<(), ServerError> {
    let now = Utc::now().timestamp();
    let old_token = build_token(&pool, &jwt_secret(), now - 3600, now + 3600).await;
    let server = server(pool).await?;
    let new_token = valid_token(&server).await;

    for target in TARGETS {
      let via_header = send(&server, target, &vec![bearer(&old_token)]).await;
      assert_status(target, &via_header, StatusCode::UNAUTHORIZED, "old header");

      let via_cookie = send(
        &server,
        target,
        &vec![
          cookie("access_token", &old_token),
          origin(&allowed_origin()),
        ],
      )
      .await;
      assert_status(target, &via_cookie, StatusCode::UNAUTHORIZED, "old cookie");

      // A token from a login after the change still works
      let new_response = send(&server, target, &vec![bearer(&new_token)]).await;
      assert_passed(target, &new_response, "new token");
    }

    Ok(())
  }

  // Valid tokens

  #[sqlx::test(fixtures("create_user"))]
  async fn test_valid_header_or_cookie_is_user(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let token = valid_token(&server).await;

    for target in TARGETS {
      let via_header = send(&server, target, &vec![bearer(&token)]).await;
      assert_passed(target, &via_header, "valid header");

      let via_cookie = send(
        &server,
        target,
        &vec![cookie("access_token", &token), origin(&allowed_origin())],
      )
      .await;
      assert_passed(target, &via_cookie, "valid cookie");
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_header_wins_over_cookie(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let token = valid_token(&server).await;

    for target in TARGETS {
      let valid_header = send(
        &server,
        target,
        &vec![
          bearer(&token),
          cookie("access_token", "not-a-jwt"),
          origin(&allowed_origin()),
        ],
      )
      .await;
      assert_passed(target, &valid_header, "valid header, invalid cookie");

      let invalid_header = send(
        &server,
        target,
        &vec![
          bearer("not-a-jwt"),
          cookie("access_token", &token),
          origin(&allowed_origin()),
        ],
      )
      .await;
      assert_status(
        target,
        &invalid_header,
        StatusCode::UNAUTHORIZED,
        "invalid header, valid cookie",
      );
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_signed_in_request_with_session_cookie_is_user(
    pool: PgPool,
  ) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let token = valid_token(&server).await;
    let session = Uuid::new_v4().to_string();

    // The guest of this session holds the WebSocket ...
    let mut guest = connect(
      &server,
      &vec![cookie("session", &session), origin(&allowed_origin())],
    )
    .await;
    assert_open(&mut guest).await;

    // ... so a second connection is only accepted if it belongs to another owner
    let mut user = connect(&server, &vec![bearer(&token), cookie("session", &session)]).await;
    assert_open(&mut user).await;

    // The same user through the cookie is the owner that is already connected
    let mut same_user = connect(
      &server,
      &vec![
        (
          header::COOKIE,
          format!("session={session}; access_token={token}"),
        ),
        origin(&allowed_origin()),
      ],
    )
    .await;
    assert_closed_as_duplicate(&mut same_user).await;

    Ok(())
  }

  // Origin check

  #[sqlx::test(fixtures("create_user"))]
  async fn test_cookie_requests_need_allowed_origin(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let token = valid_token(&server).await;
    let cookies = [
      (
        "session cookie",
        cookie("session", &Uuid::new_v4().to_string()),
      ),
      ("access_token cookie", cookie("access_token", &token)),
    ];

    for (case, cookie) in cookies {
      for target in [Target::Post, Target::Ws] {
        let missing = send(&server, target, &vec![cookie.clone()]).await;
        assert_status(target, &missing, StatusCode::FORBIDDEN, case);

        for bad_origin in [UNKNOWN_ORIGIN, "null"] {
          let unknown = send(&server, target, &vec![cookie.clone(), origin(bad_origin)]).await;
          assert_status(target, &unknown, StatusCode::FORBIDDEN, case);
        }
      }

      // Not state-changing: no Origin needed
      let get = send(&server, Target::Get, &vec![cookie.clone()]).await;
      assert_passed(Target::Get, &get, case);

      let post = send(
        &server,
        Target::Post,
        &vec![cookie.clone(), origin(&allowed_origin())],
      )
      .await;
      assert_passed(Target::Post, &post, case);

      // The WebSocket closes at the end of the iteration, so both cookies can hold one
      let mut ws = connect(&server, &vec![cookie.clone(), origin(&allowed_origin())]).await;
      assert_open(&mut ws).await;
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_bearer_requests_need_no_origin(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let token = valid_token(&server).await;

    for target in TARGETS {
      let without_origin = send(&server, target, &vec![bearer(&token)]).await;
      assert_passed(target, &without_origin, "bearer without origin");
    }

    // A session cookie next to the header doesn't make it a cookie request
    let with_session = send(
      &server,
      Target::Post,
      &vec![
        bearer(&token),
        cookie("session", &Uuid::new_v4().to_string()),
        origin(UNKNOWN_ORIGIN),
      ],
    )
    .await;
    assert_passed(Target::Post, &with_session, "bearer with session cookie");

    Ok(())
  }

  // Other routes

  #[sqlx::test(fixtures("create_user"))]
  async fn test_auth_and_system_routes_stay_public(pool: PgPool) -> Result<(), ServerError> {
    let server = server(pool).await?;
    let session = cookie("session", &Uuid::new_v4().to_string());

    server
      .get(&with_base_route(routes::HEALTH))
      .add_header(header::AUTHORIZATION, "Bearer not-a-jwt")
      .await
      .assert_status_ok();

    // A cookie request from an unknown origin isn't checked outside the video routes
    server
      .post(&with_base_route(routes::LOGIN))
      .add_header("X-Forwarded-For", "127.0.0.1")
      .add_header(session.0, session.1)
      .add_header(header::ORIGIN, UNKNOWN_ORIGIN)
      .json(&serde_json::json!({ "email": "test@test.com", "password": "Testtest1!" }))
      .await
      .assert_status_ok();

    Ok(())
  }
}
