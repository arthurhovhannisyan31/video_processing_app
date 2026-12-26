mod common;

/// Processing of queued jobs. Most tests call the worker directly; only the last ones start the pool
#[cfg(test)]
mod test_video_worker {
  use std::future::pending;
  use std::sync::Arc;
  use std::sync::atomic::{AtomicUsize, Ordering};
  use std::time::Duration;

  use serde_json::{Value, json};
  use sqlx::PgPool;
  use tempfile::TempDir;
  use tokio_util::sync::CancellationToken;
  use video_processing_server::core::app_config::QuotaConfig;
  use video_processing_server::core::error::{STORAGE_FULL_MESSAGE, ServerError};
  use video_processing_server::core::storage::{FileStorage, ObjectFileStorage, StorageError};
  use video_processing_server::features::files::model::{FileKind, StoredFile, object_key};
  use video_processing_server::features::files::repository::{
    FileRepository, PostgresFileRepository,
  };
  use video_processing_server::features::jobs::model::{
    JobId, JobProgress, JobStatus, JobType, Owner,
  };
  use video_processing_server::features::jobs::repository::{JobRepository, PostgresJobRepository};
  use video_processing_server::features::video::inspect::ffprobe_mapper::map_media_meta;
  use video_processing_server::features::video::inspect::ffprobe_runner::inspect_file;
  use video_processing_server::features::video::progress::JobUpdate;
  use video_processing_server::features::video::worker::pool::start_workers;

  use crate::common::repositories::{FIRST_EMAIL, UNLIMITED, guest, new_file, user};
  use crate::common::storage::StubStorage;
  use crate::common::workers::{
    WorkerSetup, get_job, queue_job, set_interrupted, wait_until, x264_options,
  };

  const VIDEO: &[u8] = include_bytes!("./fixtures/media/sample_av.mp4");

  fn in_memory() -> Arc<dyn FileStorage> {
    Arc::new(ObjectFileStorage::in_memory())
  }

  fn options(codec: &str, quality: &str, format: &str) -> Value {
    json!({
      "operation": "compress", "codec": codec, "preset": "superfast", "quality": quality,
      "format": format,
    })
  }

  async fn output(pool: &PgPool, owner: &Owner, id: JobId) -> Option<StoredFile> {
    let files = PostgresFileRepository::new(pool.clone());
    let files = files.find_for_jobs(owner, &[id]).await.unwrap();
    files.into_iter().find(|file| file.kind == FileKind::Output)
  }

  async fn logs(pool: &PgPool, owner: &Owner, id: JobId) -> Vec<(JobProgress, Option<String>)> {
    let logs = PostgresJobRepository::new(pool.clone())
      .list_logs(owner, id)
      .await
      .unwrap();
    assert!(logs.iter().all(|log| log.job_type == JobType::Processing));
    logs
      .into_iter()
      .map(|log| (log.progress, log.details))
      .collect()
  }

  async fn keys(storage: &Arc<dyn FileStorage>) -> Vec<String> {
    let objects = storage.list(None).await.unwrap();
    objects.into_iter().map(|object| object.key).collect()
  }

  async fn delete_jobs(pool: &PgPool) {
    sqlx::query_scalar!("DELETE FROM jobs RETURNING id")
      .fetch_all(pool)
      .await
      .unwrap();
  }

  /// The job failed with `message` and only its source is left
  async fn assert_failed(
    pool: &PgPool,
    storage: &Arc<dyn FileStorage>,
    owner: &Owner,
    id: JobId,
    message: &str,
  ) {
    let job = get_job(pool, owner, id).await;
    assert_eq!(job.status, JobStatus::Error);
    assert_eq!(job.error.as_deref(), Some(message));
    assert!(job.finished_at.is_some());
    assert_eq!(
      logs(pool, owner, id).await,
      [
        (JobProgress::Start, None),
        (JobProgress::Error, Some(message.to_string()))
      ]
    );
    assert_eq!(output(pool, owner, id).await, None);
    let output_prefix = format!("jobs/{id}/output");
    assert!(
      !keys(storage)
        .await
        .iter()
        .any(|key| key.starts_with(&output_prefix))
    );
  }

