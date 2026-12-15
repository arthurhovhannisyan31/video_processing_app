# 01. Schema, models and repositories

**Depends on:** –

## Goal

Persist jobs, files and logs, with a typed data layer the other tickets build on.

## Scope

- Migrations for `jobs`, `files` and `job_logs` as defined in the PRD, with CHECK constraints, foreign keys and indexes
- Models: `JobId`, `FileId`, `JobStatus`, `FileKind`, `JobType`, `JobProgress`, `Job`, `StoredFile`, `JobLog`, and `Owner` (`User(UserId)` or `Guest(SessionId)`, reusing `core::session::SessionId`)
- Owner columns on `jobs` and `files`: `user_id` or `guest_session_id`, exactly one set (CHECK). `SessionId` has no `Display` or `Debug` output of its value, so it can't leak into logs
- Move the uncommitted `JobType` and `JobProgress` from `features/video/configs.rs` into the models. Drop `Process` and `Download`; use lowercase database values
- Repository traits with Postgres implementations, following `UserRepository` / `PostgresUserRepository`
- Job reads always take an `Owner`, except internal worker and cleanup queries
- One status transition method: takes expected and new status, updates `updated_at`, writes the optional log row in the same transaction, and reports whether a row changed

## Acceptance criteria

- [x] Migrations run on an empty database and on one that already has users
- [x] A job can't have two files of the same kind
- [x] Invalid status, kind, type and progress values are rejected by the database
- [x] Deleting a job removes its files and logs; deleting a user removes their jobs
- [x] A row with both or neither owner column set is rejected
- [x] A transition from an unexpected status changes nothing and writes no log

## Tests

- Repository tests for each constraint, cascade and transition
- Reading a job as another user, another guest, or a guest reading a user's job (and the reverse) returns nothing
- Two concurrent transitions from the same status: exactly one succeeds
