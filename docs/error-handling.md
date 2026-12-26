# Error handling (backend)

All error models live in `modules/backend/src/core/error.rs` and are built with `thiserror`.

## Overview

Errors are layered. Lower-level errors convert into higher-level ones with `?` (via `From`), and only
the top layer is turned into an HTTP response:

```text
InputError   ──► ServerError ──┐
StartupError ──► ServerError   ├──► ApplicationError ──► HTTP status + ErrorBody
DomainError  ──────────────────┘   (also ──► ServerError)
```

| Type               | Layer             | Responsibility                                                   |
|--------------------|-------------------|------------------------------------------------------------------|
| `ErrorBody`        | HTTP contract     | JSON body of error responses                                     |
| `ApplicationError` | HTTP boundary     | Maps every failure to a status code and response body            |
| `DomainError`      | Business / data   | Auth feature, user, job and file repository errors               |
| `ServerError`      | Infrastructure    | Catch-all for IO, processes, libraries, startup and input errors |
| `InputError`       | Client input      | Invalid or missing data sent by the client (video feature)       |
| `StartupError`     | Boot              | Config, `.env`, migrations and session store failures            |

## `ErrorBody`

```json
{ "message": "..." }
```

- The only error body shape the API returns.
- Derives `ToSchema`, so it is part of the OpenAPI spec (`body = ErrorBody` in `#[utoipa::path]`
  responses, e.g. `features/video/routes.rs`) and of the generated frontend client.
- Integration tests deserialize it to assert error messages (`tests/video_inspect.rs`,
  `tests/video_process.rs`, `tests/video_body_limit.rs`).

## `ApplicationError`

The HTTP boundary. Route handlers return `Result<_, ApplicationError>`, and it is the type that owns
the `IntoResponse` mapping. Also returned directly by `AuthService` (`features/auth/service.rs`) and
the system routes, and used as the result type in some integration tests.

| Variant                     | Status | Body                                                     |
|-----------------------------|--------|----------------------------------------------------------|
| `BadRequest(msg)`              | 400    | `ErrorBody { msg }`                                      |
| `Validation(ValidationErrors)` | 400    | `ErrorBody` with the `validator` message                 |
| `Unauthorized`                 | 401    | empty                                                    |
| `Forbidden`                    | 403    | empty                                                    |
| `NotFound(msg)`                | 404    | `ErrorBody { msg }`                                      |
| `Conflict(msg)`                | 409    | `ErrorBody { msg }`                                      |
| `Gone(msg)`                    | 410    | `ErrorBody { msg }`                                      |
| `RangeNotSatisfiable { size }` | 416    | `ErrorBody`, plus `Content-Range: bytes */<size>`        |
| `Internal(msg)`                | 500    | `ErrorBody { "Internal server error" }`; `msg` is logged |
| `ServiceUnavailable(msg)`      | 503    | empty; `msg` is logged                                   |
| `InsufficientStorage(msg)`     | 507    | `ErrorBody` with a fixed "try again later" message       |

Notes:

- `Internal` never leaks its message to the client — it is only written to logs with `error!`.
- `Validation` comes from `payload.validate()?` on DTOs deriving `validator::Validate` (auth routes).
- `ServiceUnavailable` is used by the readiness probe (`features/system/routes.rs`) when the DB check
  fails.
- `InsufficientStorage` isn't logged here. `FileService` (`features/files/service.rs`) logs `Storage is full` as an error
  when it happens, because workers store files without an HTTP response.

## `DomainError`

Business and persistence errors. Returned by the `UserRepository` trait and its Postgres
implementation (`features/auth/repository.rs`), e.g. a unique constraint violation on
username/email becomes `UserAlreadyExists`, and by `JobRepository` (`features/jobs/repository.rs`) and `FileRepository`
(`features/files/repository.rs`), where a second file of the same kind for a job becomes
`FileAlreadyExists`. `FileRepository::reserve` returns the two quota errors. Their text is shown to the user and tells
them what to do, so it can also be stored as a job's error. `JobNotFound` means the job was deleted while it was worked
on, for example during an upload; writing a log for a missing job returns it too.
`JobRepository::enqueue` returns `FileNotFound`, `FileExpired`, or one of the five errors that say why a job can't be
queued; their text is shown to the user.

A failed upload stores the reason in the job and its log (`get_failure_message` in `features/video/inspect/utils.rs`):
input errors keep their message, quota and storage-full errors their user message, and everything else, including
`ffprobe` failures, a generic one. `ffprobe` output, local paths and object keys stay in the server log. Workers do the
same for failed processing (`get_failure_message` in `features/video/process/helpers.rs`).

| Variant              | Maps to                              |
|----------------------|--------------------------------------|
| `Forbidden`          | `ApplicationError::Forbidden`        |
| `InvalidCredentials` | `ApplicationError::Unauthorized`     |
| `UserAlreadyExists`  | `ApplicationError::Conflict`         |
| `FileAlreadyExists`  | `ApplicationError::Conflict`         |
| `JobNotFound`        | `ApplicationError::NotFound`         |
| `FileNotFound`       | `ApplicationError::NotFound`         |
| `FileExpired`        | `ApplicationError::Gone`             |
| `RangeNotSatisfiable { size }` | `ApplicationError::RangeNotSatisfiable` |
| `JobNotReady`, `JobAlreadyQueued`, `JobAlreadyDone`, `JobSourceMissing`, `GuestJobLimitReached` | `ApplicationError::Conflict` |
| `OwnerQuotaExceeded` | `ApplicationError::Conflict`         |
| `GuestQuotaExceeded` | `ApplicationError::Conflict`         |
| `UserNotFound(id)`   | `ApplicationError::NotFound`         |
| `Internal(msg)`      | `ApplicationError::Internal`         |
| `SqlxError(err)`     | `ApplicationError::Internal`         |

