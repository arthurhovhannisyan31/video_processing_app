use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tracing::warn;

use crate::features::jobs::model::Owner;
use crate::features::video::constants::{
  WS_CONNECTION_BUFFER_SIZE, WS_MAX_CONNECTIONS_PER_OWNER, WS_STATUS_RESERVED_SIZE,
};
use crate::features::video::progress::{JobUpdate, ProgressReporter};

/// The open WebSockets of each owner
#[derive(Default)]
pub struct WsConnections {
  open: Mutex<OpenConnections>,
}

#[derive(Default)]
struct OpenConnections {
  next_id: u64,
  by_owner: HashMap<Owner, Vec<ConnectionSender>>,
}

struct ConnectionSender {
  id: u64,
  updates: mpsc::Sender<JobUpdate>,
}

/// One registered WebSocket. Dropping it removes it from `WsConnections`
pub struct WsConnection {
  connections: Arc<WsConnections>,
  id: u64,
  pub owner: Owner,
  updates: mpsc::Receiver<JobUpdate>,
}

impl WsConnections {
  /// Registers a connection, or returns `None` when the owner has too many
  pub fn connect(self: &Arc<Self>, owner: Owner) -> Option<WsConnection> {
    let mut open = self.open.lock();
    let id = open.next_id;
    let of_owner = open.by_owner.entry(owner.clone()).or_default();
    if of_owner.len() >= WS_MAX_CONNECTIONS_PER_OWNER {
      return None;
    }

    let (tx, rx) = mpsc::channel(WS_CONNECTION_BUFFER_SIZE);
    of_owner.push(ConnectionSender { id, updates: tx });
    open.next_id += 1;

    Some(WsConnection {
      connections: self.clone(),
      id,
      owner,
      updates: rx,
    })
  }

  pub fn count(&self, owner: &Owner) -> usize {
    self.open.lock().by_owner.get(owner).map_or(0, Vec::len)
  }

  /// Keeps the connections of `owner` for which `keep` is true. All sending goes through here, so
  /// every connection gets the updates in the same order
  fn retain(&self, owner: &Owner, keep: impl FnMut(&ConnectionSender) -> bool) {
    let mut open = self.open.lock();
    let Some(of_owner) = open.by_owner.get_mut(owner) else {
      return;
    };
    of_owner.retain(keep);
    if of_owner.is_empty() {
      open.by_owner.remove(owner);
    }
  }
}

impl ProgressReporter for WsConnections {
  /// Drops a connection that is too slow to take a status. Its client gets the updates sent before,
  /// then a close message, and has to reconnect and read the job again
  fn report_status(&self, owner: &Owner, update: JobUpdate) {
    self.retain(owner, |connection| {
      match connection.updates.try_send(update.clone()) {
        Ok(()) => true,
        Err(TrySendError::Closed(_)) => false,
        Err(TrySendError::Full(_)) => {
          warn!(%owner, job_id = %update.job_id, "WebSocket is too slow, closing it");
          false
        }
      }
    });
  }

  fn report_progress(&self, owner: &Owner, update: JobUpdate) {
    self.retain(owner, |connection| {
      // Leaves space for statuses, so that progress alone never gets a connection closed
      if connection.updates.capacity() > WS_STATUS_RESERVED_SIZE {
        let _ = connection.updates.try_send(update.clone());
      }
      true
    });
  }
}

impl WsConnection {
  /// The next update, or `None` once the connection was dropped for being too slow
  pub async fn recv(&mut self) -> Option<JobUpdate> {
    self.updates.recv().await
  }
}

impl Drop for WsConnection {
  fn drop(&mut self) {
    self
      .connections
      .retain(&self.owner, |connection| connection.id != self.id);
  }
}

#[cfg(test)]
mod tests {
  use futures_util::FutureExt;
  use uuid::Uuid;

  use super::*;
  use crate::core::session::SessionId;
  use crate::features::jobs::model::{JobId, JobStatus};

  fn guest() -> Owner {
    Owner::Guest(SessionId(Uuid::new_v4()))
  }

  fn received(connection: &mut WsConnection) -> Vec<JobUpdate> {
    std::iter::from_fn(|| connection.recv().now_or_never().flatten()).collect()
  }

  #[test]
  fn only_the_connections_of_the_owner_get_updates() {
    let connections = Arc::new(WsConnections::default());
    let owner = guest();
    let mut first = connections.connect(owner.clone()).unwrap();
    let mut second = connections.connect(owner.clone()).unwrap();
    let mut other = connections.connect(guest()).unwrap();
    let job_id = JobId(Uuid::new_v4());
    let updates = [
      JobUpdate::status(job_id, JobStatus::Queued, None),
      JobUpdate::processing(job_id, 0.5),
      JobUpdate::status(job_id, JobStatus::Done, None),
    ];

    connections.report_status(&owner, updates[0].clone());
    connections.report_progress(&owner, updates[1].clone());
    assert_eq!(received(&mut first), updates[..2]);
    drop(first);
    connections.report_status(&owner, updates[2].clone());

    assert_eq!(received(&mut second), updates);
    assert_eq!(received(&mut other), []);
  }

  #[test]
  fn connections_are_limited_and_removed() {
    let connections = Arc::new(WsConnections::default());
    let owner = guest();
    let mut open: Vec<_> = (0..WS_MAX_CONNECTIONS_PER_OWNER)
      .map(|_| connections.connect(owner.clone()).unwrap())
      .collect();
    assert!(connections.connect(owner.clone()).is_none());
    assert!(connections.connect(guest()).is_some());

    open.pop();
    assert!(connections.connect(owner.clone()).is_some());
    drop(open);
    assert!(connections.open.lock().by_owner.is_empty());
  }

  #[test]
  fn slow_connections_lose_progress_but_never_a_status() {
    let connections = Arc::new(WsConnections::default());
    let owner = guest();
    let mut slow = connections.connect(owner.clone()).unwrap();
    let job_id = JobId(Uuid::new_v4());
    let status = JobUpdate::status(job_id, JobStatus::Queued, None);

    for _ in 0..2 * WS_CONNECTION_BUFFER_SIZE {
      connections.report_progress(&owner, JobUpdate::processing(job_id, 0.5));
    }
    assert_eq!(connections.count(&owner), 1);
    for _ in 0..WS_STATUS_RESERVED_SIZE {
      connections.report_status(&owner, status.clone());
    }
    assert_eq!(connections.count(&owner), 1);

    // Doesn't fit any more
    connections.report_status(&owner, status.clone());
    assert_eq!(connections.count(&owner), 0);
    let received = received(&mut slow);
    assert_eq!(received.len(), WS_CONNECTION_BUFFER_SIZE);
    let statuses = received.iter().filter(|update| **update == status);
    assert_eq!(statuses.count(), WS_STATUS_RESERVED_SIZE);
    assert_eq!(slow.recv().now_or_never(), Some(None), "closed at the end");
  }
}
