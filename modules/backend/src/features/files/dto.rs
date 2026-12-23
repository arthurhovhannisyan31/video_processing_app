use serde::Deserialize;
use utoipa::IntoParams;

#[derive(Debug, Clone, Copy, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FileQuery {
  /// `true` sends the file as an attachment, otherwise it is served inline
  #[serde(default)]
  #[param(default = false)]
  pub download: bool,
}
