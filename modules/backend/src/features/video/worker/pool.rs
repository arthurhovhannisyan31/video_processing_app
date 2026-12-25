//! Runs the workers in the background until shutdown

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

use crate::features::video::constants::WORKER_POLL_INTERVAL;
use crate::features::video::worker::job_worker::JobWorker;

/// Requeues interrupted jobs, then starts `count` workers. The returned task ends once `shutdown` is
/// cancelled and every worker has stopped its job
pub fn start_workers(
  worker: Arc<JobWorker>,
  count: usize,
  shutdown: CancellationToken,
) -> JoinHandle<()> {
  tokio::spawn(async move {
    // No worker runs yet, so every job in `processing` is left from the last run
    while let Err(err) = worker.recover().await {
      error!(error = %err, "Failed to recover interrupted jobs");
      tokio::select! {
        _ = shutdown.cancelled() => return,
        _ = sleep(WORKER_POLL_INTERVAL) => {}
      }
    }

    info!(count, "Workers started");
    let mut tasks = JoinSet::new();
    for _ in 0..count {
      tasks.spawn(run_worker(worker.clone(), shutdown.clone()));
    }
    while let Some(result) = tasks.join_next().await {
      if let Err(err) = result {
        error!(error = %err, "Worker task failed");
      }
    }
    info!("Workers stopped");
  })
}

async fn run_worker(worker: Arc<JobWorker>, shutdown: CancellationToken) {
  while !shutdown.is_cancelled() {
    // Processing catches its own panics to fail the job; this one keeps the worker alive in any case
    let has_worked = match AssertUnwindSafe(worker.run_next(&shutdown))
      .catch_unwind()
      .await
    {
      Ok(Ok(job_id)) => job_id.is_some(),
      Ok(Err(err)) => {
        error!(error = %err, "Failed to claim a job");
        false
      }
      Err(_) => {
        error!("Worker panicked");
        false
      }
    };
    if has_worked {
      continue;
    }

    tokio::select! {
      _ = shutdown.cancelled() => {}
      _ = worker.queue_signal().notified() => {}
      _ = sleep(WORKER_POLL_INTERVAL) => {}
    }
  }
}
