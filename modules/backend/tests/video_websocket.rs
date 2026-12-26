mod common;
use common::utils;

/// Who gets which job updates over `/video/ws`. The buffering of slow connections is covered by the
/// unit tests of `features/video/connections.rs`
#[cfg(test)]
mod test_video_websocket {
  use std::time::Duration;

  use axum::body::Bytes;
  use axum::http::{HeaderName, StatusCode, header};
  use axum_test::multipart::{MultipartForm, Part};
  use axum_test::{TestServer, TestWebSocket, WsMessage};
  use serde_json::{Value, json};
  use sqlx::PgPool;
  use tokio::time::{Instant, timeout};
  use tokio_util::sync::CancellationToken;
  use uuid::Uuid;
  use video_processing_server::core::app_state::AppState;
  use video_processing_server::core::error::ServerError;
  use video_processing_server::core::session::SessionId;
  use video_processing_server::features::files::model::{FileKind, object_key};
  use video_processing_server::features::jobs::model::{JobId, JobStatus, Owner};
  use video_processing_server::features::video::progress::{JobUpdate, ProgressReporter};
  use video_processing_server::router::routes;

  use crate::common::repositories::{FIRST_EMAIL, SECOND_EMAIL, guest, user};
  use crate::common::workers::wait_until;
  use crate::utils::{
    allowed_origin, get_authorization_token, processing_payload, setup_app, with_base_route,
  };

  const VIDEO: &[u8] = include_bytes!("./fixtures/media/sample_av.mp4");

  type Headers = Vec<(HeaderName, String)>;

  async fn app(pool: &PgPool) -> Result<(TestServer, AppState), ServerError> {
    let (router, app_state) = setup_app(pool.clone()).await?;

    Ok((
      TestServer::builder().http_transport().build(router),
      app_state,
    ))
  }

  fn guest_headers(owner: &Owner) -> Headers {
    let Owner::Guest(SessionId(session)) = owner else {
      panic!("not a guest")
    };

    vec![
      (header::COOKIE, format!("session={session}")),
      (header::ORIGIN, allowed_origin()),
    ]
  }

  async fn user_headers(server: &TestServer) -> Headers {
    vec![(header::AUTHORIZATION, get_authorization_token(server).await)]
  }

  async fn connect(server: &TestServer, headers: &Headers) -> TestWebSocket {
    let mut request = server.get_websocket(&with_base_route(routes::VIDEO_WEB_SOCKET));
    for (name, value) in headers {
      request = request.add_header(name.clone(), value.clone());
    }

    request.await.into_websocket().await
  }

  async fn receive(client: &mut TestWebSocket) -> JobUpdate {
    timeout(Duration::from_secs(20), client.receive_json())
      .await
      .expect("a message arrives")
  }

  /// The pong is the next message, so no update was sent before
  async fn assert_nothing_received(client: &mut TestWebSocket) {
    client.send_message(WsMessage::Ping(Bytes::new())).await;
    assert!(client.receive_message().await.is_pong());
  }

  fn close_code(message: WsMessage) -> u16 {
    let WsMessage::Close(Some(frame)) = message else {
      panic!("not a close message: {message:?}")
    };
    frame.code.into()
  }

  fn new_job_id() -> JobId {
    JobId(Uuid::new_v4())
  }

  fn queued() -> JobUpdate {
    JobUpdate::status(new_job_id(), JobStatus::Queued, None)
  }

  /// Uploads a video over the API and returns its job and file id
  async fn upload(server: &TestServer, headers: &Headers) -> (JobId, String) {
    let part = Part::bytes(VIDEO).file_name("same name.mp4");
    let mut request = server
      .post(&with_base_route(routes::VIDEO_INSPECT))
      .multipart(MultipartForm::new().add_part("video", part));
    for (name, value) in headers {
      request = request.add_header(name.clone(), value.clone());
    }
    let body = request.await.json::<Value>();

    (
      JobId(body["job_id"].as_str().unwrap().parse().unwrap()),
      body["file_id"].as_str().unwrap().to_string(),
    )
  }

  async fn enqueue(server: &TestServer, headers: &Headers, file_id: &str) {
    let mut request = server
      .post(&with_base_route(routes::VIDEO_JOBS))
      .json(&processing_payload(file_id));
    for (name, value) in headers {
      request = request.add_header(name.clone(), value.clone());
    }
    request.await.assert_status(StatusCode::ACCEPTED);
  }

