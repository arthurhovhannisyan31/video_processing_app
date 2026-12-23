# 06. Upload and inspection

**Depends on:** 01, 02, 03, 05

**Before starting:** agree how to handle failing frontend checks in the git hooks (PRD, Risks).

## Goal

`POST /video/inspect` creates a job, inspects the upload and stores it.

## Scope

1. Reject with 409 if the owner (or, for guests, the guest total) has no space left, before creating a job
2. Create the job as `inspecting` for the request's `Owner` and log `inspection/start`
3. Read and validate the upload, save `file_name`, run ffprobe, log `inspection/finish`
4. Log `upload/start`, then reserve and store the source with its inspection data in `meta`
5. Set the job to `ready` and log `upload/finish`
6. Return the existing inspection fields plus `job_id` and `file_id`

Also:

- On failure, set the job to `error` and log the failed step. Messages stored in `error` and `details` are safe to show to users; full ffprobe output and local paths go to the server log only
- If the job was deleted meanwhile, remove the stored object and return 404
- Apply the body limit to the POST routes only. Rate limits are ticket 15
- Reuse `features/video/inspect/*`

## Acceptance criteria

- [x] A valid upload gives a `ready` job, one source file and four logs in the PRD's order
- [x] Invalid uploads keep today's status codes and leave an `error` job with a reason
- [x] Failure to store leaves no reservation and no object
- [x] Two uploads with the same name create two separate jobs
- [x] Broken and malicious file names can't affect the object key
- [x] Works the same for a user and a guest, and the job records the right owner

## Tests

- Rework `tests/video_inspect.rs` and `tests/video_body_limit.rs`, keeping the existing media edge cases
- Assert job, file and log rows for success, invalid file, quota and storage failure, as a user and as a guest
