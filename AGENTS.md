# AGENTS.md

Monorepo for a video inspect/process app: Rust/Axum API in `modules/backend`, Next.js 16 client in `modules/frontend`.
Module READMEs (`modules/*/README.md`) cover env vars, API routes and tech stack in detail.

## Commands

Run from the repo root (each `make` target `cd`s into the module):

```sh
make prepare            # install git hooks, cargo sqlx prepare, generate FE API client (remote schema)
make backend            # cargo run (runs pending migrations on startup)
make frontend           # yarn dev
make check              # cargo clippy --all-features --all-targets + yarn check (tsc + biome)
make format             # cargo fmt + biome --write
make format-check       # cargo fmt -- --check (backend only)
make test               # cargo nextest run (backend only; frontend has no tests)
make generate-openapi   # cargo run --bin openapi-generator -> modules/backend/openapi.json
make prepare-frontend-local  # regenerate FE client from modules/backend/openapi.json
```

Single backend test (from `modules/backend`):

```sh
cargo nextest run --test video_process                 # one integration test file
cargo nextest run -E 'test(name_substring)'            # filter by test name
```

Backend tests need a running Postgres reachable via `DATABASE_URL` plus `ffmpeg`/`ffprobe` on `PATH`; integration tests
use `#[sqlx::test(fixtures("create_user"))]`, which creates a throwaway DB per test.

Git hooks (`configs/git/hooks`): pre-commit runs `make check` + `make format`; pre-push runs openapi generation,
check, format-check, test and audit. CI (`.github/workflows/code-validation.yml`) mirrors pre-push.

## Cross-module contracts

- **OpenAPI is the API contract.** Backend handlers are annotated with `#[utoipa::path]` and registered in
  `src/core/openapi.rs`. The frontend client in `modules/frontend/src/generated/client` is generated from that spec
  (`configs/scripts/generate-openapi-client.sh`) and is gitignored — never hand-edit it. After changing a route/DTO:
  `make generate-openapi && make prepare-frontend-local`.
- **SQLx offline cache.** Queries must use the checked macros (`query_as!`, `query_scalar!`; plain `sqlx::query`/
  `query_as` are banned in `clippy.toml`). Builds in CI/Docker use `SQLX_OFFLINE=true`, so after changing any query run
  `make prepare-backend` and commit `modules/backend/.sqlx/`. Migrations live in `modules/backend/migrations/`.
- `NEXT_PUBLIC_MAX_BODY_SIZE` (frontend) mirrors `BACKEND_VIDEO_MAX_BODY_SIZE` (backend).

## Backend architecture (`modules/backend`)

- `main.rs` → config from env (`AppConfig::from_env`, loads `.env` unless `CONTAINER=true`) → DB pool → session store
  → migrations → `AppState` → `http.rs` serve. Crate is also a lib (`lib.rs`) so `tests/` can build the router.
- `router.rs` holds all route path constants (`routes::*`) and nests every feature router under `/api`, layering
  sessions (`axum_session` in Postgres), tracing, compression (skipped for `video/*`), CORS, Sentry.
- `src/features/{auth,files,jobs,system,video}` each contain routes / dto / service / repository / state. Per-feature state is a
  field of `AppState` (`src/core/app_state.rs`) and is extracted in handlers via `FromRef` (e.g.
  `State<Arc<VideoState>>`); each `impl FromRef<AppState>` lives in the same file as the type it extracts. When adding
  a feature, wire its state into `AppState::new` **and** into `tests/common/utils.rs::build_test_app`, which
  builds `AppState` by hand (with `MockEmailSender`).
- File storage: `core/storage.rs` `FileStorage` trait on `object_store` (S3/Garage at runtime, in memory in
  `tests/common/utils.rs`), held in `AppState` as `Arc<dyn FileStorage>`. Store files only through `FileService`
  (`features/files/service.rs`), which enforces the owner and guest quotas; lock the owner before the guest total
  (`features/jobs/locks.rs`). Never log or return storage keys or
  credentials. Garage runs in both compose files; the one-shot `garage-setup` service applies
  `STORAGE_TOTAL_LIMIT_BYTES` as the bucket quota on every start.
- Errors: `DomainError` / `ServerError` convert into `ApplicationError`, which is the only `IntoResponse` mapping to
  HTTP
  status + `ErrorBody { message }` (`src/core/error.rs`). Handlers return `Result<_, ApplicationError>`.
- Auth: login returns a JWT; `features/auth/middleware.rs` finds the JWT (`Authorization: Bearer`, else
  `access_token` cookie) and rejects tokens issued before `password_changed_at`. Password reset emails go via SMTP (`core/email.rs`; falls back to Mailpit at
  `mailpit:1025` when `BACKEND_SMTP_HOST` is empty — set `localhost` when running outside Docker).
