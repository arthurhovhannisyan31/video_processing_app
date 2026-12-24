# 09. Queue a processing job

**Depends on:** 06

Ship together with ticket 10. Until then, queued jobs wait.

## Goal

`POST /video/jobs` takes options for a stored file and returns immediately.

## Scope

- JSON body: `file_id`, `operation`, `codec`, `preset`, `quality`, `format`
- Reuse the parsing in `features/video/process/types.rs`. Keep allowed values in the OpenAPI spec
- Validate the combination: quality must suit the codec, and webm needs VP9, mov needs H.264
- Find the job through the file; it must be a source file of the request's owner
- Guests may have one active (`queued` or `processing`) job. Check it in the same transaction as the status update, under the owner's advisory lock from ticket 05, and return 409 with a message suggesting to wait or sign in
- Move `ready` or `error` to `queued` in one conditional update: store `options`, set `queued_at`, reset `attempts`, `error`, `started_at` and `finished_at`
- Wake the workers, and return 202 with the job
- Remove the multipart processing reader

## Acceptance criteria

- [x] A `ready` job is queued with its options
- [x] An `error` job is queued again only if its source is stored; otherwise 409
- [x] Queued, processing and done jobs return 409; an expired job returns 410
- [x] Two identical requests at once: one gets 202, the other 409
- [x] Unknown files, output files and other owners' files return 404
- [x] A guest with an active job gets 409 for a second one, also when both requests arrive at once; a user doesn't
- [x] Unsupported values and combinations return 400 and leave the job unchanged

## Tests

- Port the option cases from `tests/video_process.rs` to JSON, without the field order tests
- Each status, ownership, parallel requests, and the guest active-job limit
