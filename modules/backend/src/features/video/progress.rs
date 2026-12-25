//! How the workers tell clients about a job, without knowing about WebSockets

use std::collections::HashMap;

use parking_lot::RwLock;
use tokio::sync::mpsc;
use tracing::warn;

use crate::features::jobs::model::{JobId, JobStatus, Owner};
use crate::features::video::model::VideoStateProgress;

/// State of a job after a status change or while it is processed
#[derive(Debug, Clone, PartialEq)]
pub struct JobUpdate {
  pub job_id: JobId,
  pub file_name: String,
  pub status: JobStatus,
  /// 0 to 1
  pub progress: f64,
  /// Safe to show; only set in status `error`
  pub error: Option<String>,
}

pub trait ProgressReporter: Send + Sync {
  /// Called from the worker, so it must not block. Final statuses are reported after they are saved
  fn report(&self, owner: &Owner, update: JobUpdate);
}

/// The open WebSocket of each owner
#[derive(Default)]
pub struct WsConnections {
  pub map: RwLock<HashMap<Owner, mpsc::Sender<VideoStateProgress>>>,
}

impl ProgressReporter for WsConnections {
  fn report(&self, owner: &Owner, update: JobUpdate) {
    // The current message can't express the other statuses
    if !matches!(update.status, JobStatus::Processing | JobStatus::Done) {
      return;
    }
    let Some(tx) = self.map.read().get(owner).cloned() else {
      return;
    };
    let message = VideoStateProgress {
      file_name: update.file_name,
      value: update.progress,
      done: update.status == JobStatus::Done,
    };
    if let Err(err) = tx.try_send(message) {
      warn!(job_id = %update.job_id, error = %err, "Failed to send job progress");
    }
  }
}

#[cfg(test)]
mod tests {
  use uuid::Uuid;

  use super::*;
  use crate::core::session::SessionId;

  #[test]
  fn only_the_owner_gets_messages() {
    let connections = WsConnections::default();
    let owner = Owner::Guest(SessionId(Uuid::new_v4()));
    let (tx, mut rx) = mpsc::channel(1);
    connections.map.write().insert(owner.clone(), tx);
    let update = |status, progress| JobUpdate {
      job_id: JobId(Uuid::new_v4()),
      file_name: "video.mp4".to_string(),
      status,
      progress,
      error: None,
    };

    let other = Owner::Guest(SessionId(Uuid::new_v4()));
    connections.report(&other, update(JobStatus::Processing, 0.1));
    connections.report(&owner, update(JobStatus::Error, 0.2));
    assert!(rx.try_recv().is_err());

    connections.report(&owner, update(JobStatus::Processing, 0.3));
    // Dropped, because the channel is full; it must not block
    connections.report(&owner, update(JobStatus::Processing, 0.4));
    let message = rx.try_recv().unwrap();
    assert_eq!((message.value, message.done), (0.3, false));

    connections.report(&owner, update(JobStatus::Done, 1.0));
    assert!(rx.try_recv().unwrap().done);
  }
}
