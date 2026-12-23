# 10. Worker pool

**Depends on:** 03, 05, 09

## Goal

Queued jobs are processed in the background and survive restarts.

## Scope

- Start `BACKEND_VIDEO_MAX_CONCURRENT_JOBS` workers with the server, replacing the semaphore
- Claim the oldest queued job with `FOR UPDATE SKIP LOCKED`: set `processing`, `started_at`, increase `attempts`, log `processing/start`. Don't hold the transaction open while processing
- Copy the source to a temp directory, run ffmpeg with the existing argument builders, inspect the output, then reserve and store it under the job's owner, so guest outputs count towards the guest limits. Name it with `output_file_name` (`features/files/names.rs`)
- Users and guests share the queue in `queued_at` order
- Set `done` and `finished_at`, and log `processing/finish`. On failure, set `error` and log `processing/error` with a message that is safe to show
- If the final update changes no row, the job was deleted: discard the output
- Keep a cancellation token per running job, for ticket 12
- Wake on new jobs, with polling every few seconds as a fallback
- On startup, requeue `processing` jobs, or set `error` after 3 attempts. Remove their leftover output reservations
- On SIGTERM, stop accepting requests and claiming jobs, stop ffmpeg and requeue running jobs within Docker's stop period. `http.rs` has no shutdown handling today
- Separate ffmpeg from the WebSocket map: report progress through an interface that ticket 11 implements

## Acceptance criteria

- [ ] A queued job reaches `done` with a playable output and metadata
- [ ] Disconnecting the client doesn't affect the job
- [ ] No job is processed by two workers
- [ ] No more ffmpeg processes run than configured
- [ ] Timeouts, ffmpeg errors, a missing source and a full quota end in `error` with distinct messages
- [ ] A failing job, database error or panic doesn't stop the worker pool
- [ ] Jobs interrupted by a restart are processed again, up to 3 attempts
- [ ] Temp files are removed in every case

## Tests

- Success for both codecs, and each failure
- Two workers claiming at once
- Startup recovery with jobs at 1 and 3 attempts
- Deleting the job row during processing discards the output
- Test setup can run workers on demand, so tests don't depend on timing