`Forbidden`, `InvalidCredentials` and `UserNotFound` are not constructed anywhere yet; the service
currently returns the matching `ApplicationError` variants directly.

## `ServerError`

Infrastructure and internal errors for code that is not an HTTP handler: video service, `ffmpeg` /
`ffprobe` runners and helpers, JWT and password hashing (`core/jwt.rs`), logging, session store,
router and rate limiter (`core/governor.rs`) setup, `main.rs` / `http.rs`.

It wraps third-party errors via `#[from]` (`io`, `sqlx`, `lettre`, `jsonwebtoken`, `argon2`,
`serde_json`, int/float parsing, socket address parsing (`AddrParseError`), `http::Error`, tokio
`JoinError`, axum WebSocket errors, tracing filter, `anyhow`)
and nests `DomainError`, `InputError`, `StartupError` and `StorageError`. Own variants:

- `Processing(String)` — `ffmpeg` / `ffprobe` failed to spawn or exited with an error, or `ffprobe` timed out.
- `ProcessingTimeout` — `ffmpeg` took longer than `BACKEND_VIDEO_PROCESS_TIMEOUT`.
- `StaleCache(String)` — cached inspection data is outdated (currently unused).

Conversion to `ApplicationError`:

| Variant                                  | Maps to                        | Message exposed |
|------------------------------------------|--------------------------------|-----------------|
| `InputError`, `StaleCache`, `OtherError` | `ApplicationError::BadRequest` | yes             |
| `Domain`                                 | see `DomainError` above        | depends         |
| `Storage`                                | see `StorageError` below       | no (logged)     |
| everything else                          | `ApplicationError::Internal`   | no (logged)     |

`ServerError` also implements `IntoResponse` by delegating to `ApplicationError`, so it can be
returned from a handler or response builder directly (e.g. `build_auth_response` in
`features/auth/routes.rs`).

`OtherError(anyhow::Error)` maps to 400, so use it only for client-caused problems; it is currently
used for invalid rate limiter config.

## `InputError`

Invalid client input in the video feature. Always ends up as a 400 with its message shown to the
user.

- `DataError(String)` — missing or invalid form fields, bad file name/extension, empty upload, zero
  duration, unparseable `ffprobe` output.
- `MissingMediaData(String)` — `ffprobe` output has no `format` or `streams`.
- `Multipart(MultipartError)` — failed reading the multipart body.

Raised in `features/video/{inspect,process}/form_data_reader.rs`, `features/video/helpers.rs`,
`features/video/inspect/{types,utils}.rs` and `features/video/process/types.rs`. It travels as
`ServerError::InputError` (`#[error(transparent)]`, so the message is unchanged).

## `StorageError`

File storage failures (`core/storage.rs`), returned by every `FileStorage` method. It travels as
`ServerError::Storage`. Messages can contain object keys, so none reach the client.

| Variant            | Raised when                                              | Maps to                                       |
|--------------------|----------------------------------------------------------|-----------------------------------------------|
| `NotFound(key)`    | the key doesn't exist                                    | `NotFound("File not found")` (404)            |
| `Full(msg)`        | the bucket quota is reached (403 with a quota message)   | `InsufficientStorage` (507)                   |
| `Unavailable(msg)` | connection failure, timeout, 5xx or 429 from storage     | `ServiceUnavailable` (503)                    |
| `Other(msg)`       | invalid key or range, local file IO, anything else       | `Internal` (500)                              |

Garage reports a full bucket as a 403 with `Bucket size quota is reached` when the upload completes, and drops the
upload itself. `map_error` recognises the message (a 507 counts as full too); `QuietAbort` keeps the failed second abort
from replacing the error. Reads give up with `Unavailable` after waiting 30 seconds for storage. `check()` gives up after 2 seconds with `Unavailable`.

`FileService::open` turns `NotFound` into `DomainError::Internal`: the database says the file is stored, so a missing
object is our fault. An error after the response has started can only be logged, and the client sees a cut-off body.

`GET /api/ready` turns every storage error into `ServiceUnavailable` (503).

## `StartupError`

Boot-time failures. Converted into `ServerError::StartupError` and abort `main`; it does not reach
clients.

- `VarError(String)` — missing or invalid env variable (`core/app_config.rs`, `core/email.rs`,
  `core/storage.rs`).
- `Dotenv(dotenvy::Error)` — failed loading `.env` (only when `CONTAINER` is not `true`).
- `MigrationError(MigrateError)` — failed running migrations (`core/database.rs`).
- `SessionError(SessionError)` — failed creating the session store (`core/session.rs`).

## Guidelines for new code

- Handlers return `Result<_, ApplicationError>`; let `?` convert `ServerError` / `DomainError`.
- Client-caused problems go to `InputError` (or `ApplicationError::BadRequest` / `Validation`);
  everything else maps to `Internal`, which keeps details in logs and out of responses.
- New third-party error: add a `#[from]` variant to `ServerError` and an arm in
  `From<ServerError> for ApplicationError`. The match is exhaustive, so the compiler enforces this.
- Persistence/business errors of a feature belong in `DomainError` and are mapped in
  `From<DomainError> for ApplicationError`.
- Document error statuses in `#[utoipa::path]` `responses(...)` with `body = ErrorBody`, then
  regenerate the OpenAPI spec and frontend client.
- Errors that cannot be returned (spawned tasks such as `forgot_password`, the WebSocket loop in
  `features/video/websocket.rs`) are logged with `tracing::error!` / `warn!`.
