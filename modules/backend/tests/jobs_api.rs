mod common;
use common::utils;

/// List, details and logs of jobs. The `create_jobs` fixture has two users, two guests and jobs in
/// every status.
#[cfg(test)]
mod test_jobs_api {
  use std::collections::HashSet;

  use axum::http::{StatusCode, header};
  use axum_test::{TestResponse, TestServer};
  use chrono::{DateTime, TimeDelta, Utc};
  use serde_json::{Value, json};
  use sqlx::PgPool;
  use video_processing_server::core::app_config::AppConfig;
  use video_processing_server::core::error::{ErrorBody, ServerError};
  use video_processing_server::features::auth::dto::{AuthRequest, AuthResponse};
  use video_processing_server::features::jobs::dto::{JobListItem, JobListResponse, OwnerKind};
  use video_processing_server::features::jobs::model::{JobProgress, JobStatus, JobType};
  use video_processing_server::router::routes;

  use crate::common::repositories::{FIRST_EMAIL, SECOND_EMAIL};
  use crate::utils::{setup_guest_server, setup_router, with_base_route};

  const FIRST_GUEST: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
  const SECOND_GUEST: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
  const UNKNOWN_JOB: &str = "e0000000-0000-4000-8000-000000000001";

  /// Id of a job in the fixture: `a` and `b` for the users, `c` and `d` for the guests
  fn job_id(owner: char, number: u8) -> String {
    format!("{owner}0000000-0000-4000-8000-{number:012}")
  }

  async fn user_server(pool: &PgPool, email: &str) -> Result<TestServer, ServerError> {
    let mut server = TestServer::new(setup_router(pool.clone()).await?);
    let token = server
      .post(&with_base_route(routes::LOGIN))
      .json(&AuthRequest {
        email: email.into(),
        password: "Testtest1!".into(),
      })
      .expect_success()
      .await
      .json::<AuthResponse>()
      .token;
    server.add_header(header::AUTHORIZATION, format!("Bearer {token}"));

    Ok(server)
  }

  async fn guest_server(pool: &PgPool, session_id: &str) -> Result<TestServer, ServerError> {
    let mut server = TestServer::new(setup_router(pool.clone()).await?);
    server.add_header(header::COOKIE, format!("session={session_id}"));

    Ok(server)
  }

  /// Each owner's client with the prefix of its job ids
  async fn owner_servers(pool: &PgPool) -> Result<Vec<(char, TestServer)>, ServerError> {
    Ok(vec![
      ('a', user_server(pool, FIRST_EMAIL).await?),
      ('b', user_server(pool, SECOND_EMAIL).await?),
      ('c', guest_server(pool, FIRST_GUEST).await?),
      ('d', guest_server(pool, SECOND_GUEST).await?),
    ])
  }

  async fn get_list(server: &TestServer, query: &str) -> TestResponse {
    server
      .get(&format!("{}{query}", with_base_route(routes::VIDEO_JOBS)))
      .await
  }

  async fn list(server: &TestServer, query: &str) -> JobListResponse {
    let response = get_list(server, query).await;
    assert_eq!(response.status_code(), StatusCode::OK, "{query}");
    response.json()
  }

  async fn get_job(server: &TestServer, id: &str) -> TestResponse {
    let route = with_base_route(routes::VIDEO_JOBS_BY_ID).replace("{id}", id);
    server.get(&route).await
  }

  async fn get_logs(server: &TestServer, id: &str) -> TestResponse {
    let route = with_base_route(routes::VIDEO_JOBS_BY_ID_LOGS).replace("{id}", id);
    server.get(&route).await
  }

  fn ids(response: &JobListResponse) -> Vec<String> {
    let ids = response.items.iter();
    ids.map(|item| item.summary.id.to_string()).collect()
  }