  // Connections

  #[sqlx::test(fixtures("create_user"))]
  async fn test_all_connections_get_the_same_messages(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let connections = &app_state.video_state.connections;
    let guest = guest();
    let cases = [
      (guest.clone(), guest_headers(&guest)),
      (user(&pool, FIRST_EMAIL).await, user_headers(&server).await),
    ];

    for (owner, headers) in cases {
      let mut first = connect(&server, &headers).await;
      let mut second = connect(&server, &headers).await;
      let job_id = new_job_id();
      let updates = [
        JobUpdate::status(job_id, JobStatus::Queued, None),
        JobUpdate::processing(job_id, 0.25),
        JobUpdate::status(job_id, JobStatus::Error, Some("Reason".to_string())),
      ];
      connections.report_status(&owner, updates[0].clone());
      connections.report_progress(&owner, updates[1].clone());
      connections.report_status(&owner, updates[2].clone());
      for client in [&mut first, &mut second] {
        for update in &updates {
          assert_eq!(receive(client).await, *update);
        }
      }

      first.close().await;
      wait_until(|| async { connections.count(&owner) == 1 }).await;
      connections.report_status(&owner, updates[0].clone());
      assert_eq!(receive(&mut second).await, updates[0]);

      // Lost without a close message
      drop(second);
      wait_until(|| async { connections.count(&owner) == 0 }).await;
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_message_format(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let owner = guest();
    let mut client = connect(&server, &guest_headers(&owner)).await;
    let job_id = new_job_id();

    app_state
      .video_state
      .connections
      .report_progress(&owner, JobUpdate::processing(job_id, 0.5));
    assert_eq!(
      client.receive_json::<Value>().await,
      json!({ "job_id": job_id, "status": "processing", "progress": 0.5, "error": null })
    );

    Ok(())
  }

  /// Includes a guest and a user in the same browser: the user's requests carry both cookies
  #[sqlx::test(fixtures("create_user", "create_second_user"))]
  async fn test_owners_are_separate(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let connections = &app_state.video_state.connections;
    let owners = [
      guest(),
      guest(),
      user(&pool, FIRST_EMAIL).await,
      user(&pool, SECOND_EMAIL).await,
    ];
    let token = get_authorization_token(&server).await;
    let token = token.trim_start_matches("Bearer ");
    let mut browser_user = guest_headers(&owners[0]);
    browser_user[0].1 += &format!("; access_token={token}");
    // The second user isn't connected
    let mut clients = [
      connect(&server, &guest_headers(&owners[0])).await,
      connect(&server, &guest_headers(&owners[1])).await,
      connect(&server, &browser_user).await,
    ];

    for (index, owner) in owners.iter().enumerate() {
      let update = queued();
      connections.report_status(owner, update.clone());
      for (client_index, client) in clients.iter_mut().enumerate() {
        if client_index == index {
          assert_eq!(receive(client).await, update);
        }
        assert_nothing_received(client).await;
      }
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_connection_limit(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let connections = &app_state.video_state.connections;
    let owner = guest();
    let headers = guest_headers(&owner);
    let mut clients = vec![];
    for _ in 0..10 {
      clients.push(connect(&server, &headers).await);
    }

    let mut rejected = connect(&server, &headers).await;
    assert_eq!(close_code(rejected.receive_message().await), 1008);
    assert_eq!(connections.count(&owner), 10);
    // Another owner isn't affected, and neither are the open connections
    assert_nothing_received(&mut connect(&server, &guest_headers(&guest())).await).await;
    let update = queued();
    connections.report_status(&owner, update.clone());
    for client in &mut clients {
      assert_eq!(receive(client).await, update);
    }

    clients.pop().unwrap().close().await;
    wait_until(|| async { connections.count(&owner) == 9 }).await;
    assert_nothing_received(&mut connect(&server, &headers).await).await;

    Ok(())
  }

  /// A client that doesn't read fills the network buffers and then its queue
  #[sqlx::test]
  async fn test_slow_client_is_closed_and_blocks_nobody(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let connections = &app_state.video_state.connections;
    let owner = guest();
    let headers = guest_headers(&owner);
    let mut slow = connect(&server, &headers).await;
    let mut other = connect(&server, &headers).await;
    let big = JobUpdate::status(new_job_id(), JobStatus::Error, Some("x".repeat(1_000_000)));

    let mut sent = 0;
    while connections.count(&owner) == 2 {
      assert!(sent < 500, "the slow connection is closed at some point");
      let start = Instant::now();
      connections.report_status(&owner, big.clone());
      assert!(start.elapsed() < Duration::from_secs(1));
      assert_eq!(receive(&mut other).await, big);
      sent += 1;
    }

    // What was sent before still arrives, then the client is told to reconnect
    for _ in 0..sent - 1 {
      assert_eq!(receive(&mut slow).await, big);
    }
    assert_eq!(close_code(slow.receive_message().await), 1013);

    Ok(())
  }

  // Processing

  /// Two uploads with the same name, processed at the same time
  #[sqlx::test(fixtures("create_user"))]
  async fn test_updates_from_queue_to_download(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let headers = user_headers(&server).await;
    let (first, first_file) = upload(&server, &headers).await;
    let (second, second_file) = upload(&server, &headers).await;
    let mut client = connect(&server, &headers).await;
    let mut other_client = connect(&server, &headers).await;
    // Uploading isn't reported
    assert_nothing_received(&mut client).await;
    assert_nothing_received(&mut other_client).await;

    for (job_id, file_id) in [(first, first_file), (second, second_file)] {
      enqueue(&server, &headers, &file_id).await;
      let update = receive(&mut client).await;
      assert_eq!(update, JobUpdate::status(job_id, JobStatus::Queued, None));
    }

    let worker = &app_state.video_state.job_worker;
    let shutdown = CancellationToken::new();
    let watch = async {
      let mut updates = vec![];
      let mut done = 0;
      while done < 2 {
        let update = receive(&mut client).await;
        if update.status == JobStatus::Done {
          done += 1;
          let path = routes::VIDEO_JOBS_BY_ID_FILES
            .replace("{id}", &update.job_id.to_string())
            .replace("{kind}", "output");
          let mut request = server.get(&with_base_route(&path));
          for (name, value) in &headers {
            request = request.add_header(name.clone(), value.clone());
          }
          request.await.assert_status(StatusCode::OK);
        }
        updates.push(update);
      }
      updates
    };
    let (a, b, updates) = tokio::join!(
      worker.run_next(&shutdown),
      worker.run_next(&shutdown),
      watch
    );
    assert!(a?.is_some() && b?.is_some());

    for job_id in [first, second] {
      let of_job: Vec<_> = updates.iter().filter(|u| u.job_id == job_id).collect();
      let (last, processing) = of_job.split_last().unwrap();
      assert_eq!(**last, JobUpdate::status(job_id, JobStatus::Done, None));
      assert_eq!(*processing[0], JobUpdate::processing(job_id, 0.0));
      assert!(processing.len() > 1, "ffmpeg progress is sent");
      assert!(processing.iter().all(|u| u.status == JobStatus::Processing));
      assert!(processing.is_sorted_by(|a, b| a.progress <= b.progress));
    }
    let mut other_updates = vec![];
    for _ in 0..updates.len() + 2 {
      other_updates.push(receive(&mut other_client).await);
    }
    assert_eq!(other_updates[2..], updates);

    Ok(())
  }

  #[sqlx::test]
  async fn test_failure_and_retry(pool: PgPool) -> Result<(), ServerError> {
    let (server, app_state) = app(&pool).await?;
    let headers = guest_headers(&guest());
    let (job_id, file_id) = upload(&server, &headers).await;
    let mut client = connect(&server, &headers).await;
    let key = object_key(job_id, FileKind::Source, "mp4");
    app_state.storage.delete(&key).await?;

    for _ in 0..2 {
      enqueue(&server, &headers, &file_id).await;
      let worker = &app_state.video_state.job_worker;
      worker.run_next(&CancellationToken::new()).await?;

      let message = "The uploaded video isn't stored any more. Upload it again";
      for (status, error) in [
        (JobStatus::Queued, None),
        (JobStatus::Processing, None),
        (JobStatus::Error, Some(message.to_string())),
      ] {
        let expected = JobUpdate::status(job_id, status, error);
        assert_eq!(receive(&mut client).await, expected);
      }
    }
    assert_nothing_received(&mut client).await;

    Ok(())
  }
}
