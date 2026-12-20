mod common;
use common::utils;

#[cfg(test)]
mod test_system_api {
  use std::sync::Arc;

  use axum::http::StatusCode;
  use axum_test::{TestServer, expect_json};
  use serde_json::json;
  use sqlx::PgPool;
  use video_processing_server::core::app_config::StorageConfig;
  use video_processing_server::core::error::ServerError;
  use video_processing_server::core::storage::ObjectFileStorage;
  use video_processing_server::router::routes;

  use crate::utils;

  #[sqlx::test]
  async fn test_health(pool: PgPool) -> Result<(), ServerError> {
    let router = utils::setup_router(pool).await?;
    let server = TestServer::new(router);

    let response = server
      .get(&utils::with_base_route(routes::HEALTH))
      .expect_success()
      .await;

    assert_eq!(response.status_code(), StatusCode::OK);
    response.assert_json(&json!({
      "status": expect_json::string(),
      "timestamp": expect_json::string(),
    }));

    Ok(())
  }

  #[sqlx::test]
  async fn test_ready(pool: PgPool) -> Result<(), ServerError> {
    let server = utils::setup_server(pool).await?;

    let response = server.get(&utils::with_base_route(routes::READY)).await;
    assert_eq!(response.status_code(), StatusCode::OK);

    Ok(())
  }

  #[sqlx::test]
  async fn test_storage_down_fails_ready_but_not_health(pool: PgPool) -> Result<(), ServerError> {
    // Nothing listens on port 9 locally, so the connection is refused
    let storage = ObjectFileStorage::s3(&StorageConfig {
      endpoint: "http://127.0.0.1:9".to_string(),
      region: "garage".to_string(),
      bucket: "videos".to_string(),
      access_key_id: "test".to_string(),
      secret_access_key: "test".to_string(),
    })?;
    let router = utils::setup_router_with_storage(pool, Arc::new(storage)).await?;
    let server = TestServer::new(router);

    let response = server.get(&utils::with_base_route(routes::READY)).await;
    assert_eq!(response.status_code(), StatusCode::SERVICE_UNAVAILABLE);

    let response = server.get(&utils::with_base_route(routes::HEALTH)).await;
    assert_eq!(response.status_code(), StatusCode::OK);

    Ok(())
  }

  #[sqlx::test]
  async fn test_openapi(pool: PgPool) -> Result<(), ServerError> {
    let router = utils::setup_router(pool).await?;
    let server = TestServer::new(router);

    let response = server
      .get(&utils::with_base_route(routes::OPENAPI))
      .expect_success()
      .await;

    assert_eq!(response.status_code(), StatusCode::OK);
    response.assert_json(&json!({
      "openapi": expect_json::string(),
      "info": expect_json::object(),
      "paths": expect_json::object(),
      "components": expect_json::object(),
    }));

    Ok(())
  }
}
