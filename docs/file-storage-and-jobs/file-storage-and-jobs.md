# PRD: File storage and background jobs (backend)

Tickets: [`prd/tickets/`](./tickets/)

## Problem Statement

Video processing keeps nothing. A user uploads a file to inspect it, uploads the same file again to process it, and has to keep
the tab open until the result is streamed back. Closing the tab or losing the connection loses the work. Users can't
see what they uploaded before, why something failed, or download a result a second time.

The API also has no notion of ownership: video routes are open to anyone and only linked to a browser session. All
callers share one rate limit per IP address, whether they have an account or not.

## Solution

Everyone can use the app. Visitors without an account work as **guests**, identified by their session cookie, with
smaller limits and shorter retention. Signed-in users, identified by their JWT, get the full limits and keep their history.

Each owner, user or guest, gets private storage for their videos. An upload is inspected and stored once, which creates a **job**.
The user then picks processing options for that job, and processing runs in the background whether or not the user stays
connected. Users can list their jobs, read inspection data and history, preview and download both the original and the
processed file, and delete jobs to free space.

Storage is limited per user and in total, and files expire after a retention period.

### Glossary

| Term | Meaning |
|---|---|
| Owner | Who a job belongs to: a signed-in **user** (by `user_id`) or a **guest** (by session id) |
| Guest | A visitor without a valid JWT, identified by the backend's session cookie |
| Job | One uploaded video and everything done with it. Has at most one source file and one output file |
| Source / output | The uploaded file / the processed result |
| Job log | Append-only history of a job's steps. Never used to work out the current status |
| Reservation | A `files` row created before its object is stored. It counts towards the quota |

## User Stories

Ticket numbers are in brackets. "User" means any owner, guest or signed in, unless a story says otherwise.

### Access

1. As a signed-in user, I want all video features tied to my account, so that nobody else can see my files. [02]
2. As a signed-in user, I want previews, downloads and live updates to work in the browser without extra steps, so that I only
   sign in once. [02, 08, 11]
3. As a visitor without an account, I want to try inspection and processing without signing up, so that I can see whether
   the app is useful. [02, 06, 09]
4. As a guest, I want my jobs tied to my browser session, so that other visitors can't see them. [02, 07]
5. As a client with an expired or invalid token, I want a 401 rather than silently becoming a guest, so that I can send the
   user to sign-in instead of showing an empty history. [02]
6. As a user, I want another owner who guesses my job id to get "not found", so that they can't learn the job exists.
   [07, 08, 09, 12]
7. As a user who changed their password, I want older tokens rejected for my videos too, so that a stolen token stops
   working. [02]
8. As a user, I want other websites prevented from acting on my videos through my browser, so that my files are safe. [02]

### Upload and inspection

9. As a user, I want to upload an MP4 and get its inspection data, so that I can choose suitable options. [06]
10. As a user, I want my upload stored, so that I don't have to send it again for processing. [03, 04, 06]
11. As a user, I want the response to include the job and file ids, so that I can start processing. [06]
12. As a user, I want a clear error when a file is broken, too large or unsupported, so that I know what to fix. [06]
13. As a user, I want failed uploads to appear in my history with the reason, so that I can tell what happened. [06, 07]
14. As a user, I want two files with the same name handled separately, so that their results don't get mixed up. [06, 11]

### Quota

15. As a user, I want to be told when I've used up my space, so that I know to delete something. [05, 06]
16. As a user, I want a different message when the whole service is full, so that I don't delete files for nothing. [05, 06]
17. As a user, I want limits to apply per account, so that one heavy user can't use up everyone's space. [05]
18. As the operator, I want a hard limit on total storage, so that videos can't fill the disk Postgres uses. [04]
19. As the operator, I want all limits configurable, so that I can adjust them to the server. [04, 05]

### Processing

20. As a user, I want to start processing using a stored file and chosen options, so that there is no second upload. [09]
21. As a user, I want an immediate response, so that I'm not stuck waiting on a long request. [09]
22. As a user, I want processing to continue after I close the tab, so that I can come back for the result. [10]
23. As a user, I want processing to survive a server restart, so that my job isn't lost during a deploy. [10]
24. As a user, I want to retry failed processing with other options, so that I don't have to upload again. [09]
25. As a user, I want unsupported option combinations rejected straight away, so that I don't wait for a certain failure. [09]
26. As a user, I want a finished job protected from being processed again, so that its result isn't replaced by accident. [09]
27. As the operator, I want the number of parallel ffmpeg processes limited, so that the server stays responsive. [10]

### Progress

28. As a user, I want live progress for each job, so that I know how long to wait. [11]
29. As a user, I want progress in every open tab and device, so that a second tab isn't rejected. [11]
30. As a user who reconnects, I want to read the current job status from the API, so that I don't miss a change. [07, 11]

