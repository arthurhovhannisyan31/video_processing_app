mod common;
use common::utils;

#[cfg(test)]
mod test_rate_limiter {
  use std::env;
  use std::time::Duration;

  use axum::http::StatusCode;
  use axum_test::TestServer;
  use sqlx::PgPool;
  use video_processing_server::core::error::ApplicationError;
  use video_processing_server::router::routes;

  use crate::utils::{setup_router, with_base_route};

  #[sqlx::test()]
  async fn test_video_rate_limiter_size(pool: PgPool) -> Result<(), ApplicationError> {
    let rate_limit_size: u64 = 10;
    unsafe {
      env::set_var("IS_PRODUCTION", "true");
      env::set_var("BACKEND_VIDEO_RATE_LIMIT_SIZE", rate_limit_size.to_string());
    }

    let router = setup_router(pool).await?;
    let server = TestServer::new(router);

    for _ in 0..rate_limit_size {
      let response = server
        .post(&with_base_route(routes::VIDEO_INSPECT))
        .add_header("X-Forwarded-For", "0.0.0.0")
        .await;
      assert_ne!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);
    }

    let response = server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .add_header("X-Forwarded-For", "0.0.0.0")
      .await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    Ok(())
  }

  #[sqlx::test()]
  async fn test_job_reads_are_not_rate_limited(pool: PgPool) -> Result<(), ApplicationError> {
    let rate_limit_size: u64 = 2;
    unsafe {
      env::set_var("IS_PRODUCTION", "true");
      env::set_var("BACKEND_VIDEO_RATE_LIMIT_SIZE", rate_limit_size.to_string());
    }

    let router = setup_router(pool).await?;
    let server = TestServer::new(router);
    let jobs_route = with_base_route(routes::VIDEO_JOBS);
    let file_route =
      with_base_route("/video/jobs/e2ba73db-2805-4ded-91f8-50193e38dcb4/files/source");

    for _ in 0..rate_limit_size + 3 {
      let response = server
        .get(&jobs_route)
        .add_header("X-Forwarded-For", "0.0.0.0")
        .await;
      assert_eq!(response.status_code(), StatusCode::OK);

      let response = server
        .get(&file_route)
        .add_header("X-Forwarded-For", "0.0.0.0")
        .await;
      assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
    }

    // POST on the same path still is, and the reads didn't use up its quota
    for _ in 0..rate_limit_size {
      let response = server
        .post(&jobs_route)
        .add_header("X-Forwarded-For", "0.0.0.0")
        .await;
      assert_ne!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);
    }
    let response = server
      .post(&jobs_route)
      .add_header("X-Forwarded-For", "0.0.0.0")
      .await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    Ok(())
  }

  #[sqlx::test()]
  async fn test_video_rate_limiter_period(pool: PgPool) -> Result<(), ApplicationError> {
    // The first slot is free again one period after the first request, so the burst is small and the
    // period long enough for a slow machine to spend the quota in time
    let rate_limit_size: u64 = 2;
    let rate_limit_period: u64 = 2;
    unsafe {
      env::set_var("IS_PRODUCTION", "true");
      env::set_var("BACKEND_VIDEO_RATE_LIMIT_SIZE", rate_limit_size.to_string());
      env::set_var(
        "BACKEND_VIDEO_RATE_LIMIT_PERIOD_SEC",
        rate_limit_period.to_string(),
      );
    }

    let router = setup_router(pool).await?;
    let server = TestServer::new(router);

    // Spend all available requests quota
    for _ in 0..rate_limit_size {
      let response = server
        .post(&with_base_route(routes::VIDEO_INSPECT))
        .add_header("X-Forwarded-For", "0.0.0.0")
        .await;
      assert_ne!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);
    }

    let response = server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .add_header("X-Forwarded-For", "0.0.0.0")
      .await;
    assert_eq!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    // Wait for a full period and succeed
    tokio::time::sleep(Duration::from_secs(rate_limit_period)).await;

    let response = server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .add_header("X-Forwarded-For", "0.0.0.0")
      .await;
    assert_ne!(response.status_code(), StatusCode::TOO_MANY_REQUESTS);

    Ok(())
  }
}
