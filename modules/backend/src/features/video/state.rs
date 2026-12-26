use std::sync::Arc;

use axum::extract::FromRef;

use crate::core::app_state::AppState;
use crate::features::video::connections::WsConnections;
use crate::features::video::service::VideoService;
use crate::features::video::worker::job_worker::JobWorker;

pub struct VideoState {
  pub video_service: VideoService,
  pub job_worker: Arc<JobWorker>,
  pub connections: Arc<WsConnections>,
}

impl FromRef<AppState> for Arc<VideoState> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.video_state.clone()
  }
}
