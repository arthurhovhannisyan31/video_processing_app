# 02. Owner identity on video routes

**Depends on:** –

## Goal

Every video request is resolved to one owner: a signed-in user from the JWT, or a guest from the session cookie.

## Scope

- Extend `features/auth/middleware.rs` to read the JWT from the Bearer header, or else the `access_token` cookie
- An identity middleware on all video routes, including the WebSocket, that puts an `Owner` (ticket 01) into request extensions:
  - valid JWT: `Owner::User`
  - JWT present but invalid, expired or older than the last password change: 401, never a guest
  - no JWT: `Owner::Guest` from the `axum_session` session id
- Handlers take an `Owner` extractor instead of `Session`. `AuthenticatedUser.user_id` is a `String` today, and it's also part of the login response, so don't change that JSON
- Session cookie settings in `core/session.rs`: HttpOnly, SameSite=Lax, Secure in production, lifetime of at least `BACKEND_GUEST_RETENTION_HOURS` and renewed on use. Check that `SESSION_COOKIE_PATH` covers `/api/video`
- Never log the session id; log the owner kind and, for users, the user id
- Origin check for POST, PUT, PATCH, DELETE and WebSocket requests authenticated by any cookie (`access_token` or session), using `BACKEND_CORS_ORIGINS`. A missing or unknown Origin returns 403
- CORS: allow `Range`, and expose `Content-Range`, `Accept-Ranges`, `Content-Length` and `Content-Disposition`
- Document both auth methods and guest access in the OpenAPI spec
- Don't change who sets the cookie; that belongs to the frontend PRD

## Acceptance criteria

- [x] A request with no token is a guest; a first request without a session gets a session cookie
- [x] Two requests with the same session cookie are the same guest; different cookies are different guests
- [x] Malformed, expired and wrongly signed tokens return 401 instead of falling back to guest
- [x] Tokens issued before the last password change return 401
- [x] A valid header or a valid cookie works; the header wins if both are sent
- [x] A signed-in request that also carries a session cookie is the user, not the guest
- [x] Cookie requests (either cookie) that change state from an unknown or missing Origin return 403
- [x] Bearer requests work without an Origin
- [x] Auth and system routes stay public

## Tests

- Each case above, on one GET route, one POST route and the WebSocket
- Test helpers for a signed-in client and a guest client; existing video tests run as both where it matters