  fn assert_not_found(response: TestResponse, case: &str) {
    assert_eq!(response.status_code(), StatusCode::NOT_FOUND, "{case}");
    assert_eq!(
      response.json::<ErrorBody>().message,
      "Job not found",
      "{case}"
    );
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_list_is_ordered_and_scoped_by_owner(pool: PgPool) -> Result<(), ServerError> {
    // Newest first; 07 and 08 have the same timestamp, so the id decides
    let expected = [
      ('a', vec![7, 8, 6, 5, 4, 3, 2, 1]),
      ('b', vec![1]),
      ('c', vec![2, 1]),
      ('d', vec![1]),
    ];

    for ((owner, server), (_, numbers)) in owner_servers(&pool).await?.iter().zip(expected) {
      let response = list(server, "").await;
      let expected: Vec<String> = numbers.iter().map(|n| job_id(*owner, *n)).collect();
      assert_eq!(ids(&response), expected);
      assert_eq!(response.total, expected.len() as i64);
      assert_eq!((response.limit, response.offset), (20, 0));
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_list_pages(pool: PgPool) -> Result<(), ServerError> {
    let server = user_server(&pool, FIRST_EMAIL).await?;
    let all = ids(&list(&server, "").await);

    // The page border falls between the two jobs with the same timestamp
    for (query, expected) in [
      ("?limit=1", &all[..1]),
      ("?limit=1&offset=1", &all[1..2]),
      ("?limit=3&offset=6", &all[6..]),
      ("?limit=100", &all[..]),
      ("?offset=7", &all[7..]),
      ("?offset=8", &[]),
      ("?offset=9223372036854775807", &[]),
    ] {
      let page = list(&server, query).await;
      assert_eq!(ids(&page), expected, "{query}");
      assert_eq!(page.total, 8, "{query}");
    }

    let page = list(&server, "?limit=3&offset=6").await;
    assert_eq!((page.limit, page.offset), (3, 6));

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_invalid_paging(pool: PgPool) -> Result<(), ServerError> {
    let server = user_server(&pool, FIRST_EMAIL).await?;

    for (query, message) in [
      ("?limit=0", "limit must be between 1 and 100"),
      ("?limit=101", "limit must be between 1 and 100"),
      ("?limit=-1", "limit must be between 1 and 100"),
      ("?offset=-1", "offset must be 0 or more"),
      ("?limit=ten", "invalid digit"),
      ("?limit=", "cannot parse integer"),
      ("?offset=1.5", "invalid digit"),
      ("?offset=9223372036854775808", "number too large"),
    ] {
      let response = get_list(&server, query).await;
      assert_eq!(response.status_code(), StatusCode::BAD_REQUEST, "{query}");
      let body = response.json::<ErrorBody>();
      assert!(body.message.contains(message), "{query}: {}", body.message);
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_list_items_in_every_status(pool: PgPool) -> Result<(), ServerError> {
    let server = user_server(&pool, FIRST_EMAIL).await?;
    let response = list(&server, "").await;
    let statuses: HashSet<JobStatus> = response.items.iter().map(|i| i.summary.status).collect();
    assert_eq!(statuses.len(), 7, "the fixture covers every status");

    for item in response.items {
      let JobListItem {
        summary,
        latest_log,
        source,
        output,
      } = item;
      let status = summary.status;
      let latest_log = latest_log.unwrap();
      assert_eq!(latest_log.job_type, JobType::Inspection, "{status}");
      let progress = match status {
        JobStatus::Inspecting => JobProgress::Start,
        JobStatus::Error => JobProgress::Error,
        _ => JobProgress::Finish,
      };
      assert_eq!(latest_log.progress, progress, "{status}");
      assert_eq!(output.is_some(), status == JobStatus::Done, "{status}");

      if status == JobStatus::Error {
        assert_eq!(source, None);
        assert_eq!(summary.file_name, None);
        assert_eq!(summary.error.as_deref(), Some("Broken file"));
        assert_eq!(latest_log.details.as_deref(), Some("Broken file"));
      } else {
        // Not stored yet while inspecting, gone once expired
        let is_available = !matches!(status, JobStatus::Inspecting | JobStatus::Expired);
        let source = source.unwrap();
        assert_eq!(source.is_available, is_available, "{status}");
        assert_eq!(Some(source.name), summary.file_name, "{status}");
        assert_eq!(summary.error, None, "{status}");
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_owner_and_expiry(pool: PgPool) -> Result<(), ServerError> {
    let retention = TimeDelta::from_std(AppConfig::from_env()?.guest_retention).unwrap();

    for (owner, server) in owner_servers(&pool).await? {
      let is_guest = matches!(owner, 'c' | 'd');
      let summary = list(&server, "").await.items.remove(0).summary;
      let details = get_job(&server, &summary.id.to_string())
        .await
        .json::<Value>();

      if is_guest {
        let expires_at = summary.updated_at + retention;
        assert_eq!(summary.owner, OwnerKind::Guest);
        assert_eq!(summary.expires_at, Some(expires_at));
        assert_eq!(details["owner"], "guest");
        let shown: DateTime<Utc> = details["expires_at"].as_str().unwrap().parse().unwrap();
        assert_eq!(shown, expires_at);
      } else {
        assert_eq!(summary.owner, OwnerKind::User);
        assert_eq!(details["owner"], "user");
        assert!(details.get("expires_at").is_none(), "only for guests");
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_job_details(pool: PgPool) -> Result<(), ServerError> {
    let server = user_server(&pool, FIRST_EMAIL).await?;

    let response = get_job(&server, &job_id('a', 5)).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let job = response.json::<Value>();
    assert_eq!(job["id"], job_id('a', 5));
    assert_eq!(job["status"], "done");
    assert_eq!(job["file_name"], "five.mp4");
    assert_eq!(job["options"], json!({ "codec": "libx264" }));
    assert_eq!(job["queued_at"], "2026-01-01T05:01:00Z");
    assert_eq!(job["started_at"], "2026-01-01T05:02:00Z");
    assert_eq!(job["finished_at"], "2026-01-01T05:03:00Z");
    assert_eq!(job["source"]["size_bytes"], 1000);
    assert_eq!(job["source"]["is_available"], true);
    assert_eq!(job["source"]["metadata"]["duration_seconds"], 1.5);
    assert_eq!(
      job["source"]["metadata"]["video_streams"][0]["codec"],
      "h264"
    );
    assert_eq!(job["output"]["mime_type"], "video/webm");
    // The output's metadata in the fixture is unreadable
    assert_eq!(job["output"]["metadata"], Value::Null);

    let failed = get_job(&server, &job_id('a', 6)).await.json::<Value>();
    assert_eq!(failed["error"], "Broken file");
    assert_eq!(failed["source"], Value::Null);
    assert_eq!(failed["output"], Value::Null);

    let expired = get_job(&server, &job_id('a', 7)).await.json::<Value>();
    assert_eq!(expired["status"], "expired");
    assert_eq!(expired["source"]["is_available"], false);
    assert_eq!(expired["source"]["metadata"]["duration_seconds"], 1.5);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_job_logs_are_oldest_first(pool: PgPool) -> Result<(), ServerError> {
    let server = user_server(&pool, FIRST_EMAIL).await?;

    let response = get_logs(&server, &job_id('a', 6)).await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let logs = response.json::<Vec<Value>>();
    let steps: Vec<_> = logs
      .iter()
      .map(|log| (&log["type"], &log["progress"], &log["details"]))
      .collect();
    assert_eq!(
      steps,
      [
        (&json!("inspection"), &json!("start"), &Value::Null),
        (&json!("inspection"), &json!("error"), &json!("Broken file")),
      ]
    );

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_job_of_another_owner_is_not_found(pool: PgPool) -> Result<(), ServerError> {
    let servers = owner_servers(&pool).await?;

    for (caller, server) in &servers {
      for (owner, _) in &servers {
        let id = job_id(*owner, 1);
        let case = format!("{caller} opens a job of {owner}");
        let job = get_job(server, &id).await;
        let logs = get_logs(server, &id).await;
        if caller == owner {
          assert_eq!(job.status_code(), StatusCode::OK, "{case}");
          assert_eq!(logs.status_code(), StatusCode::OK, "{case}");
        } else {
          assert_not_found(job, &case);
          assert_not_found(logs, &case);
        }
      }

      for id in [UNKNOWN_JOB, "not-a-uuid"] {
        assert_not_found(get_job(server, id).await, id);
        assert_not_found(get_logs(server, id).await, id);
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_new_guest_has_no_jobs(pool: PgPool) -> Result<(), ServerError> {
    let server = setup_guest_server(pool).await?;

    let response = list(&server, "").await;
    assert!(response.items.is_empty());
    assert_eq!(response.total, 0);

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_signed_in_user_doesnt_see_guest_jobs(pool: PgPool) -> Result<(), ServerError> {
    let mut server = user_server(&pool, SECOND_EMAIL).await?;
    server.add_header(header::COOKIE, format!("session={FIRST_GUEST}"));

    assert_eq!(ids(&list(&server, "").await), [job_id('b', 1)]);
    assert_not_found(get_job(&server, &job_id('c', 1)).await, "guest job");

    Ok(())
  }

  #[sqlx::test(fixtures("create_user", "create_second_user", "create_jobs"))]
  async fn test_responses_have_no_storage_path_or_session_id(
    pool: PgPool,
  ) -> Result<(), ServerError> {
    for (owner, server) in owner_servers(&pool).await? {
      let page = get_list(&server, "").await;
      let mut bodies = vec![page.text()];
      for id in ids(&page.json()) {
        bodies.push(get_job(&server, &id).await.text());
        bodies.push(get_logs(&server, &id).await.text());
      }

      for body in bodies {
        for secret in ["jobs/", "\"path\"", FIRST_GUEST, SECOND_GUEST] {
          assert!(!body.contains(secret), "{owner}: {secret} in {body}");
        }
      }
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_invalid_token_is_unauthorized(pool: PgPool) -> Result<(), ServerError> {
    let mut server = TestServer::new(setup_router(pool).await?);
    server.add_header(header::AUTHORIZATION, "Bearer invalid");

    for response in [
      get_list(&server, "").await,
      get_job(&server, UNKNOWN_JOB).await,
      get_logs(&server, UNKNOWN_JOB).await,
    ] {
      assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
    }

    Ok(())
  }
}