  // Success

  #[sqlx::test(fixtures("create_user"))]
  async fn test_every_codec_and_format(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owners = [user(&pool, FIRST_EMAIL).await, guest()];
    let cases = [
      ("libx264", "28", "mp4", "video/mp4", "H.264"),
      ("libx264", "28", "mkv", "video/x-matroska", "H.264"),
      ("libx264", "28", "mov", "video/quicktime", "H.264"),
      ("libvpx-vp9", "38", "webm", "video/webm", "VP9"),
      ("libvpx-vp9", "38", "mp4", "video/mp4", "VP9"),
      ("libvpx-vp9", "38", "mkv", "video/x-matroska", "VP9"),
    ];
    let dir = TempDir::new()?;

    for (index, (codec, quality, format, mime_type, codec_name)) in cases.into_iter().enumerate() {
      let owner = &owners[index % 2];
      let options = options(codec, quality, format);
      let id = queue_job(&pool, &storage, owner, VIDEO, options).await;
      let (worker, updates) = WorkerSetup::new(&pool, storage.clone()).build();
      assert_eq!(worker.run_next(&CancellationToken::new()).await?, Some(id));

      let job = get_job(&pool, owner, id).await;
      assert_eq!((job.status, job.attempts), (JobStatus::Done, 1), "{format}");
      assert!(job.queued_at <= job.started_at && job.started_at <= job.finished_at);
      assert_eq!(
        logs(&pool, owner, id).await,
        [(JobProgress::Start, None), (JobProgress::Finish, None)]
      );

      let file = output(&pool, owner, id).await.unwrap();
      assert!(file.is_available());
      assert_eq!(file.owner, *owner);
      assert_eq!(file.name, format!("clip_output.{format}"));
      assert_eq!(file.mime_type, mime_type);
      // The stored object is a complete video that matches the saved metadata
      let path = dir.path().join(format!("result.{format}"));
      let size = storage.copy_to_file(&file.path, &path).await?;
      assert_eq!(size as i64, file.size_bytes);
      let data = inspect_file(path.to_str().unwrap(), Duration::from_secs(20)).await?;
      let media = map_media_meta(data)?;
      assert!(media.duration_seconds > 0.0);
      assert!(media.video_streams[0].codec.contains(codec_name));
      assert_eq!(file.meta["file_size_bytes"], file.size_bytes);
      assert_eq!(
        file.meta["video_streams"][0]["codec"],
        media.video_streams[0].codec
      );

      let updates = updates.all.lock();
      let (last, before) = updates.split_last().unwrap();
      assert_eq!((last.1.status, last.1.progress), (JobStatus::Done, 1.0));
      assert!(
        before
          .iter()
          .all(|(_, u)| u.status == JobStatus::Processing)
      );
      assert!(before.is_sorted_by_key(|(_, u)| (u.progress * 1000.0) as i64));
      assert!(updates.iter().all(|(o, u)| o == owner && u.job_id == id));
    }

    Ok(())
  }

  #[sqlx::test(fixtures("create_user"))]
  async fn test_jobs_are_taken_in_queue_order(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let first_user = user(&pool, FIRST_EMAIL).await;
    let mut queued = vec![];
    for owner in [&guest(), &first_user, &guest()] {
      queued.push(queue_job(&pool, &storage, owner, b"broken", x264_options()).await);
    }

    let (worker, _) = WorkerSetup::new(&pool, storage).build();
    let shutdown = CancellationToken::new();
    for id in queued {
      assert_eq!(worker.run_next(&shutdown).await?, Some(id));
    }
    assert_eq!(worker.run_next(&shutdown).await?, None);

    Ok(())
  }

