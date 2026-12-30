# Backend

Rust HTTP server for the [Video processing app](../../README.md), built with [Axum](https://github.com/tokio-rs/axum)
and PostgreSQL. It exposes endpoints for user auth (incl. email-based password reset), video inspection/processing via
`ffprobe`/`ffmpeg`, and streams job progress over a WebSocket.

## Tech stack

- **Runtime / framework:** Rust (edition 2024), [Tokio](https://tokio.rs/), [Axum](https://github.com/tokio-rs/axum)
  (multipart, ws, http2)
- **Database:** PostgreSQL via [SQLx](https://github.com/launchbadge/sqlx) (compile-time checked queries, offline mode)
- **Auth:** JWT ([jsonwebtoken](https://crates.io/crates/jsonwebtoken)), password hashing
  with [argon2](https://crates.io/crates/argon2), cookie sessions stored in Postgres
  ([axum_session](https://crates.io/crates/axum_session))
- **Email:** [lettre](https://crates.io/crates/lettre) SMTP client for password reset emails
- **Video processing:** shells out to `ffprobe` (inspection) and `ffmpeg` (processing) as external processes
- **API docs:** [utoipa](https://github.com/juhaku/utoipa) generates an OpenAPI 3 spec, served at `/api/openapi` and
  also exported to `openapi.json` for the frontend client generator
- **Rate limiting:** [tower_governor](https://crates.io/crates/tower_governor) (enabled in production only)
- **File storage:** [object_store](https://crates.io/crates/object_store) with an S3 backend
  ([Garage](https://garagehq.deuxfleurs.fr/))
- **Error tracking:** [Sentry](https://sentry.io)
- **Testing:** [axum-test](https://crates.io/crates/axum-test), [proptest](https://crates.io/crates/proptest)

## Project layout

```
src/
├── core/                     # cross-cutting concerns: config, app state, db pool, sessions, JWT, email, CORS,
│                             # rate limiter config, logging, OpenAPI spec, error types, file storage
├── features/
│   ├── auth/                 # register/login, password forgot/reset, user model & repository, JWT + owner middleware
│   ├── files/                # quotas, storing files, preview and download
│   ├── jobs/                 # job model & repository, list/details/logs endpoints, queueing, cleanup
│   ├── system/               # health, readiness, openapi endpoints
│   └── video/                # video feature
│       ├── inspect/          # ffprobe integration: read upload, run ffprobe, map output
│       ├── process/          # ffmpeg integration: options, build args, run ffmpeg
│       ├── worker/           # background workers: claim, process, recover and requeue jobs
│       ├── progress.rs       # job updates and the interface to report them
│       ├── connections.rs    # open WebSockets per owner, sends them job updates
│       ├── websocket.rs      # serves one WebSocket: updates, pings, closing
│       ├── service.rs        # inspection
│       └── routes.rs         # /video/inspect, /video/jobs, /video/ws (WebSocket)
├── bin/openapi_generator.rs  # standalone bin that writes openapi.json
├── router.rs                 # route path constants + router assembly
├── http.rs                   # server bootstrap (bind + serve)
├── main.rs / lib.rs
migrations/                   # SQLx migrations (Postgres): users, password_reset_tokens, jobs, files, job_logs
.sqlx/                        # SQLx offline query cache (commit it)
http-client/                  # .http request files for manual API testing
tests/                        # integration tests + fixtures
```

Each feature under `src/features/*` is self-contained: routes, DTOs, service/business logic, repository (DB access), and
per-feature state live together and are wired into `AppState` (`src/core/app_state.rs`). Handlers extract their
feature state via `FromRef` (e.g. `State<Arc<VideoState>>`). Errors from services (`DomainError` / `ServerError`) are
converted into `ApplicationError`, which maps them to an HTTP status and a `{ "message": ... }` body.

## API overview

All routes are nested under `/api`.

| Method | Path                    | Description                                                                 |
|--------|-------------------------|-----------------------------------------------------------------------------|
| GET    | `/health`               | Liveness check                                                              |
| GET    | `/ready`                | Readiness check, `503` when the DB or file storage is down                  |
| GET    | `/openapi`              | OpenAPI 3 spec (JSON)                                                       |
| POST   | `/auth/login`           | Authenticate, returns user + JWT                                            |
| POST   | `/auth/register`        | Create a user account, returns user + JWT (`201`)                           |
| POST   | `/auth/password/forgot` | Email a password reset link if the user exists (always `202`)               |
| POST   | `/auth/password/reset`  | Set a new password with a reset token (`204`)                               |
| POST   | `/video/inspect`        | Upload a video (`video` field), inspect it, store it as a new job           |
| POST   | `/video/jobs`           | Queue a stored video for processing (JSON), returns the job (`202`)         |
| GET    | `/video/jobs`           | List your jobs, newest first (`limit` 1-100, default 20; `offset`)          |
| GET    | `/video/jobs/{id}`      | A job with its files and inspection data                                    |
| DELETE | `/video/jobs/{id}`      | Delete a job in any status, with its files and logs                         |
| GET    | `/video/jobs/{id}/logs` | Steps of a job, oldest first                                                |
| GET    | `/video/jobs/{id}/files/{kind}` | Content of the `source` or `output` file, with ranges; `?download=true` |
| GET/WS | `/video/ws`             | WebSocket for live job progress (`JobUpdate` messages)                      |

Notes:

- Video routes accept **signed-in users and guests**. `features/auth/owner.rs` resolves every video request, including
  the WebSocket, to one `Owner`:
  - a JWT in `Authorization: Bearer`, or else in the `access_token` cookie, makes it a user. The header wins if both
    are sent.
  - a JWT that is present but malformed, expired, wrongly signed or issued before the last password change returns
    `401`. An `Authorization` header that isn't `Bearer <token>` is also `401`. It never falls back to guest.
  - without a JWT the request is a guest, identified by the `session` cookie (`axum_session`, stored in Postgres). A
    first request without a session gets one. The cookie is HttpOnly, SameSite=Lax, Secure in production, scoped to
    `/api`, and lives `BACKEND_GUEST_RETENTION_HOURS`, renewed on every request.
  - requests authenticated by a cookie (`access_token` or `session`) must send an `Origin` from
    `BACKEND_CORS_ORIGINS` when they are `POST`/`PUT`/`PATCH`/`DELETE` or open a WebSocket, otherwise `403`. Bearer
    requests are exempt.
  - the backend only reads `access_token`; setting it is the frontend's job. Auth and system routes stay public.
  - the session id never appears in logs: logs carry the owner (`guest`, or `user <id>`).
- `/video/ws` sends every open connection of an owner (up to 10; one more is closed with code `1008`) the updates of all
  their jobs: `{ "job_id", "status", "progress", "error" }`, with `progress` from 0 to 1. There is one message for each
  status change from `queued` onwards, sent after it is saved, so the output can be downloaded as soon as `done` arrives.
  While `ffmpeg` runs there are about two more per second and job.
  - Messages aren't replayed. After connecting or reconnecting, clients read the jobs from the API.
  - Progress messages may be dropped for a slow connection. One that can't even take a status is closed with code `1013`.
  - The server pings every 30 seconds and removes connections that don't answer.
- `/video/inspect` checks the owner has space left (else `409` and no job), creates a job in `inspecting`, reads the
  upload, runs `ffprobe`, stores the file through `FileService` with the inspection data as its `meta`, and moves the
  job to `ready`. It returns the inspection data plus `job_id` and `file_id`. Logs: `inspection/start`,
  `inspection/finish`, `upload/start`, `upload/finish`. A failure moves the job to `error` with a reason that is safe
  to show, logs the failed step, and keeps today's status codes. A job deleted during the upload gives `404` and leaves
  nothing stored. The client's file name is only shown: control characters and directories are removed, it is cut to
  255 characters, and the temp file and object key (`jobs/{job_id}/source.mp4`) never use it.
- The job read routes (`features/jobs/routes.rs`) only show jobs of the current owner. Any other id, including one that
  isn't a UUID, gives `404`; invalid paging gives `400`. `total` counts all jobs of the owner. Jobs carry `owner` (`user`
  or `guest`), and guest jobs `expires_at`: the last status change plus `BACKEND_GUEST_RETENTION_HOURS`. Files carry
  `is_available`, which is `false` while they are being stored and once they have expired; storage paths are never
  returned. New uploads shift the pages, so clients that load more should drop duplicates by job id.
- `/video/jobs/{id}/files/{kind}` (`features/files/routes.rs`) streams a file from storage, inline or, with
  `?download=true`, as an attachment. A single `Range` gives `206`, one outside the file `416`; several ranges, malformed
  ones and any request with `If-Range` give the whole file. A missing file, one that is still being stored and one of
  another owner give `404`, an expired one `410`. A stored row without its object is logged as an error and gives `500`.
  Reads from storage have no total time limit, only one for each wait on storage, so slow and paused clients aren't cut
  off.
- `POST /video/jobs` takes JSON: `file_id` (the job's source file, from the inspection), `operation` (`compress`),
  `codec`, `preset`, `quality` and `format`. It queues the job and returns it with `202`. Only a `ready` job, or an
  `error` one whose source is still stored, can be queued; an expired job gives `410`, every other status `409`. An
  unknown file, an output file and another owner's file give `404`. A guest can have one queued or running job, a second
  one gives `409`. Invalid options give `400` and leave the job unchanged.
- Background workers (`features/video/worker/`) process queued jobs, oldest first, for users and guests alike. The output
  is inspected, stored under the job's owner and counts towards their quota. The job ends in `done`, or in `error` with a
  reason that is safe to show (timeout, `ffmpeg` error, missing source, no space left, storage unavailable).
- `DELETE /video/jobs/{id}` works in every status and returns `204`; an unknown job, another owner's job and a second
  delete give `404`. The rows go first, which frees the space at once, then a running `ffmpeg` is stopped, then the
  objects are deleted. An object that can't be deleted is only logged and left to the cleanup. An upload or worker that
  finishes after the deletion discards its result. Open WebSockets aren't told about deletions.
- A cleanup task (`features/jobs/cleanup.rs`) runs at startup and then periodically, see [Cleanup](#cleanup). Expired jobs
  stay listed as `expired` and their files give `410`; old guest jobs disappear. Open WebSockets aren't told about it.
- On SIGTERM or SIGINT the server accepts no more requests, gives open ones 5 seconds, stops `ffmpeg` and requeues the
  running jobs; it exits within 8 seconds, below Docker's default of 10. Jobs left in `processing` by a crash are requeued
  at the next start. A job interrupted in its third attempt ends in `error`. This assumes a single backend instance.
- Supported input: `.mp4` files. Options:
  - **H.264** (`libx264` + AAC 128k): quality high/standard/low = CRF 18/23/28, preset fast/medium/slow =
    `superfast`/`medium`/`slow`.
  - **VP9** (`libvpx-vp9` + Opus 128k): quality high/standard/low = CRF 24/31/38. `preset` must be sent, but is ignored.
  - Output formats: `mp4`, `mkv`, `mov`, `webm`. `webm` needs VP9 and `mov` needs H.264. The output file name uses the requested format's extension.
- Password reset tokens are stored hashed, expire after `BACKEND_PASSWORD_RESET_TTL_MIN` minutes (default 30), and can
  be requested at most once per minute per user. A successful reset invalidates JWTs issued before it.
- The two video POST routes enforce a max upload body size. In production, auth routes are rate limited
  per IP via `tower_governor`. The video POST routes and `/video/ws` share one budget per user, whatever token or IP
  address they use. Guests have a smaller budget per session, and all guests behind one IP address share another. Over the
  limit they get `429` with `Retry-After` and a message. The other job and file routes aren't limited.
- The client's IP address comes from `X-Forwarded-For`, so the proxy in front must overwrite that header, as the nginx
  configs do.

## Prerequisites

- Rust (stable, edition 2024 toolchain — see `configs/docker/backend.dockerfile` for the pinned version)
- PostgreSQL
- `ffmpeg` / `ffprobe` available on `PATH`
- [`cargo-nextest`](https://nexte.st/) and [`sqlx-cli`](https://github.com/launchbadge/sqlx/tree/main/sqlx-cli) for
  local dev (`cargo install cargo-nextest sqlx-cli`)

## Configuration

The server reads its config from environment variables (see [`.env.template`](../../.env.template) at the repo root).
Locally it loads a `.env` file via `dotenvy` unless `CONTAINER=true` is set (containers get env vars injected directly).

Key variables:

| Variable                                                                | Purpose                                                                 |
|-------------------------------------------------------------------------|-------------------------------------------------------------------------|
| `BACKEND_HOST`, `BACKEND_HTTP_PORT`                                     | bind IPv4 address/port (default `127.0.0.1:8080`)                       |
| `DATABASE_URL`                                                          | Postgres connection string                                              |
| `BACKEND_DB_MAX_CONNECTIONS`                                            | DB pool size (default 10)                                               |
| `BACKEND_JWT_SECRET`                                                    | JWT signing secret                                                      |
| `BACKEND_CORS_ORIGINS`                                                  | allowed origins, comma-separated (CORS and Origin check)                |
| `BACKEND_GUEST_RETENTION_HOURS`                                         | hours guest sessions (renewed on use) and guest jobs are kept (default 24) |
| `BACKEND_STORAGE_RETENTION_DAYS`                                        | days after which jobs of users expire (default 30)                      |
| `BACKEND_STORAGE_CLEANUP_INTERVAL_SEC`                                  | seconds between two cleanup runs (default 3600)                         |
| `BACKEND_VIDEO_MAX_BODY_SIZE`                                           | max multipart upload size in bytes (default 5 MB)                       |
| `BACKEND_VIDEO_USER_RATE_LIMIT_PERIOD_SEC` / `_SIZE`                    | video rate limit per user, production only: `SIZE` requests at once, then one more every `PERIOD_SEC` seconds (default 60 / 100) |
| `BACKEND_VIDEO_GUEST_RATE_LIMIT_PERIOD_SEC` / `_SIZE`                   | the same per guest session (default 60 / 10)                            |
| `BACKEND_VIDEO_GUEST_IP_RATE_LIMIT_PERIOD_SEC` / `_SIZE`                | the same for all guests behind one IP address (default 60 / 30)         |
| `BACKEND_VIDEO_INSPECT_TIMEOUT` / `BACKEND_VIDEO_PROCESS_TIMEOUT`       | `ffprobe`/`ffmpeg` timeouts in seconds (default 20 / 300)               |
| `BACKEND_VIDEO_FFMPEG_THREADS`                                          | encoder threads per ffmpeg job (default: available CPUs / cgroup quota) |
| `BACKEND_VIDEO_MAX_CONCURRENT_JOBS`                                     | workers, each running one ffmpeg job at a time (default 8)               |
| `BACKEND_VIDEO_MOCK_PASSWORD_HASH`                                      | dummy hash used to defend login against user-enumeration timing attacks |
| `BACKEND_FRONTEND_URL`                                                  | frontend base URL used in reset links (default `http://localhost:3000`) |
| `BACKEND_PASSWORD_RESET_TTL_MIN`                                        | reset token lifetime in minutes (default 30)                            |
| `BACKEND_SMTP_HOST`, `BACKEND_SMTP_PORT`, `BACKEND_SMTP_TLS`            | SMTP server; empty host falls back to Mailpit (`mailpit:1025`, no TLS)  |
| `BACKEND_SMTP_USERNAME`, `BACKEND_SMTP_PASSWORD`, `BACKEND_SMTP_FROM`   | SMTP credentials and sender address                                     |
| `BACKEND_STORAGE_ENDPOINT`, `BACKEND_STORAGE_REGION`                    | S3 storage URL and region (default `http://localhost:3900`, `garage`)   |
| `BACKEND_STORAGE_BUCKET`                                                | storage bucket (default `videos`)                                       |
| `BACKEND_STORAGE_ACCESS_KEY_ID`, `BACKEND_STORAGE_SECRET_ACCESS_KEY`    | storage credentials (required; redacted in `Debug` output)              |
| `BACKEND_STORAGE_USER_LIMIT_BYTES`                                      | storage per user in bytes (default 100 MB)                              |
| `BACKEND_STORAGE_GUEST_LIMIT_BYTES`                                     | storage per guest in bytes (default 20 MB)                              |
| `BACKEND_STORAGE_GUEST_TOTAL_LIMIT_BYTES`                               | storage for all guests together in bytes (default 1 GB)                 |
| `GARAGE_RPC_SECRET`                                                     | Garage container only: RPC secret (required by Docker Compose)          |
| `STORAGE_TOTAL_LIMIT_BYTES`                                             | Garage container only: limit for all files in bytes (default 5 GB)      |
| `SENTRY_DSN`                                                            | Sentry DSN (required)                                                   |
| `IS_PRODUCTION`                                                         | toggles production-only behavior (rate limiting, secure cookies)        |

`DATABASE_URL`, `BACKEND_JWT_SECRET`, `BACKEND_CORS_ORIGINS`, `BACKEND_VIDEO_MOCK_PASSWORD_HASH`, `SENTRY_DSN` and the
two storage credentials are required; the rest have defaults.

### File storage

Files are stored through the `FileStorage` trait (`src/core/storage.rs`): store from a local file, read as a stream or
by byte range, copy to a local file, delete, list with last-modified time, and an availability check. It is
implemented on the `object_store` crate with an S3 backend (Garage) at runtime and an in-memory backend in tests, and
lives in `AppState` as `Arc<dyn FileStorage>`. Transfers are streamed; uploads are multipart in 5 MiB parts, and a
failed upload is aborted, so it never leaves a readable object. Storage knows nothing about owners: services check
ownership in Postgres before calling it.

Storage errors map to responses as: not found → 404 (`File not found`, the key isn't shown), full → 507, unavailable →
503, other → 500.

#### Quotas

`FileService` (`src/features/files/service.rs`) is the only way to store a file. It reserves the space in Postgres,
uploads the object, then confirms the reservation, or removes it if the upload fails. Reservations count towards the
limits and are made under advisory locks (`src/features/jobs/locks.rs`), so parallel uploads can't exceed them. No lock is
held during the upload.

| Limit                                                     | Response | What the message suggests              |
|-----------------------------------------------------------|----------|----------------------------------------|
| per user or guest                                         | 409      | delete files                           |
| all guests together                                       | 409      | sign in or try again later             |
| everything, `STORAGE_TOTAL_LIMIT_BYTES` (Garage enforces) | 507      | try again later, not the user's fault  |

#### Cleanup

`CleanupService` (`src/features/jobs/cleanup.rs`) runs at startup and then every
`BACKEND_STORAGE_CLEANUP_INTERVAL_SEC`. Each run logs a summary (`Cleanup finished`). A step that fails is logged and
doesn't stop the others; the next run does its work.

| Step | What | Age |
|---|---|---|
| Expire user jobs | `ready`, `done` and `error` become `expired`; the job, its logs and metadata stay | `BACKEND_STORAGE_RETENTION_DAYS` since the last status change |
| Delete guest jobs | the same statuses, with files and logs | `BACKEND_GUEST_RETENTION_HOURS` since the last status change |
| Fail abandoned uploads | `inspecting` becomes `error`, for example after a client disconnected | 15 minutes |
| Release reservations | never confirmed, and the job isn't `processing` | 15 minutes |
| Delete orphaned objects | under `jobs/`, without a file row or with a deleted one, unless the job is active | 1 hour |
| Abort unfinished uploads | multipart uploads a killed server left behind | 1 hour |

The first two steps free the quota at once; the step for orphaned objects then removes the objects of these jobs, in
the same run if storage is available. Queued and processing jobs never expire. `object_store` can't list multipart
uploads, so `src/core/multipart_uploads.rs` sends that request itself.

#### Garage

Both compose files run a single [Garage](https://garagehq.deuxfleurs.fr/) node configured by
[`configs/garage/garage.toml`](../../configs/garage/garage.toml). On start it creates its layout, access key and bucket
if they are missing; then the one-shot `garage-setup` service sets the bucket quota to `STORAGE_TOTAL_LIMIT_BYTES`. Both
are safe to repeat and run on every deploy. Files and settings live in the `garage_data` and `garage_meta` volumes. Don't
change Garage's cluster layout: on a single node that can stop it from freeing disk space
([issue 1590](https://git.deuxfleurs.fr/Deuxfleurs/garage/issues/1590)).

**Backend outside Docker.** Put the same `BACKEND_STORAGE_ACCESS_KEY_ID` and `BACKEND_STORAGE_SECRET_ACCESS_KEY` in
`.env` and `.env.container`, leave the other `BACKEND_STORAGE_*` variables empty in `.env`, and start only Garage:

```sh
docker compose -f docker-compose.dev.yml --env-file .env.container up -d garage-setup
make backend
```

**Replacing the access key.** Set a new id *and* a new secret, then redeploy. Garage refuses to start if a known id comes
with another secret. Afterwards remove the old key: `docker exec app_garage /garage key delete --yes <old id>`.

**Storage is full.** Uploads get a 507 and the backend logs `Storage is full`. On the host:

```sh
docker exec app_garage /garage bucket info videos   # size, quota, unfinished uploads
docker exec app_garage /garage stats                # free disk space
df -h /var/lib/docker
```

1. Unfinished uploads take disk space but don't count towards the limit. The cleanup removes them after an hour; to do it
   by hand, run
   `docker exec app_garage /garage bucket cleanup-incomplete-uploads --older-than 1d videos`.
2. Delete files through the app, never in the volume. Disk space is freed some minutes after the objects are deleted.
3. Or raise `STORAGE_TOTAL_LIMIT_BYTES` (GitHub variable in production) and redeploy. Check free disk first: Postgres uses
   the same disk, and parallel uploads can exceed the limit by the size of the uploads in flight.

## Running locally

From the repo root (see the [root README](../../README.md) for the full Makefile-driven workflow):

```sh
# from repo root
cp .env.template .env   # fill in the values
make backend            # cd modules/backend && cargo run
```

Or directly from this directory:

```sh
cargo run
```

The server runs pending SQLx migrations automatically on startup (`run_migrations` in `main.rs`).

Password reset emails go to [Mailpit](https://mailpit.axllent.org/) when `BACKEND_SMTP_HOST` is empty. The dev compose
file starts it; its web UI is at http://localhost:8025. When running the server outside Docker, set
`BACKEND_SMTP_HOST=localhost` (the default host `mailpit` only resolves inside the compose network).

## Development commands

Run from the repo root via `make`, or `cd modules/backend` and use `cargo` directly:

```sh
make run               # docker compose dev stack (Postgres, Garage, backend, Mailpit, nginx)
make backend           # cargo run
make check             # cargo clippy --all-features --all-targets
make format            # cargo fmt
make format-check      # CI-style fmt check (configs/scripts/cargo-fmt.sh)
make test              # cargo nextest run
make audit             # cargo audit
make cargo-update      # cargo update
make generate-openapi  # cargo run --bin openapi-generator -> openapi.json
make prepare-backend   # cargo sqlx prepare (regenerate .sqlx offline query cache)
```

`cargo sqlx prepare` must be re-run (and the `.sqlx/` output committed) whenever a query changes, since the server
builds with `SQLX_OFFLINE=true` in CI/containers. Use the checked macros (`query_as!`, `query_scalar!`): plain
`sqlx::query` / `sqlx::query_as` are disallowed in `clippy.toml`.

After changing a route or DTO, run `make generate-openapi` and `make prepare-frontend-local` so the frontend client
stays in sync.

## Testing

```sh
cargo nextest run                        # all tests
cargo nextest run --test video_process   # one integration test file
cargo nextest run -E 'test(login)'       # tests whose name matches
```

Tests need a running Postgres reachable via `DATABASE_URL` and `ffmpeg`/`ffprobe` on `PATH`. Integration tests in
`tests/` use `#[sqlx::test(fixtures("create_user"))]`, which creates a fresh database per test; fixtures (SQL and sample
media) live in `tests/fixtures/`. `tests/common/utils.rs` builds the router with a mock email sender and in-memory
file storage, so tests need no running Garage; `BACKEND_STORAGE_ACCESS_KEY_ID` and
`BACKEND_STORAGE_SECRET_ACCESS_KEY` still have to be set (any value works). Property-based test
regressions are tracked under `proptest-regressions/`.

## Docker

The production image is built from [`configs/docker/backend.dockerfile`](../../configs/docker/backend.dockerfile): a
multi-stage build that compiles the release binary against `rust:1.97` and ships it on `debian:trixie-slim` with
`ffmpeg` installed. See the root [`docker-compose.dev.yml`](../../docker-compose.dev.yml) / [
`docker-compose.prod.yml`](../../docker-compose.prod.yml) for how it's composed with Postgres and nginx.

## Notes

- `ffprobe` JSON output format reference: https://raw.githubusercontent.com/FFmpeg/FFmpeg/master/doc/ffprobe.xsd
