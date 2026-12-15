# 15. Rate limits for users and guests

**Depends on:** 02

Ship before ticket 06 goes to production, since that's when guests can upload.

## Goal

Signed-in users and guests get separate rate limits, keyed by who they are rather than by IP address alone.

## Scope

- Replace the IP-keyed `GovernorLayer` in `features/video/routes.rs` with a middleware that runs after the identity middleware from ticket 02 and reads the `Owner`
- Three keyed limiters, built with `build_rate_limiter_config` and registered in `system_state.rate_limiters` so the existing cleanup task covers them:
  - users, keyed by `user_id`
  - guests, keyed by session id
  - guests, keyed by client IP using the same extraction as `SmartIpKeyExtractor`
- A guest request must pass both guest limiters. Users don't use the IP limiter
- Apply to `POST /video/inspect`, `POST /video/jobs` and opening `GET /video/ws`. GET routes for listing, details, logs and files aren't limited
- 429 with `Retry-After` and an `ErrorBody` message; the guest message suggests signing in
- Config, replacing `BACKEND_VIDEO_RATE_LIMIT_PERIOD_SEC` and `BACKEND_VIDEO_RATE_LIMIT_SIZE`:

  | Variable | Default |
  |---|---|
  | `BACKEND_VIDEO_USER_RATE_LIMIT_PERIOD_SEC` / `_SIZE` | 60 / 100 |
  | `BACKEND_VIDEO_GUEST_RATE_LIMIT_PERIOD_SEC` / `_SIZE` | 60 / 10 |
  | `BACKEND_VIDEO_GUEST_IP_RATE_LIMIT_PERIOD_SEC` / `_SIZE` | 60 / 30 |

- Active only when `IS_PRODUCTION=true`, as today. Auth routes keep their IP limiter unchanged
- Document 429 on the affected routes in the OpenAPI spec

## Acceptance criteria

- [ ] A user is limited by their own budget, independent of IP and of other users behind the same IP
- [ ] Signing in again, or using a new token, doesn't reset a user's budget
- [ ] A guest is limited per session; a new session from the same IP still hits the per-IP limit
- [ ] A guest at their limit can continue straight away by signing in
- [ ] An invalid token gets 401, not 429, and doesn't use any budget
- [ ] GET routes are never rate limited
- [ ] The session id doesn't appear in logs, including rate-limit warnings

## Tests

- Enable the limiters in tests through config rather than `IS_PRODUCTION`, with small sizes and long periods so results don't depend on timing
- Each case above, using the user and guest test clients from ticket 02 and a fixed `X-Forwarded-For` for IP cases
