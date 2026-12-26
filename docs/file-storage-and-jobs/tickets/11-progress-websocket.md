# 11. Per-user progress WebSocket

**Depends on:** 02, 10

## Goal

Every open tab and device of a user, and every tab of a guest session, shows live progress for each job.

## Scope

- Key connections by `Owner`, with several connections per owner. Limit them to 10 per owner. The map key must not expose the session id in logs
- Message: `job_id`, `status`, `progress` (0 to 1), `error`. Replaces `file_name`, `value` and `done`
- Send on every status change from queueing onwards, and during ffmpeg progress, at most a few times a second per job
- Send `done` only after the output is stored and the database is updated. Today "done" is sent when ffmpeg ends
- Slow or closed connections never block workers. Progress messages may be dropped; status messages shouldn't be, so close a connection that can't take one
- Update the OpenAPI schema

## Acceptance criteria

- [x] Two connections of one user receive the same messages
- [x] Closing one leaves the other working
- [x] Owners never receive messages about other owners' jobs, including a guest and a user in the same browser
- [x] Two jobs with the same file name can be told apart
- [x] After `done` arrives, the output can be downloaded straight away
- [x] Closed connections are removed from memory

## Tests

- Rework `tests/video_websocket.rs`: several connections, separate users and guests, message order, disconnects, connection limit

## Notes

Messages aren't replayed. After connecting, clients read the job from the API to get the current state.
