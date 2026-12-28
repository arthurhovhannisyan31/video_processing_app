use std::sync::Arc;

use axum::extract::FromRef;

use crate::core::app_state::AppState;
use crate::features::jobs::cleanup::CleanupService;
use crate::features::jobs::service::JobService;

pub struct JobState {
  pub job_service: JobService,
  pub cleanup: Arc<CleanupService>,
}

impl FromRef<AppState> for Arc<JobState> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.job_state.clone()
  }
}