- Video flow (`features/video/service.rs`): uploads are written to a `TempDir`, `ffprobe`/`ffmpeg` run as child
  processes with timeouts. `/video/inspect` creates a job (`inspecting` → `ready`, or `error` with a reason
  that is safe to show) and stores the upload through `FileService` with the inspection data as the file's `meta`; the
  client's file name is only ever shown, never used in paths or keys. `POST /video/jobs` (JSON: `file_id` + options) only queues the job:
  `ProcessingOptions::parse` (`process/types.rs`) validates the options, `JobRepository::enqueue` does all checks and the
  status change in one transaction (guests: one active job, under the owner lock), and `JobService::queue_signal` wakes
  workers.
- Workers (`features/video/worker/`): `pool.rs` starts them from `main.rs`, `JobWorker::run_next` claims and processes one
  job. No transaction is open while processing. Every status change is conditional; if it changes no row the job was
  deleted and the output is discarded. Job updates go through `ProgressReporter` (`features/video/progress.rs`), never
  to a WebSocket directly: `report_status` after a status is saved, `report_progress` for messages that may be dropped.
  `WsConnections` (`connections.rs`) sends them to all connections of the owner without ever blocking. Shutdown is one `CancellationToken`; the time limits in `http.rs` and `main.rs` must stay
  below Docker's 10 seconds together. Tests build a `JobWorker` with `tests/common/workers.rs` and call `run_next`, or
  use the one of `setup_app` (`tests/common/utils.rs`); the router in tests starts no workers.
- Video routes (incl. WebSocket) go through `features/auth/owner.rs::resolve_owner`, which puts an `Owner` in request
  extensions (handlers take `owner: Owner`): user from a JWT (Bearer header, else `access_token` cookie; invalid → 401,
  never guest) or guest from the session cookie. Cookie-authenticated POST/PUT/PATCH/DELETE and WebSocket requests need
  an `Origin` from `BACKEND_CORS_ORIGINS` (else 403). Never log the session id; log the owner (`Display`).
- Deleting a job (`JobService::delete`): rows first, then `RunningJobs::cancel` (`features/jobs/running.rs`), then the
  objects under `jobs/{id}/`. Keep this order: a cancelled job that still has its row goes back to the queue. Code that
  stores a file must discard it when its row is gone.
- Cleanup (`features/jobs/cleanup.rs`) runs at startup and then periodically. It only changes rows; the objects of expired
  and deleted jobs are removed by the step for orphaned objects, which skips active jobs. `CleanupService::run` takes the
  current time, so tests pass a later one instead of waiting.
- Job read routes (`GET /video/jobs`, `/{id}`, `/{id}/logs`) and `DELETE /video/jobs/{id}` live in
  `features/jobs`, with their own router so that they aren't rate limited. DTOs never include `files.path` or the guest session id; another owner's job is a 404.
- File content (`GET /video/jobs/{id}/files/{kind}`) is served by `features/files/routes.rs` through `FileService::open`,
  also with its own router and no rate limit. Reads in `core/storage.rs` use a client without a request timeout and
  limit only the waits on storage, so paused videos keep working; don't add a total timeout there.
- Rate limiting (`tower_governor`) is only applied when `IS_PRODUCTION=true`. Auth routes are limited per IP. The video
  router (`POST /video/inspect`, `POST /video/jobs`, `/video/ws`) uses `features/video/rate_limit.rs`, which runs after
  `resolve_owner`: users are limited by user id, guests by session id and also by IP. Tests turn it on with
  `config.video.rate_limits` and `setup_router_with_config`.
- Style: 2-space indent, max width 100, imports grouped std/external/crate (`.rustfmt.toml`). Unwrap/expect/panic are
  allowed only in tests.

## Frontend architecture (`modules/frontend`)

- App Router with route groups `(app)` (authenticated, `/video`) and `(auth)` (signin/signup/forgot/reset password);
  `/` is a public landing page (SEO entry point); `robots.ts`/`sitemap.ts`/OG image are App Router metadata files
  and must stay excluded from the `src/proxy.ts` matcher.
- Auth: better-auth (`src/lib/auth.ts`) with a custom `/custom-auth` endpoint that stores the backend JWT in a
  better-auth session cookie; `src/proxy.ts` (Next middleware) redirects to sign-in when that cookie is missing/expired
  (toggle `NEXT_PUBLIC_PROXY_AUTH_CHECK_ENABLED`). The axios client (`src/lib/api-client.ts`) uses
  `withCredentials` and redirects to sign-in on 401.
- API calls go through thin wrappers in `src/helpers/api/` around the generated client; server state via TanStack
  Query, client state via Jotai atoms in `src/store/`. Job progress arrives over WebSocket
  (`components/modules/video/hooks/useWebSocket.ts`, `hooks/useBufferedWebSocket.ts`).
- `src/components/ui/` are shadcn primitives. Imports are absolute from `src/` (e.g. `configs/constants`). Biome is the
  linter/formatter.

## Repo notes

- Work on `develop`; releases go `develop` → `main` via the release workflow.
- `notes`, `temp_docs/` and `.env*` are gitignored local files (personal notes, past code reviews/PRD, secrets) — don't
  commit them or copy their contents into tracked files.

## Project documentation

Use following files to get case specific context:

- Error handling: `docs/error-handling.md`
- Modules: `docs/modules.md`
- Contributing (feature module per domain entity): `docs/CONTRIBUTING.md`
