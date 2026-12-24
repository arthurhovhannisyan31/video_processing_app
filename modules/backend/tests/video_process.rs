mod common;

/// Processing options of `POST /video/jobs`. Statuses, ownership and limits are in `video_enqueue.rs`
#[cfg(test)]
mod test_video_process_api {
  use axum::http::StatusCode;
  use axum_test::{TestResponse, TestServer};
  use serde_json::{Value, json};
  use sqlx::PgPool;
  use video_processing_server::core::error::{ErrorBody, ServerError};
  use video_processing_server::router::routes;

  use crate::common::constants::{READY_FILE_ID, READY_JOB_ID};
  use crate::common::utils::{processing_payload, setup_user_server, with_base_route};

  /// Payload for the ready job of the `create_jobs` fixture with some fields replaced
  fn payload_with(fields: &[(&str, &str)]) -> Value {
    let mut payload = processing_payload(READY_FILE_ID);
    for (field, value) in fields {
      payload[*field] = json!(value);
    }

    payload
  }

  const VP9: [(&str, &str); 3] = [
    ("codec", "libvpx-vp9"),
    ("quality", "31"),
    ("format", "webm"),
  ];

  fn vp9_payload_with(field: &str, value: &str) -> Value {
    let mut fields = VP9.to_vec();
    fields.push((field, value));

    payload_with(&fields)
  }

  async fn post(server: &TestServer, payload: &Value) -> TestResponse {
    server
      .post(&with_base_route(routes::VIDEO_JOBS))
      .json(payload)
      .await
  }

