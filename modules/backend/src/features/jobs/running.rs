use std::collections::HashMap;

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::features::jobs::model::JobId;

/// The jobs that workers process right now, so that they can be cancelled
#[derive(Default)]
pub struct RunningJobs {
  tokens: Mutex<HashMap<JobId, CancellationToken>>,
}

impl RunningJobs {
  /// Registers a job. The returned token is cancelled by `cancel` and together with `parent`
  pub fn start(&self, id: JobId, parent: &CancellationToken) -> CancellationToken {
    let token = parent.child_token();
    self.tokens.lock().insert(id, token.clone());

    token
  }

  pub fn finish(&self, id: JobId) {
    self.tokens.lock().remove(&id);
  }

  /// Stops the processing of a job. Returns `false` when it isn't running. A job that still exists
  /// goes back to the queue, so delete it first to stop it for good
  pub fn cancel(&self, id: JobId) -> bool {
    let tokens = self.tokens.lock();
    let token = tokens.get(&id);
    if let Some(token) = token {
      token.cancel();
    }

    token.is_some()
  }
}
