# 13. Expiry and cleanup

**Depends on:** 05, 10

## Goal

Old files are removed automatically, and storage and database stay in step.

## Scope

- Periodic task with `BACKEND_STORAGE_RETENTION_DAYS` (default 30), `BACKEND_GUEST_RETENTION_HOURS` (default 24) and `BACKEND_STORAGE_CLEANUP_INTERVAL_SEC` (default 3600)
- **User expiry:** move user jobs in `ready`, `done` and `error` with an old `updated_at` to `expired`, set `deleted_at` on their files, then delete the objects. Keep job, logs and metadata
- **Guest deletion:** delete guest jobs in `ready`, `done` and `error` older than the guest retention, with their files and logs, then delete the objects. Nobody can open them once the session is gone. Guests never have `expired` jobs
- **Abandoned uploads:** set jobs `inspecting` for more than 15 minutes to `error` and log the failed step. A client disconnect stops the handler, so nothing else does this
- **Stale reservations:** remove those older than 15 minutes, unless the job is `processing`
- **Orphaned objects:** delete objects older than one hour that have no matching row, or whose row has `deleted_at` set
- **Unfinished multipart uploads:** abort those older than one hour. A killed backend leaves them behind; they take disk space but Garage doesn't count them towards the total limit (see ticket 04)
- Work in batches, log a summary of each run, and stop on shutdown

## Acceptance criteria

- [ ] Queued and processing jobs never expire
- [ ] Expired user jobs stay listed; their files return 410 and no longer count towards the quota
- [ ] Old guest jobs disappear completely and free the guest total
- [ ] A job queued for retry at the same moment is either expired or queued, never both
- [ ] Objects and reservations of uploads in progress aren't touched
- [ ] If Garage is down, the task logs an error and tries again next time
- [ ] Running it twice changes nothing the second time

## Tests

- Call each step directly with prepared timestamps, not by waiting
- Retry against expiry, user jobs and guest jobs at both retention limits, and orphans just below and above the age limit