  /// The whole row, to notice any change
  async fn job_row(pool: &PgPool) -> Value {
    sqlx::query_scalar!(
      r#"SELECT to_jsonb(jobs) as "job!" FROM jobs WHERE id = $1::TEXT::UUID"#,
      READY_JOB_ID
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  /// Each payload is refused with 400 and leaves the job as it was
  async fn assert_rejected(pool: PgPool, cases: Vec<(Value, String)>) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;
    let before = job_row(&pool).await;

    for (payload, message) in cases {
      let response = post(&server, &payload).await;
      assert_eq!(response.status_code(), StatusCode::BAD_REQUEST, "{payload}");
      let body = response.json::<ErrorBody>();
      assert!(
        body.message.contains(&message),
        "{payload}: {}",
        body.message
      );
    }
    assert_eq!(job_row(&pool).await, before);

    Ok(())
  }

  /// Each set of options is queued and stored. The job is put back to `ready` in between
  async fn assert_accepted(pool: PgPool, cases: Vec<(Value, Value)>) -> Result<(), ServerError> {
    let server = setup_user_server(pool.clone()).await?;

    for (payload, options) in cases {
      let response = post(&server, &payload).await;
      assert_eq!(response.status_code(), StatusCode::ACCEPTED, "{payload}");
      assert_eq!(response.json::<Value>()["options"], options);
      assert_eq!(job_row(&pool).await["options"], options);

      sqlx::query_scalar!(
        "UPDATE jobs SET status = 'ready' WHERE id = $1::TEXT::UUID RETURNING status",
        READY_JOB_ID
      )
      .fetch_one(&pool)
      .await?;
    }

    Ok(())
  }

  /// The options as they are stored for a payload
  fn options_of(payload: &Value, preset: Value) -> Value {
    json!({
      "operation": payload["operation"],
      "codec": payload["codec"],
      "preset": preset,
      "quality": payload["quality"],
      "format": payload["format"],
    })
  }

  // Body structure

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_missing_fields(pool: PgPool) -> Result<(), ServerError> {
    let fields = [
      "file_id",
      "operation",
      "codec",
      "preset",
      "quality",
      "format",
    ];
    let cases = fields.map(|field| {
      let mut payload = payload_with(&[]);
      payload.as_object_mut().unwrap().remove(field);
      (payload, format!("missing field `{field}`"))
    });

    assert_rejected(pool, cases.into()).await
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_malformed_fields(pool: PgPool) -> Result<(), ServerError> {
    let mut numeric_quality = payload_with(&[]);
    numeric_quality["quality"] = json!(23);

    assert_rejected(
      pool,
      vec![
        (
          payload_with(&[("bitrate", "128k")]),
          "unknown field `bitrate`".into(),
        ),
        (payload_with(&[("file_id", "not-a-uuid")]), "file_id".into()),
        (numeric_quality, "quality".into()),
        (json!([]), "Failed to deserialize".into()),
      ],
    )
    .await
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_fail_body_is_not_json(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_user_server(pool).await?;
    let route = with_base_route(routes::VIDEO_JOBS);

    let broken = server
      .post(&route)
      .text("{\"file_id\":")
      .content_type("application/json")
      .await;
    let wrong_type = server.post(&route).text("compress").await;
    let empty = server.post(&route).await;

    for response in [broken, wrong_type, empty] {
      assert_eq!(response.status_code(), StatusCode::BAD_REQUEST);
      assert!(!response.json::<ErrorBody>().message.is_empty());
    }

    Ok(())
  }

  // Values

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_unsupported_values(pool: PgPool) -> Result<(), ServerError> {
    let cases = [
      (
        "operation",
        "explode",
        "Operation is not supported: explode",
      ),
      ("codec", "libx265", "Codec is not supported: libx265"),
      // Valid x264 preset in ffmpeg, but not in the allowed list
      ("preset", "ultrafast", "Preset is not supported: ultrafast"),
      (
        "quality",
        "22",
        "Quality '22' is not supported for x264 codec",
      ),
      ("format", "avi", "Extension is not supported: avi"),
    ];
    let cases = cases.map(|(field, value, message)| {
      let message = format!("Data error: {message}");
      (payload_with(&[(field, value)]), message)
    });

    assert_rejected(pool, cases.into()).await
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_empty_values(pool: PgPool) -> Result<(), ServerError> {
    let cases = [
      ("operation", "Data error: Operation is missing"),
      ("codec", "Data error: Codec is missing"),
      ("preset", "Data error: Preset is missing"),
      ("quality", "Data error: Quality is missing"),
      ("format", "Data error: Extension is missing"),
    ];
    let cases = cases.map(|(field, message)| (payload_with(&[(field, "")]), message.to_string()));

    assert_rejected(pool, cases.into()).await
  }

  // Combinations

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_fail_unsupported_combinations(pool: PgPool) -> Result<(), ServerError> {
    assert_rejected(
      pool,
      vec![
        (
          vp9_payload_with("quality", "23"),
          "Data error: Quality '23' is not supported for vp9 codec".into(),
        ),
        (
          payload_with(&[("quality", "31")]),
          "Data error: Quality '31' is not supported for x264 codec".into(),
        ),
        (
          payload_with(&[("format", "webm")]),
          "Data error: Format 'webm' supports only the libvpx-vp9 codec".into(),
        ),
        (
          vp9_payload_with("format", "mov"),
          "Data error: Format 'mov' supports only the libx264 codec".into(),
        ),
      ],
    )
    .await
  }

  // Success

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_success_x264_options(pool: PgPool) -> Result<(), ServerError> {
    let cases = [
      ("preset", "superfast"),
      ("preset", "medium"),
      ("preset", "slow"),
      ("quality", "18"),
      ("quality", "23"),
      ("quality", "28"),
      ("format", "mp4"),
      ("format", "mkv"),
      ("format", "mov"),
    ];
    let cases = cases.map(|field| {
      let payload = payload_with(&[field]);
      let options = options_of(&payload, payload["preset"].clone());
      (payload, options)
    });

    assert_accepted(pool, cases.into()).await
  }

  /// `preset` is required, but VP9 accepts any value since it has no x264-style presets. It isn't
  /// stored
  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_success_vp9_options(pool: PgPool) -> Result<(), ServerError> {
    let cases = [
      ("quality", "24"),
      ("quality", "31"),
      ("quality", "38"),
      ("format", "webm"),
      ("format", "mp4"),
      ("format", "mkv"),
      ("preset", "anything"),
    ];
    let cases = cases.map(|(field, value)| {
      let payload = vp9_payload_with(field, value);
      let options = options_of(&payload, Value::Null);
      (payload, options)
    });

    assert_accepted(pool, cases.into()).await
  }
}
