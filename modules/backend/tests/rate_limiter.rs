mod common;
use common::utils;

/// The limits are enabled through the config, with long periods so that no budget refills during a
/// test
#[cfg(test)]
mod test_rate_limiter {
  use std::io;
  use std::sync::Arc;
  use std::time::Duration;

  use axum::http::{HeaderName, StatusCode, header};
  use axum_test::{TestResponse, TestServer};
  use chrono::Utc;
  use parking_lot::Mutex;
  use sqlx::PgPool;
  use tracing_subscriber::fmt::MakeWriter;
  use uuid::Uuid;
  use video_processing_server::core::app_config::{
    AppConfig, RateLimitConfig, VideoRateLimitsConfig,
  };
  use video_processing_server::core::error::{ErrorBody, ServerError};
  use video_processing_server::router::routes;

  use crate::common::repositories::SECOND_EMAIL;
  use crate::utils::{
    allowed_origin, build_token, get_authorization_token, get_authorization_token_of, jwt_secret,
    setup_router, setup_router_with_config, with_base_route,
  };

  const FIRST_IP: &str = "203.0.113.1";
  const SECOND_IP: &str = "203.0.113.2";
  const HOUR: Duration = Duration::from_secs(3600);
  /// More requests than any test sends
  const PLENTY: u32 = 1000;

  type Headers = Vec<(HeaderName, String)>;

  fn per_hour(size: u32) -> RateLimitConfig {
    RateLimitConfig { period: HOUR, size }
  }

  async fn server(
    pool: &PgPool,
    user: RateLimitConfig,
    guest: RateLimitConfig,
    guest_ip: RateLimitConfig,
  ) -> Result<TestServer, ServerError> {
    let mut config = AppConfig::from_env()?;
    config.video.rate_limits = Some(VideoRateLimitsConfig {
      user,
      guest,
      guest_ip,
    });
    let router = setup_router_with_config(pool.clone(), config).await?;

    Ok(TestServer::builder().http_transport().build(router))
  }

  fn guest() -> Headers {
    guest_with_session(Uuid::new_v4())
  }

  fn guest_with_session(session: Uuid) -> Headers {
    vec![
      (header::COOKIE, format!("session={session}")),
      (header::ORIGIN, allowed_origin()),
    ]
  }

  fn bearer(token: &str) -> Headers {
    vec![(header::AUTHORIZATION, format!("Bearer {token}"))]
  }

  /// A token of the `create_user` user; a different `lifetime` gives a different token
  async fn token(pool: &PgPool, lifetime: i64) -> String {
    let now = Utc::now().timestamp();

    build_token(pool, &jwt_secret(), now, now + lifetime).await
  }

  /// Without a body, so that a request that isn't limited fails with a 400
  async fn post(server: &TestServer, route: &str, client: &Headers, ip: &str) -> TestResponse {
    let mut request = server
      .post(&with_base_route(route))
      .add_header("X-Forwarded-For", ip);
    for (name, value) in client {
      request = request.add_header(name.clone(), value.clone());
    }

    request.await
  }

  async fn assert_allowed(server: &TestServer, client: &Headers, ip: &str, count: u32) {
    for _ in 0..count {
      let response = post(server, routes::VIDEO_JOBS, client, ip).await;
      assert_eq!(response.status_code(), StatusCode::BAD_REQUEST);
    }
  }

  async fn assert_limited(server: &TestServer, client: &Headers, ip: &str) -> TestResponse {
    let response = post(server, routes::VIDEO_JOBS, client, ip).await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    response
  }

  fn retry_after(response: &TestResponse) -> u64 {
    let value = response.header(header::RETRY_AFTER);

    value.to_str().unwrap().parse().unwrap()
  }

  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn users_have_their_own_budget(pool: PgPool) -> Result<(), ServerError> {
    // The guest limits don't matter for users
    let server = server(&pool, per_hour(2), per_hour(1), per_hour(1)).await?;
    let first = bearer(&token(&pool, 600).await);
    let second = vec![(
      header::AUTHORIZATION,
      get_authorization_token_of(&server, SECOND_EMAIL).await,
    )];

    assert_allowed(&server, &first, FIRST_IP, 2).await;
    let response = assert_limited(&server, &first, FIRST_IP).await;
    assert_eq!(
      response.json::<ErrorBody>().message,
      "Too many requests. Please try again later"
    );
    assert!((1..=3600).contains(&retry_after(&response)));

    // Another IP address doesn't help, and others behind the same one aren't affected
    assert_limited(&server, &first, SECOND_IP).await;
    assert_allowed(&server, &second, FIRST_IP, 2).await;
    assert_limited(&server, &second, FIRST_IP).await;

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn a_new_token_keeps_the_budget_of_the_user(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(2), per_hour(PLENTY), per_hour(PLENTY)).await?;
    let (first, second) = (token(&pool, 600).await, token(&pool, 700).await);
    assert_ne!(first, second);

    assert_allowed(&server, &bearer(&first), FIRST_IP, 1).await;
    assert_allowed(&server, &bearer(&second), FIRST_IP, 1).await;

    assert_limited(&server, &bearer(&first), FIRST_IP).await;
    let signed_in_again = get_authorization_token(&server).await;
    let client = vec![(header::AUTHORIZATION, signed_in_again)];
    assert_limited(&server, &client, FIRST_IP).await;

    Ok(())
  }

