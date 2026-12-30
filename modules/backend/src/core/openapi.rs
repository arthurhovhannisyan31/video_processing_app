use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::features::auth::constants::{ACCESS_TOKEN_COOKIE, SESSION_COOKIE_NAME};
use crate::features::auth::routes::{
  __path_forgot_password, __path_login, __path_register, __path_reset_password,
};
use crate::features::files::routes::__path_get_job_file;
use crate::features::jobs::routes::{
  __path_delete_job, __path_get_job, __path_get_job_logs, __path_list_jobs,
};
use crate::features::system::routes::{__path_health, __path_openapi, __path_ready};
use crate::features::video::progress::JobUpdate;
use crate::features::video::routes::{
  __path_inspect_video, __path_process_video, __path_websocket_handler,
};

/// Security scheme names used in `#[utoipa::path(security(...))]`
pub mod security {
  pub const BEARER: &str = "bearer_auth";
  pub const ACCESS_TOKEN_COOKIE: &str = "access_token_cookie";
  pub const GUEST_SESSION: &str = "guest_session";
}

#[derive(OpenApi)]
#[openapi(
  info(
    title = "Video processing API specification",
    version = "1.0.0",
    description = "Video routes accept signed-in users and guests. A JWT in the `Authorization: Bearer` \
header, or else in the `access_token` cookie, makes the request a signed-in user; the header wins if \
both are sent. A JWT that is present but invalid, expired or issued before the last password change \
returns 401 and never falls back to guest. Without a JWT the request is a guest, identified by the \
`session` cookie, which the first response sets. Requests authenticated by a cookie must send an \
allowed `Origin` when they change state or open a WebSocket, otherwise they get 403."
  ),
  paths(
    login,
    register,
    forgot_password,
    reset_password,
    health,
    ready,
    openapi,
    inspect_video,
    process_video,
    list_jobs,
    get_job,
    get_job_logs,
    delete_job,
    get_job_file,
    websocket_handler
  ),
  components(schemas(JobUpdate)),
  modifiers(&SecurityAddon)
)]
pub struct OpenApiSpec;

struct SecurityAddon;

impl Modify for SecurityAddon {
  fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
    let components = openapi.components.get_or_insert_with(Default::default);

    components.add_security_scheme(
      security::BEARER,
      SecurityScheme::Http(
        HttpBuilder::new()
          .scheme(HttpAuthScheme::Bearer)
          .bearer_format("JWT")
          .description(Some(
            "JWT from login. Makes the request a signed-in user and wins over the cookie.",
          ))
          .build(),
      ),
    );
    components.add_security_scheme(
      security::ACCESS_TOKEN_COOKIE,
      SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
        ACCESS_TOKEN_COOKIE,
        "HttpOnly cookie with the JWT, used when the Authorization header is absent \
         (video previews, downloads, WebSocket). Needs an allowed Origin for state-changing \
         requests and WebSockets.",
      ))),
    );
    components.add_security_scheme(
      security::GUEST_SESSION,
      SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
        SESSION_COOKIE_NAME,
        "Guest session cookie, set by the first response to a request without one. Used only \
         when no JWT is sent. Needs an allowed Origin for state-changing requests and WebSockets.",
      ))),
    );
  }
}
