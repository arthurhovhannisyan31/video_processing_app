use std::sync::Arc;

use axum::extract::FromRef;

use crate::core::app_state::AppState;
use crate::features::files::service::FileService;

pub struct FileState {
  pub file_service: Arc<FileService>,
}

impl FromRef<AppState> for Arc<FileState> {
  fn from_ref(app_state: &AppState) -> Self {
    app_state.file_state.clone()
  }
}
