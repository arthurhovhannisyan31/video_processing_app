# 14. Remove old code, docs, full check

**Depends on:** 04, 06–13, 15

## Goal

Leave no unused code behind, bring the docs up to date, and check the whole flow.

## Scope

- Keep `axum_session`: it identifies guests. Remove only video code that used the session id for the cache key and WebSocket map
- Remove the metadata cache, `mini_moka`, `StaleCache`, `core/hash.rs` if unused, and the old response builder and specs
- Remove `#[allow(dead_code)]` from auth code that is now used
- Regenerate `openapi.json` and update the files in `http-client/`
- Replace `BACKEND_VIDEO_RATE_LIMIT_*` in `.env.template`, the deploy workflow and READMEs with the variables from ticket 15
- Update `AGENTS.md` (video flow, owners and guests, sessions, rate limits), `README.md`, `modules/backend/README.md`, `docs/*` and the `coding-standards` skill with the `docs-maintenance` skill

## Acceptance criteria

- [x] Unused dependencies and code are gone
- [ ] The docs describe the new flow, storage setup and every new env var
- [x] The OpenAPI spec covers every route and status in the PRD

## Full check on the dev compose stack

- [x] Sign in, upload, process, watch progress in two connections, preview with seeking, download, delete
- [x] Do the same as a guest; then sign in in the same browser and see only the account's jobs
- [ ] With `IS_PRODUCTION=true`, hit the guest limit (429), clear cookies and hit the per-IP limit, then sign in and continue
- [x] As a guest, hit the guest limit and the one-active-job limit (409)
- [x] Restart the backend during processing; the job finishes
- [x] A second user or guest can't reach the first user's job
- [x] Reach the user limit (409), then the total limit (507), and recover from both by deleting
- [x] Stop Garage; uploads fail cleanly and work again after it returns

## Open until ticket 15

The backend still reads `BACKEND_VIDEO_RATE_LIMIT_*`, so these stay as they are until ticket 15 replaces them:

- the variables in `.env.template`, the deploy workflow and `modules/backend/README.md`
- the rate limit descriptions in `AGENTS.md`, `README.md` and the `coding-standards` skill
- the rate limit item of the full check

## Full check results

Checked on 2026-12-29 through the HTTP and WebSocket API, in a separate compose project with test credentials and small
limits. The browser UI wasn't part of it: the frontend still uses the old processing flow.