### History and files

31. As a user, I want my jobs listed newest first with their status, so that I can find recent work. [07]
32. As a user, I want to load the list in pages, so that it stays fast. [07]
33. As a user, I want to open a job and see inspection data, chosen options, sizes and timing, so that I can judge the
    result. [07]
34. As a user, I want to see the steps of a job, so that I can understand a failure. [07]
35. As a user, I want to preview and seek in a stored video, so that I can check it before downloading. [08]
36. As a user, I want to download the source or the output with a sensible file name, so that I can use it. [08]

### Deletion and expiry

37. As a user, I want to delete a job with its files, so that I free space and remove my data. [12]
38. As a user, I want deleting an active job to stop it, so that a wrong choice doesn't hold things up. [12]
39. As a user, I want old files removed automatically, so that forgotten jobs don't use my quota. [13]
40. As a signed-in user, I want expired jobs to stay in my history, so that I can still see what I did. [07, 13]
41. As the operator, I want leftover files cleaned up automatically, so that storage matches the database. [13]

### Guests and rate limits

42. As a signed-in user, I want a higher rate limit than guests, so that an account is worth having. [15]
43. As a guest, I want a clear 429 with a hint to sign in when I hit my limit, so that I know how to continue. [15]
44. As the operator, I want guests rate limited per session and per IP address, so that clearing cookies doesn't remove
    the limit. [15]
45. As the operator, I want guests to have less space, shorter retention and one active job at a time, so that anonymous
    use can't crowd out accounts. [05, 09, 13]
46. As the operator, I want a cap on all guest storage together, so that many guest sessions can't fill the service. [05]
47. As a guest, I want my guest jobs removed after the retention period, so that nothing is kept about me. [13]

## Implementation Decisions

### Access

- Every video route, including the WebSocket, is open to users and guests. Each request is resolved to one **owner**:
  1. A JWT in the `Authorization: Bearer` header, or else in an HttpOnly cookie named `access_token`, makes the request a
     signed-in user. The header wins if both are sent. Cookies are needed because `<video>`, download links and browser
     WebSockets can't send the header.
  2. A JWT that is present but invalid, expired or issued before a password change returns 401. It never falls back to guest.
  3. With no JWT, the request is a guest, identified by the existing `axum_session` session cookie. A guest without a
     session gets a new one on the first response.
- The session cookie is HttpOnly, SameSite=Lax and Secure in production. Its lifetime is at least the guest retention
  period, and it's renewed on use. The session id never appears in logs, responses or object keys.
- Requests authenticated by any cookie (`access_token` or session) must carry an `Origin` from the configured CORS origins
  when they change state or open a WebSocket. Bearer requests are exempt, since browsers never attach that header on their own.
- The backend only reads `access_token`. Setting it at login is the frontend's job (see Further Notes).
- Jobs and files of another owner return 404. A guest who signs in doesn't take their guest jobs along (see Out of Scope),
  and a signed-in request never sees jobs of its browser's guest session.
- `/api/auth/*` and `/api/system/*` keep their current behaviour.

### Rate limits

- Two separate limiters apply to the video POST routes (`/video/inspect`, `/video/jobs`) and to opening the WebSocket:
  - **Users:** keyed by `user_id` from the JWT, not by the token, so signing in again doesn't reset it.
  - **Guests:** keyed by session id, plus a second limiter keyed by client IP address. A guest request must pass both, so
    dropping the cookie to get a new session doesn't remove the limit.
- Guest limits are stricter. Exceeding either limit returns 429 with a `Retry-After` header; the guest message suggests
  signing in.
- Identity is resolved before rate limiting, so a request with an invalid token gets 401, not 429.
- GET routes (list, details, logs, file preview) aren't rate limited, so listing and video seeking stay smooth. They're
  still scoped by owner.
- As today, rate limiting is active only when `IS_PRODUCTION=true`; auth routes keep their own IP limiter.

### Storage

- A `FileStorage` abstraction offers write, read, ranged read, delete and list. It knows nothing about users; services check
  ownership in Postgres before they call it.
- Implementation uses the `object_store` crate: S3 backend against Garage at runtime, in-memory backend in tests.
- Garage runs in its own container on the internal Docker network, with no published port in production.
- Object key: `jobs/{job_id}/{kind}.{ext}`. Job ids are unique for users and guests alike, and keys never contain the session id or
  user-supplied file names. Keys never appear in API responses.
- Files are served through the backend. Clients never get Garage URLs.
- ffmpeg and ffprobe keep working on local temp files. Workers copy the source from storage to a temp directory.

### Limits

All are configurable by environment variable.