  #[sqlx::test]
  async fn test_parallel_claims_take_different_jobs(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    for _ in 0..3 {
      queue_job(&pool, &storage, &guest(), b"", x264_options()).await;
    }
    let jobs = PostgresJobRepository::new(pool);

    let (a, b, c, d) = tokio::join!(jobs.claim(), jobs.claim(), jobs.claim(), jobs.claim());
    let mut claimed: Vec<_> = [a?, b?, c?, d?].into_iter().flatten().collect();
    claimed.sort_by_key(|job| job.id.0);
    claimed.dedup_by_key(|job| job.id);
    assert_eq!(claimed.len(), 3);
    assert!(claimed.iter().all(|job| job.attempts == 1));

    Ok(())
  }

  // Failures

  type Failure = fn() -> StorageError;

  #[sqlx::test]
  async fn test_ffmpeg_error(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, b"not a video", x264_options()).await;
    WorkerSetup::new(&pool, storage.clone()).run_next().await;

    let message =
      "The video couldn't be processed. Try other options, or check that the file isn't damaged";
    assert_failed(&pool, &storage, &owner, id, message).await;

    Ok(())
  }

  #[sqlx::test]
  async fn test_timeout(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let mut setup = WorkerSetup::new(&pool, storage.clone());
    setup.config.process_timeout = Duration::from_millis(1);
    let (worker, updates) = setup.build();
    worker.run_next(&CancellationToken::new()).await?;

    let message =
      "Processing took too long and was stopped. Try a faster preset or a shorter video";
    assert_failed(&pool, &storage, &owner, id, message).await;
    let updates = updates.all.lock();
    let last = &updates.last().unwrap().1;
    assert_eq!(last.status, JobStatus::Error);
    assert_eq!(last.error.as_deref(), Some(message));

    Ok(())
  }

  #[sqlx::test]
  async fn test_missing_source(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let message = "The uploaded video isn't stored any more. Upload it again";

    // The object is gone
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let key = object_key(id, FileKind::Source, "mp4");
    storage.delete(&key).await?;
    WorkerSetup::new(&pool, storage.clone()).run_next().await;
    assert_failed(&pool, &storage, &owner, id, message).await;

    // The row says so
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    sqlx::query_scalar!(
      "UPDATE files SET deleted_at = NOW() WHERE job_id = $1 RETURNING id",
      id as _
    )
    .fetch_all(&pool)
    .await?;
    WorkerSetup::new(&pool, storage.clone()).run_next().await;
    assert_failed(&pool, &storage, &owner, id, message).await;

    Ok(())
  }

  /// The output counts towards the limits of the job's owner
  #[sqlx::test(fixtures("create_user"))]
  async fn test_full_quota(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let used = VIDEO.len() as i64;
    let owner_full = "You have used up your storage space. Delete some of your files and try again";
    let guests_full = "Storage shared by all guests is full. Sign in to use your own storage \
                       space, or try again later";
    let first_user = user(&pool, FIRST_EMAIL).await;

    for (owner, quota, message) in [
      (
        first_user,
        QuotaConfig {
          user_limit: used + 10,
          ..UNLIMITED
        },
        owner_full,
      ),
      (
        guest(),
        QuotaConfig {
          guest_limit: used + 10,
          ..UNLIMITED
        },
        owner_full,
      ),
      (
        guest(),
        QuotaConfig {
          // The guest before has a source too
          guest_total_limit: 2 * used + 10,
          ..UNLIMITED
        },
        guests_full,
      ),
    ] {
      let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
      let mut setup = WorkerSetup::new(&pool, storage.clone());
      setup.quota = quota;
      setup.run_next().await;
      assert_failed(&pool, &storage, &owner, id, message).await;
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_storage_failures_and_panic(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let cases: [(Failure, &str); 3] = [
      (|| StorageError::Full("key".into()), STORAGE_FULL_MESSAGE),
      (
        || StorageError::Unavailable("key".into()),
        "The file storage isn't available. Please try again later",
      ),
      (
        || panic!("storage bug"),
        "Something went wrong on our side. Please try again later",
      ),
    ];

    for (error, message) in cases {
      let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
      let stub = StubStorage::over(storage.clone(), move || async move { Err(error()) });
      WorkerSetup::new(&pool, stub).run_next().await;
      assert_failed(&pool, &storage, &owner, id, message).await;
    }

    Ok(())
  }

  #[sqlx::test]
  async fn test_failed_job_can_be_retried(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let stub = StubStorage::over(storage.clone(), || async {
      Err(StorageError::Other("failed".into()))
    });
    WorkerSetup::new(&pool, stub).run_next().await;
    // A leftover reservation doesn't get in the way of the next attempt
    PostgresFileRepository::new(pool.clone())
      .reserve(&owner, new_file(id, FileKind::Output), &UNLIMITED)
      .await?;

    let source = PostgresFileRepository::new(pool.clone())
      .find_for_jobs(&owner, &[id])
      .await?
      .remove(0);
    PostgresJobRepository::new(pool.clone())
      .enqueue(&owner, source.id, options("libvpx-vp9", "38", "webm"))
      .await?;
    WorkerSetup::new(&pool, storage).run_next().await;

    assert_eq!(get_job(&pool, &owner, id).await.status, JobStatus::Done);
    let file = output(&pool, &owner, id).await.unwrap();
    assert_eq!(file.name, "clip_output.webm");

    Ok(())
  }

  // Deletion

  #[sqlx::test]
  async fn test_job_deleted_while_storing(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let id = queue_job(&pool, &storage, &guest(), VIDEO, x264_options()).await;
    let stub_pool = pool.clone();
    let stub = StubStorage::over(storage.clone(), move || {
      let pool = stub_pool.clone();
      async move {
        delete_jobs(&pool).await;
        Ok(())
      }
    });
    WorkerSetup::new(&pool, stub).run_next().await;

    // The source is deleted by whoever deletes the job
    assert_eq!(
      keys(&storage).await,
      [object_key(id, FileKind::Source, "mp4")]
    );

    Ok(())
  }

  /// A trigger deletes the job right after its output is confirmed, just before it becomes `done`
  #[sqlx::test]
  async fn test_job_deleted_before_the_final_update(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let id = queue_job(&pool, &storage, &guest(), VIDEO, x264_options()).await;
    sqlx::raw_sql(
      "CREATE FUNCTION delete_job() RETURNS trigger LANGUAGE plpgsql AS $$
       BEGIN DELETE FROM jobs WHERE id = NEW.job_id; RETURN NULL; END $$;
       CREATE TRIGGER delete_job AFTER UPDATE OF stored_at ON files
       FOR EACH ROW EXECUTE FUNCTION delete_job();",
    )
    .execute(&pool)
    .await?;
    let (worker, updates) = WorkerSetup::new(&pool, storage.clone()).build();
    worker.run_next(&CancellationToken::new()).await?;

    assert_eq!(
      keys(&storage).await,
      [object_key(id, FileKind::Source, "mp4")]
    );
    let updates = updates.all.lock();
    assert!(
      updates
        .iter()
        .all(|(_, u)| u.status == JobStatus::Processing)
    );

    Ok(())
  }

  // Restarts

  #[sqlx::test(fixtures("create_user"))]
  async fn test_recovery_requeues_or_fails(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let owner = user(&pool, FIRST_EMAIL).await;
    let files = PostgresFileRepository::new(pool.clone());
    let mut ids = vec![];
    for attempts in [1, 3] {
      let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
      set_interrupted(&pool, id, attempts).await;
      files
        .reserve(&owner, new_file(id, FileKind::Output), &UNLIMITED)
        .await?;
      ids.push(id);
    }
    let queued_at = get_job(&pool, &owner, ids[0]).await.queued_at;

    let (worker, updates) = WorkerSetup::new(&pool, storage.clone()).build();
    worker.recover().await?;

    let retried = get_job(&pool, &owner, ids[0]).await;
    assert_eq!((retried.status, retried.attempts), (JobStatus::Queued, 1));
    assert_eq!((retried.queued_at, retried.started_at), (queued_at, None));
    assert_eq!(logs(&pool, &owner, ids[0]).await, []);
    let failed = get_job(&pool, &owner, ids[1]).await;
    assert_eq!((failed.status, failed.attempts), (JobStatus::Error, 3));
    let message =
      "Processing was interrupted too many times. Please try again, or use other options";
    assert_eq!(failed.error.as_deref(), Some(message));
    let reported: Vec<_> = updates.all.lock().iter().map(|(_, u)| u.clone()).collect();
    assert_eq!(
      reported,
      [
        JobUpdate::status(ids[0], JobStatus::Queued, None),
        JobUpdate::status(ids[1], JobStatus::Error, Some(message.to_string())),
      ]
    );
    for id in &ids {
      assert_eq!(output(&pool, &owner, *id).await, None);
    }

    let shutdown = CancellationToken::new();
    assert_eq!(worker.run_next(&shutdown).await?, Some(ids[0]));
    assert_eq!(worker.run_next(&shutdown).await?, None);
    let done = get_job(&pool, &owner, ids[0]).await;
    assert_eq!((done.status, done.attempts), (JobStatus::Done, 2));

    Ok(())
  }

  #[sqlx::test]
  async fn test_shutdown_requeues_while_storing(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let stub = StubStorage::over(storage.clone(), move || {
      token.cancel();
      pending()
    });
    let (worker, _) = WorkerSetup::new(&pool, stub).build();
    worker.run_next(&shutdown).await?;

    let job = get_job(&pool, &owner, id).await;
    assert_eq!((job.status, job.attempts), (JobStatus::Queued, 1));
    assert_eq!(output(&pool, &owner, id).await, None);

    Ok(())
  }

  /// `cancel` and shutdown stop ffmpeg itself, long before the encoding would be finished
  #[sqlx::test]
  async fn test_cancel_stops_ffmpeg(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let video = include_bytes!("./fixtures/media/3_4_mb.mp4");
    let slow = options("libvpx-vp9", "24", "webm");
    let id = queue_job(&pool, &storage, &owner, video, slow).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let mut setup = WorkerSetup::new(&pool, storage);
    // The first update is sent before ffmpeg starts, the others by ffmpeg
    let count = AtomicUsize::new(0);
    setup.on_update = Box::new(move |_| {
      if count.fetch_add(1, Ordering::SeqCst) == 1 {
        signal.notify_one();
      }
    });
    let running = setup.running.clone();
    let (worker, updates) = setup.build();
    assert!(!running.cancel(id), "not running yet");

    let shutdown = CancellationToken::new();
    let cancel = async {
      started.notified().await;
      assert!(running.cancel(id));
    };
    let (result, ()) = tokio::join!(worker.run_next(&shutdown), cancel);
    assert_eq!(result?, Some(id));

    assert_eq!(get_job(&pool, &owner, id).await.status, JobStatus::Queued);
    let last = updates.all.lock().last().unwrap().1.clone();
    assert_eq!((last.status, last.progress), (JobStatus::Queued, 0.0));
    assert!(!running.cancel(id), "not running any more");

    Ok(())
  }

  /// One test for all cases: the temp directory is set for the whole process
  #[sqlx::test(fixtures("create_user"))]
  async fn test_temp_files_are_removed(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), user(&pool, FIRST_EMAIL).await);
    let temp_root = TempDir::new()?;
    let is_empty = || {
      std::fs::read_dir(temp_root.path())
        .unwrap()
        .next()
        .is_none()
    };
    for _ in 0..4 {
      queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    }
    unsafe {
      std::env::set_var("TMPDIR", temp_root.path());
    }

    WorkerSetup::new(&pool, storage.clone()).run_next().await;
    assert!(is_empty(), "success");

    let mut setup = WorkerSetup::new(&pool, storage.clone());
    setup.config.process_timeout = Duration::from_millis(1);
    setup.run_next().await;
    assert!(is_empty(), "timeout");

    let stub = StubStorage::over(storage.clone(), || async { panic!("storage bug") });
    WorkerSetup::new(&pool, stub).run_next().await;
    assert!(is_empty(), "panic");

    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let mut setup = WorkerSetup::new(&pool, storage);
    setup.on_update = Box::new(move |update| {
      if update.progress > 0.0 {
        token.cancel();
      }
    });
    let (worker, _) = setup.build();
    worker.run_next(&shutdown).await?;
    assert!(is_empty(), "shutdown");

    Ok(())
  }

  // The pool

  async fn count_status(pool: &PgPool, status: &str) -> i64 {
    sqlx::query_scalar!(
      r#"SELECT COUNT(*) as "count!" FROM jobs WHERE status = $1"#,
      status
    )
    .fetch_one(pool)
    .await
    .unwrap()
  }

  /// Also covers that failing jobs and panics leave the pool running
  #[sqlx::test]
  async fn test_pool_limits_parallel_jobs(pool: PgPool) -> Result<(), ServerError> {
    let storage = in_memory();
    let interrupted = queue_job(&pool, &storage, &guest(), VIDEO, x264_options()).await;
    set_interrupted(&pool, interrupted, 1).await;
    for content in [b"broken", VIDEO, VIDEO, b"broken", VIDEO, VIDEO] {
      queue_job(&pool, &storage, &guest(), content, x264_options()).await;
    }

    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (now, max, count) = (running, peak.clone(), calls);
    let stub = StubStorage::over(storage, move || {
      let (now, max, count) = (now.clone(), max.clone(), count.clone());
      async move {
        max.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        now.fetch_sub(1, Ordering::SeqCst);
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
          panic!("storage bug");
        }
        Ok(())
      }
    });
    let (worker, _) = WorkerSetup::new(&pool, stub).build();
    let shutdown = CancellationToken::new();
    let workers = start_workers(worker, 2, shutdown.clone());

    wait_until(|| async { count_status(&pool, "done").await == 4 }).await;
    wait_until(|| async { count_status(&pool, "error").await == 3 }).await;
    assert_eq!(peak.load(Ordering::SeqCst), 2);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(3), workers)
      .await
      .expect("idle workers stop at once")?;

    Ok(())
  }

  /// The table is missing for a while, so claims fail at first and the final update later
  #[sqlx::test]
  async fn test_pool_survives_database_errors(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    let rename = async |from: &str, to: &str| {
      let sql = format!("ALTER TABLE {from} RENAME TO {to}");
      sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&pool).await
    };
    rename("job_logs", "hidden").await?;

    let (worker, _) = WorkerSetup::new(&pool, storage).build();
    let signal = worker.clone();
    let shutdown = CancellationToken::new();
    let workers = start_workers(worker, 1, shutdown.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get_job(&pool, &owner, id).await.status, JobStatus::Queued);

    rename("hidden", "job_logs").await?;
    signal.queue_signal().notify_one();
    wait_until(|| async { count_status(&pool, "done").await == 1 }).await;

    shutdown.cancel();
    workers.await?;

    Ok(())
  }

  /// The final update fails once; the finished output isn't lost
  #[sqlx::test]
  async fn test_final_update_is_tried_again(pool: PgPool) -> Result<(), ServerError> {
    let (storage, owner) = (in_memory(), guest());
    let id = queue_job(&pool, &storage, &owner, VIDEO, x264_options()).await;
    // Sequences aren't rolled back, so only the first update to `done` fails
    sqlx::raw_sql(
      "CREATE SEQUENCE tries;
       CREATE FUNCTION fail_once() RETURNS trigger LANGUAGE plpgsql AS $$
       BEGIN IF nextval('tries') = 1 THEN RAISE 'down'; END IF; RETURN NEW; END $$;
       CREATE TRIGGER fail_once BEFORE UPDATE ON jobs FOR EACH ROW
       WHEN (NEW.status = 'done') EXECUTE FUNCTION fail_once();",
    )
    .execute(&pool)
    .await?;
    WorkerSetup::new(&pool, storage).run_next().await;

    assert_eq!(get_job(&pool, &owner, id).await.status, JobStatus::Done);
    assert!(output(&pool, &owner, id).await.unwrap().is_available());

    Ok(())
  }
}
