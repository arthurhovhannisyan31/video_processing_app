use std::sync::Arc;

use axum::extract::FromRef;

use crate::core::app_state::AppState;
use crate::features::jobs::service::JobService;

pub struct JobState {
  pub job_service: JobService,
}

impl FromRef<AppState> for Arc<JobState> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.job_state.clone()
  }
}