| Limit | Signed-in user | Guest | Enforced by |
|---|---|---|---|
| Request body for one upload | 5 MB | 5 MB | nginx and backend |
| Storage per owner | 100 MB | 20 MB | backend |
| Storage for all guests together | – | 1 GB | backend |
| Total storage | 5 GB, shared | | Garage bucket limit |
| Retention | 30 days, then `expired` | 24 hours, then deleted | cleanup task |
| Active (queued or processing) jobs per owner | unlimited | 1 | backend |
| POST and WebSocket rate limit, per owner | burst 100, 1 more every 60 s (today's values) | burst 10, 1 more every 60 s | rate limiter |
| POST and WebSocket rate limit, per IP | – | burst 30, 1 more every 60 s | rate limiter |
| WebSocket connections per owner | 10 | 10 | backend |
| Parallel ffmpeg jobs | 8 (existing setting), shared | | worker pool |
| Processing attempts after restarts | 3 | 3 | worker pool |

Sources and outputs both count towards the owner's limit. Rate limit defaults are starting points to tune in production.
Workers take jobs in queue order, with no priority for users.

### Schema

**jobs**

| Column | Notes |
|---|---|
| `id` | uuid, primary key |
| `user_id` | uuid, references users; null for guest jobs |
| `guest_session_id` | text, the guest's session id; null for user jobs |
| `status` | see status flow |
| `file_name` | original upload name; null until the upload is read |
| `options` | jsonb, the processing options; null before processing |
| `error` | user-facing message; null unless `status = error` |
| `attempts` | worker attempts for the current request, default 0 |
| `queued_at`, `started_at`, `finished_at` | processing timings, nullable |
| `created_at`, `updated_at` | `updated_at` changes with every status change |

A CHECK makes exactly one of `user_id` and `guest_session_id` non-null.

Indexes: `(user_id, created_at DESC, id)` and `(guest_session_id, created_at DESC, id)` for the list, partial on the
non-null column, and `queued_at` where `status = 'queued'` for the queue.

**files**

| Column | Notes |
|---|---|
| `id` | uuid, primary key |
| `user_id`, `guest_session_id` | same owner as the job, copied so quota sums need no join |
| `job_id` | references jobs |
| `kind` | `source` or `output`; unique together with `job_id` |
| `name` | file name shown to the user |
| `size_bytes`, `mime_type` | |
| `meta` | jsonb, inspection data |
| `path` | object key |
| `stored_at` | null while the row is only a reservation |
| `deleted_at` | set when an expired object is removed |
| `created_at` | |

**job_logs**

| Column | Notes |
|---|---|
| `id` | bigint identity, primary key |
| `job_id` | references jobs; indexed with `id` |
| `type` | `inspection`, `upload`, `processing` |
| `progress` | `start`, `error`, `finish` |
| `details` | text, nullable; safe to show to the user |
| `created_at` | |

Foreign keys cascade on delete. Enum-like columns are text with CHECK constraints. `jobs` doesn't reference `files`, which
avoids a circular dependency. `guest_session_id` has no foreign key to `axum_session`'s table, which the library manages
outside the migrations.

### Status flow

```text
inspecting ──► ready ──► queued ──► processing ──► done
     │                    ▲  ▲          │  │
     │                    │  └─restart──┘  │
     ▼                    │                ▼
   error ─────────────────┴───retry──── error

ready, done, error ──► expired          (user jobs)
ready, done, error ──► deleted          (guest jobs)
```

- Every transition is a conditional update on the expected current status. If no row changes, the caller lost a race and
  must stop and discard its result.
- Retry is allowed only if the source file is still stored. It resets `attempts`, `error` and the timings.
- `done` and `expired` can't be processed again.

### Log sequence

| Step | Logs |
|---|---|
| Inspection | `inspection/start`, then `inspection/finish` or `inspection/error` |
| Storing the source | `upload/start`, then `upload/finish` or `upload/error` |
| Processing, including storing the output | `processing/start`, then `processing/finish` or `processing/error` |

`processing/start` is written when a worker starts, so a job interrupted by a restart has more than one. Previews and downloads
are not logged. Status changes and their log rows are written in one transaction.

### API contract

All paths are under `/api`. Errors use the existing `{ "message": "..." }` body, except 401, which stays empty.
Every route accepts users and guests. Any route returns 401 for an invalid JWT, and the POST routes and the WebSocket
return 429 when rate limited.

| Route | Success | Specific errors |
|---|---|---|
| `POST /video/inspect` | 200: existing inspection fields plus `job_id`, `file_id` | 400 invalid file, 409 user quota, 413 body size, 507 storage full |
| `POST /video/jobs` | 202: job | 400 invalid options, 404 unknown file, 409 wrong job status or guest already has an active job, 410 source expired |
| `GET /video/jobs?limit&offset` | 200: `items`, `total`, `limit`, `offset` | 400 invalid paging |
| `GET /video/jobs/{id}` | 200: job with files and metadata | 404 |
| `GET /video/jobs/{id}/logs` | 200: logs, oldest first | 404 |
| `GET /video/jobs/{id}/files/{kind}` | 200 or 206: file content | 404, 410 expired, 416 invalid range |
| `DELETE /video/jobs/{id}` | 204 | 404 |
| `GET /video/ws` | 101 | 403 origin not allowed |

- `POST /video/jobs` takes JSON: `file_id` (the source file), `operation`, `codec`, `preset`, `quality`, `format`. Values are the same as today,
  but field order no longer matters.
- `limit` defaults to 20, maximum 100. Order is `created_at` descending, then `id`.
- List items include status, file name, latest log, and source and output summaries.
- `?download=true` sends the file as an attachment; otherwise it is served inline.
- WebSocket messages: `job_id`, `status`, `progress` (0 to 1), `error`.
- Body limits apply to the two POST routes only. Rate limits are described above.
- `GET /video/jobs` and `GET /video/jobs/{id}` include `owner`: `user` or `guest`, and for guests `expires_at`, so the
  client can show when guest files disappear.

### Quota and consistency

Postgres and Garage can't share a transaction, so the order of steps matters:

1. In one transaction, take a transaction-level advisory lock for the owner, add up the sizes of the owner's files that aren't
   deleted, and insert the reservation if it fits. For guests, also take the advisory lock for all guests and check the
   guest total. Parallel uploads can't exceed either limit this way. Advisory locks work the same for users and guests,
   who have no row to lock.
2. Store the object, then set `stored_at`. If storing fails, remove the reservation.
3. Deletion removes or marks the rows first, then the objects. A failed object deletion is picked up by cleanup.

If an output doesn't fit, the job ends in `error` with a quota message, and the user can retry after freeing space.

### Background processing

- Workers are tasks inside the backend. They claim the oldest queued job with `FOR UPDATE SKIP LOCKED`, are woken when a job
  is queued, and also poll as a fallback.
- On startup, jobs left in `processing` return to `queued`, or to `error` once they have used 3 attempts. This assumes a single backend
  instance.
- On shutdown, workers stop claiming, running ffmpeg processes are stopped, and their jobs are requeued.
- A failed ffmpeg run isn't retried automatically, because the same input would usually fail again.
- Deleting an active job cancels its ffmpeg process.

### Cleanup

A periodic task:

- expires user jobs in `ready`, `done` and `error` whose last status change is older than the user retention period
- deletes guest jobs in `ready`, `done` and `error`, with their files and logs, once the last status change is older than the
  guest retention period. Nobody can open them once the session is gone, so they aren't kept as `expired`
- marks jobs stuck in `inspecting` as `error`, for example after the client disconnected
- removes stale reservations that don't belong to an active job
- deletes objects without a matching live row, skipping recent ones so that uploads in progress are safe

### Removed

The in-memory inspection cache and the multipart processing reader have no remaining use and are removed. The session store
stays: it identifies guests.

## Out of Scope

- All frontend work: landing page, sidebar, files table, upload dialog, Analytics
- CI changes
- Several outputs per upload, or processing a finished job again
- Cancelling a job while keeping its upload
- Resumable uploads, sharing files between users, thumbnails
- Several backend instances. This would need job leases, shared progress messages and shared rate limiters
- Moving a guest's jobs to their account when they sign up or sign in
- Queue priority for signed-in users over guests
- Captcha or other bot checks for guests
- Input formats other than MP4

## Further Notes

### Risks

- **The current frontend stops working** once the routes change. Don't release to `main` before the frontend PRD is done.
- **Git hooks and CI will fail** once the frontend client is regenerated, because both type-check the frontend. Decide how to
  handle this before starting ticket 06.
- **Guest abuse.** Guests can get new sessions at will, so per-session limits alone don't stop one client. The per-IP
  limiter and the guest storage cap bound the damage; clients behind one NAT share the per-IP limit. Every new guest also
  writes a session row to Postgres, which `axum_session` expires on its own.
- **Garage's behaviour is unconfirmed.** Ticket 04 starts by checking that its bucket limit rejects writes and how accurately. If
  it doesn't, the backend must also enforce the total.

### Contract for the frontend PRD

- Next.js sets `access_token` at login and sign-up: HttpOnly, Secure, SameSite=Lax, shared with the API subdomain, and expiring
  with the JWT. It clears the cookie on sign-out.
- The frontend session lasts 7 days and the JWT 24 hours. These must be aligned, or users will look signed in while
  the API returns 401.
- Browsers can't play every output format, MKV in particular, so the preview needs a fallback.
- Requests must send cookies (`withCredentials`) so that guests keep their session. The proxy must stop redirecting
  video pages to sign-in; a 401 means "token invalid", not "guest".
- Guests should see that their files are kept for 24 hours and aren't moved to an account when they sign up.
