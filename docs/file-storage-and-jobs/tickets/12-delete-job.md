# 12. Delete and cancel

**Depends on:** 10

## Goal

Users and guests can delete their own jobs in any status, which stops any work and frees the space.

## Scope

- `DELETE /video/jobs/{id}`, returning 204
- Delete the row with its files and logs, then cancel the running worker, then delete the objects
- ffmpeg is stopped, not left to finish
- If deleting an object fails, log it and still return 204; ticket 13 removes the object later
- An upload or worker that finishes after the deletion discards its result

## Acceptance criteria

- [x] Works in every status, including `inspecting` and `expired`
- [x] Deleting a running job stops ffmpeg and frees the worker within a few seconds
- [x] Deleting a queued job means it never starts
- [x] The space is available again immediately
- [x] No rows or objects remain, even if the job finishes at the same moment
- [x] A second delete and another owner's job return 404

## Tests

- One per status; deletion during processing; deletion just before the output is confirmed
- A storage stub that fails on delete