  #[sqlx::test]
  async fn guests_are_limited_per_session(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(PLENTY), per_hour(2), per_hour(PLENTY)).await?;
    let (first, second) = (guest(), guest());

    assert_allowed(&server, &first, FIRST_IP, 2).await;
    let response = assert_limited(&server, &first, FIRST_IP).await;
    assert_eq!(
      response.json::<ErrorBody>().message,
      "Too many requests. Sign in to continue, or try again later"
    );
    assert!((1..=3600).contains(&retry_after(&response)));

    assert_limited(&server, &first, SECOND_IP).await;
    assert_allowed(&server, &second, FIRST_IP, 2).await;

    Ok(())
  }

  #[sqlx::test]
  async fn a_new_guest_session_keeps_the_limit_of_the_ip(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(PLENTY), per_hour(2), per_hour(3)).await?;
    // Without a cookie, as after clearing them
    let new_guest = Headers::new();

    assert_allowed(&server, &guest(), FIRST_IP, 2).await;
    assert_allowed(&server, &new_guest, FIRST_IP, 1).await;

    let response = assert_limited(&server, &new_guest, FIRST_IP).await;
    assert!(retry_after(&response) >= 1);
    assert!(
      response
        .json::<ErrorBody>()
        .message
        .contains("Sign in to continue")
    );
    assert_limited(&server, &guest(), FIRST_IP).await;
    assert_allowed(&server, &new_guest, SECOND_IP, 1).await;

    Ok(())
  }

  #[sqlx::test]
  async fn a_limited_guest_uses_no_budget_of_the_ip(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(PLENTY), per_hour(1), per_hour(2)).await?;
    let first = guest();

    assert_allowed(&server, &first, FIRST_IP, 1).await;
    for _ in 0..3 {
      assert_limited(&server, &first, FIRST_IP).await;
    }
    assert_allowed(&server, &guest(), FIRST_IP, 1).await;

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn a_limited_guest_can_sign_in_and_continue(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(2), per_hour(1), per_hour(1)).await?;
    let mut client = guest();
    assert_allowed(&server, &client, FIRST_IP, 1).await;
    assert_limited(&server, &client, FIRST_IP).await;

    // The same browser still sends the session cookie
    let token = get_authorization_token(&server).await;
    client.push((header::AUTHORIZATION, token));
    assert_allowed(&server, &client, FIRST_IP, 2).await;

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn an_invalid_token_uses_no_budget(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(1), per_hour(1), per_hour(1)).await?;
    let now = Utc::now().timestamp();
    let expired = build_token(&pool, &jwt_secret(), now - 7200, now - 3600).await;
    let guest = guest();

    for token in ["not-a-token", &expired] {
      let mut client = guest.clone();
      client.extend(bearer(token));
      for _ in 0..3 {
        let response = post(&server, routes::VIDEO_JOBS, &client, FIRST_IP).await;
        assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
      }
    }

    assert_allowed(&server, &guest, FIRST_IP, 1).await;
    let user = bearer(&token(&pool, 600).await);
    assert_allowed(&server, &user, FIRST_IP, 1).await;

    // Still a 401 when the budget is used up
    assert_limited(&server, &user, FIRST_IP).await;
    let response = post(&server, routes::VIDEO_JOBS, &bearer(&expired), FIRST_IP).await;
    assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);

    Ok(())
  }

  #[sqlx::test]
  async fn uploads_jobs_and_websockets_share_a_budget(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(PLENTY), per_hour(3), per_hour(PLENTY)).await?;
    let client = guest();
    let connect = || {
      let mut request = server
        .get_websocket(&with_base_route(routes::VIDEO_WEB_SOCKET))
        .add_header("X-Forwarded-For", FIRST_IP);
      for (name, value) in &client {
        request = request.add_header(name.clone(), value.clone());
      }
      request
    };

    let response = post(&server, routes::VIDEO_INSPECT, &client, FIRST_IP).await;
    assert_eq!(response.status_code(), StatusCode::BAD_REQUEST);
    assert_allowed(&server, &client, FIRST_IP, 1).await;
    let response = connect().await;
    assert_eq!(response.status_code(), StatusCode::SWITCHING_PROTOCOLS);

    let response = post(&server, routes::VIDEO_INSPECT, &client, FIRST_IP).await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);
    assert_limited(&server, &client, FIRST_IP).await;
    let response = connect().await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    Ok(())
  }

  #[sqlx::test]
  async fn reads_and_deletes_are_not_limited(pool: PgPool) -> Result<(), ServerError> {
    let server = server(&pool, per_hour(PLENTY), per_hour(1), per_hour(1)).await?;
    let client = guest();
    let job = "/video/jobs/e2ba73db-2805-4ded-91f8-50193e38dcb4";
    let read_all = || async {
      for (path, expected) in [
        (routes::VIDEO_JOBS.to_string(), StatusCode::OK),
        (job.to_string(), StatusCode::NOT_FOUND),
        (format!("{job}/logs"), StatusCode::NOT_FOUND),
        (format!("{job}/files/source"), StatusCode::NOT_FOUND),
      ] {
        let mut request = server
          .get(&with_base_route(&path))
          .add_header("X-Forwarded-For", FIRST_IP);
        for (name, value) in &client {
          request = request.add_header(name.clone(), value.clone());
        }
        assert_eq!(request.await.status_code(), expected, "{path}");
      }
      let mut request = server.delete(&with_base_route(job));
      for (name, value) in &client {
        request = request.add_header(name.clone(), value.clone());
      }
      assert_eq!(request.await.status_code(), StatusCode::NOT_FOUND);
    };

    read_all().await;
    read_all().await;
    // They used no budget, and still work once it is used up
    assert_allowed(&server, &client, FIRST_IP, 1).await;
    assert_limited(&server, &client, FIRST_IP).await;
    read_all().await;

    Ok(())
  }

  #[sqlx::test]
  async fn retry_after_is_long_enough(pool: PgPool) -> Result<(), ServerError> {
    // A slot is free again one period after the first request, so the period is long enough for a
    // slow machine to send the second one in time
    let limit = RateLimitConfig {
      period: Duration::from_secs(3),
      size: 1,
    };
    let server = server(&pool, per_hour(PLENTY), limit, per_hour(PLENTY)).await?;
    let client = guest();

    assert_allowed(&server, &client, FIRST_IP, 1).await;
    let wait = retry_after(&assert_limited(&server, &client, FIRST_IP).await);
    assert!((1..=3).contains(&wait), "{wait}");

    tokio::time::sleep(Duration::from_secs(wait)).await;
    assert_allowed(&server, &client, FIRST_IP, 1).await;

    Ok(())
  }

  #[sqlx::test]
  async fn limits_are_off_outside_of_production(pool: PgPool) -> Result<(), ServerError> {
    let config = AppConfig::from_env()?;
    assert!(!config.is_production && config.video.rate_limits.is_none());
    let router = setup_router(pool).await?;
    let server = TestServer::builder().http_transport().build(router);

    assert_allowed(&server, &guest(), FIRST_IP, 40).await;

    Ok(())
  }

  #[derive(Clone, Default)]
  struct LogBuffer(Arc<Mutex<Vec<u8>>>);

  impl io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
      self.0.lock().extend_from_slice(buf);
      Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }

  impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
      self.clone()
    }
  }

  #[sqlx::test]
  async fn logs_never_contain_the_session_id(pool: PgPool) -> Result<(), ServerError> {
    let logs = LogBuffer::default();
    // Per thread, and `sqlx::test` runs everything on the thread of the test
    let _guard = tracing::subscriber::set_default(
      tracing_subscriber::fmt()
        .with_env_filter("info,video_processing_server=trace,tower_http=trace")
        .with_writer(logs.clone())
        .finish(),
    );
    let server = server(&pool, per_hour(PLENTY), per_hour(2), per_hour(1)).await?;
    let session = Uuid::new_v4();
    let client = guest_with_session(session);

    assert_allowed(&server, &client, FIRST_IP, 1).await;
    // First over the limit of the IP address, then of the session
    assert_limited(&server, &client, FIRST_IP).await;
    assert_limited(&server, &client, FIRST_IP).await;

    let logs = String::from_utf8(logs.0.lock().clone()).unwrap();
    for limit in ["guest IP", "guest session"] {
      assert!(logs.contains(limit), "{limit} is missing in: {logs}");
    }
    assert!(!logs.contains(&session.to_string()), "{logs}");

    Ok(())
  }
}
