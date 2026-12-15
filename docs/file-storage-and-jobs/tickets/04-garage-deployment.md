# 04. Garage containers and configuration

**Depends on:** 03

## Goal

Run Garage next to the backend in dev and production, with a hard limit on total storage.

## First step: confirm Garage fits

The PRD assumes behaviour that hasn't been tested. With a pinned version, check and record in this file:

1. Single-node setup without replication
2. Whether a bucket size limit rejects writes, how accurately, and with which error
3. Writes, ranged reads, deletes and listing through `object_store`

If the limit doesn't reject writes reliably, stop and extend ticket 05 so the backend also enforces the total.

## Scope

- Garage service with a pinned version in `docker-compose.dev.yml` and `docker-compose.prod.yml`: data volumes, healthcheck, resource limits. No published port in production
- Repeatable setup of layout, bucket, access key and size limit, safe to run on every deploy
- `STORAGE_TOTAL_LIMIT_BYTES`, default 5 GB. The setup applies changes to it
- Backend waits for a healthy Garage
- `/api/ready` also checks storage; `/api/health` doesn't
- Body limit of 5 MB in both nginx configs and in the backend default (`VIDEO_MAX_BODY_SIZE` is 100 MB today)
- New variables in the deploy workflow, `.env.template` and READMEs. Secrets come from GitHub secrets
- Document running the backend outside Docker against the dev Garage, and what to do when storage is full

## Acceptance criteria

- [ ] A fresh dev stack starts with one command and can store a file
- [ ] Restarting or redeploying keeps stored files, keys and settings
- [ ] A write beyond the total limit fails and reaches the backend as the storage-full error
- [ ] `/api/ready` returns 503 while Garage is down
- [ ] Garage isn't reachable from outside the production host
- [ ] The server has enough free disk for the configured total

## Tests

Manual, with commands and results recorded in the pull request.
