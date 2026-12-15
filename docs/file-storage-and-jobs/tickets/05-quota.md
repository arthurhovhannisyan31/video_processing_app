# 05. Quota reservations and errors

**Depends on:** 01, 03

## Goal

Keep each owner within their limit, and guests within their shared limit, even with parallel uploads, and report clearly which limit was reached.

## Scope

- `BACKEND_STORAGE_USER_LIMIT_BYTES` (default 100 MB), `BACKEND_STORAGE_GUEST_LIMIT_BYTES` (20 MB) and `BACKEND_STORAGE_GUEST_TOTAL_LIMIT_BYTES` (1 GB)
- A service that reserves space, stores the object, then confirms or releases the reservation, following "Quota and consistency" in the PRD. Uploads and workers both use it
- Serialise reservations with `pg_advisory_xact_lock`: one key per owner, plus one shared key for the guest total. Lock the guest total after the owner, always in that order
- Usage counts all of an owner's `files` rows with `deleted_at` null, reservations included; the guest total counts every guest row
- Errors: owner limit and guest total map to 409, with different messages (the guest total one suggests signing in); storage full maps to a new `ApplicationError` variant with status 507
- Log storage-full events as errors so the operator notices
- Update `docs/error-handling.md`

## Acceptance criteria

- [ ] A file that fits exactly is accepted; one byte more is rejected
- [ ] Parallel reservations can't exceed the limit together
- [ ] A failed store releases the reservation and the space
- [ ] One owner's usage doesn't affect another's, including a user and a guest
- [ ] Guests are held to the guest limit; users aren't affected by the guest total
- [ ] Parallel guest reservations can't exceed the guest total
- [ ] All three messages tell the user what to do, and differ from each other
- [ ] No lock is held while the object is being uploaded

## Tests

- Limits for users and guests, release on failure, and parallel reservations near each limit
- A storage stub that returns storage full
