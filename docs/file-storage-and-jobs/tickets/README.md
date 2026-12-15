# Tickets: file storage and background jobs

PRD: [`../file-storage-and-jobs.md`](../file-storage-and-jobs.md). The PRD is the source of truth for schema, statuses and API contract.

| # | Ticket | Depends on |
|---|---|---|
| 01 | [Schema, models and repositories](./01-schema-and-repositories.md) | – |
| 02 | [Owner identity on video routes](./02-video-auth.md) | – |
| 03 | [File storage abstraction](./03-file-storage.md) | – |
| 04 | [Garage containers and configuration](./04-garage-deployment.md) | 03 |
| 05 | [Quota reservations and errors](./05-quota.md) | 01, 03 |
| 06 | [Upload and inspection](./06-inspect-flow.md) | 01, 02, 03, 05 |
| 07 | [List, details and logs](./07-jobs-read-api.md) | 01, 02 |
| 08 | [File preview and download](./08-file-serving.md) | 01, 02, 03, 06 |
| 09 | [Queue a processing job](./09-enqueue-processing.md) | 06 |
| 10 | [Worker pool](./10-worker-pool.md) | 03, 05, 09 |
| 11 | [Per-user progress WebSocket](./11-progress-websocket.md) | 02, 10 |
| 12 | [Delete and cancel](./12-delete-job.md) | 10 |
| 13 | [Expiry and cleanup](./13-expiry-and-cleanup.md) | 05, 10 |
| 14 | [Remove old code, docs, full check](./14-cleanup-and-docs.md) | 04, 06–13, 15 |
| 15 | [Rate limits for users and guests](./15-rate-limits.md) | 02 |

01, 02 and 03 can start in parallel. 09 and 10 should ship together, since queued jobs wait until workers exist. 15 can start
once 02 is done, and should ship before guests can upload in production (ticket 06).

## Definition of done

Applies to every ticket that changes code:

- Follows the `coding-standards` skill
- Success path and every documented error covered by tests
- `cargo clippy --all-features --all-targets`, `cargo fmt -- --check` and `cargo nextest run` pass in `modules/backend`
- `make prepare-backend` run and `.sqlx/` updated after query changes
- `#[utoipa::path]` and `src/core/openapi.rs` updated after route changes
- New env vars added to `.env.template` and `modules/backend/README.md`
- New state wired into `AppState::new` and `tests/common/utils.rs`

Frontend checks are expected to fail once the API client is regenerated. See Risks in the PRD, and agree on an approach before ticket 06.
