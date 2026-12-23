# 07. List, details and logs

**Depends on:** 01, 02

## Goal

Users and guests can see their own jobs, details and history.

## Scope

- `GET /video/jobs` with `limit` (default 20, 1 to 100) and `offset` (default 0)
- `GET /video/jobs/{id}` and `GET /video/jobs/{id}/logs`, using the constants already in `router.rs`
- DTOs for job, file and log. File DTOs say whether the content is still available and leave out the storage path
- Jobs include `owner` (`user` or `guest`); guest jobs also include `expires_at`, worked out from `updated_at` and the guest retention
- Load the list with a fixed number of queries, not one per job

## Acceptance criteria

- [x] Newest first, with a stable order for equal timestamps
- [x] `total` counts all of the owner's jobs, not just the page
- [x] An offset past the end returns an empty list
- [x] Invalid paging returns 400
- [x] Failed jobs without files and expired jobs are listed correctly
- [x] Another owner's job returns 404, same as an unknown id, in all four user/guest combinations
- [x] A guest with a new session sees an empty list
- [x] No response contains a storage path

## Tests

- Fixture with two users, two guests and jobs in every status
- Page boundaries, ordering, latest log, ownership

## Notes

New uploads shift offset pages, so clients that load more should drop duplicates by job id.
