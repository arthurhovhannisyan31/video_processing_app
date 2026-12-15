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

- [ ] Unused dependencies and code are gone
- [ ] The docs describe the new flow, storage setup and every new env var
- [ ] The OpenAPI spec covers every route and status in the PRD

## Full check on the dev compose stack

- [ ] Sign in, upload, process, watch progress in two connections, preview with seeking, download, delete
- [ ] Do the same as a guest; then sign in in the same browser and see only the account's jobs
- [ ] With `IS_PRODUCTION=true`, hit the guest limit (429), clear cookies and hit the per-IP limit, then sign in and continue
- [ ] As a guest, hit the guest limit and the one-active-job limit (409)
- [ ] Restart the backend during processing; the job finishes
- [ ] A second user or guest can't reach the first user's job
- [ ] Reach the user limit (409), then the total limit (507), and recover from both by deleting
- [ ] Stop Garage; uploads fail cleanly and work again after it returns
