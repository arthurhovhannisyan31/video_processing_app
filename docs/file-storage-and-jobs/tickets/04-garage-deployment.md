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

- [x] A fresh dev stack starts with one command and can store a file
- [x] Restarting or redeploying keeps stored files, keys and settings
- [x] A write beyond the total limit fails and reaches the backend as the storage-full error
- [x] `/api/ready` returns 503 while Garage is down
- [ ] Garage isn't reachable from outside the production host
- [ ] The server has enough free disk for the configured total

## Tests

Manual, with commands and results recorded in the pull request.

## Findings

Checked on 2026-12-19 with `dxflrs/garage:v2.6.0` (latest stable) through `ObjectFileStorage`, with a 20 MB limit.

| Question | Result |
|---|---|
| Single node without replication | Works. `garage server --single-node --default-bucket` creates layout, key and bucket, and can be repeated. It sets no quota, so `garage-setup` does |
| Writes one after another | Exact. A file that fits exactly is accepted; one more byte is rejected |
| Error | 403 with `Bucket size quota is reached` when the multipart upload completes, after the data was sent |
| Parallel writes | Can exceed the limit, because check and write aren't atomic. 6 rounds of 16 parallel 5 MB uploads stored 20 MB (4 rounds), 60 MB and 75 MB. The excess is at most the uploads in flight, and the next write is rejected |
| Write, full and ranged read, delete, list | Work, including a multipart file of 7 MB and deleting a missing key |

**Decision:** the limit rejects writes reliably enough, so ticket 05 stays as it is. Keep free disk above the limit for
uploads in flight.

Two bugs in ticket 03's code only showed against a real server; both are fixed and covered by a test:

- The S3 client refused every `http://` endpoint, because `with_client_options` replaced the `with_allow_http` setting.
- A full bucket was reported as "not found". Garage drops a rejected upload itself, so the client's own abort got a 404
  that replaced the quota error.

Also good to know:

- Unfinished multipart uploads don't count towards the limit. Ticket 13 removes them.
- Garage refuses to start if the configured key id exists with another secret.
- Never change the cluster layout: [issue 1590](https://git.deuxfleurs.fr/Deuxfleurs/garage/issues/1590).

## Manual test results

Dev stack from empty volumes, in a separate compose project with test credentials:

| Check | Result |
|---|---|
| `docker compose ... up -d` | all services healthy, `garage-setup` exited 0, `/api/ready` 200; a file stored over S3 reads back identical |
| `down`, then `up -d` | same file, key and limit |
| `up -d --force-recreate garage garage-setup` with a new `STORAGE_TOTAL_LIMIT_BYTES`, then `up -d backend` (as in `server-setup.sh`) | same file, new limit active; an empty value gives the 5 GB default |
| `docker stop app_garage` | `/api/ready` 503 in 0.4 s, `/api/health` 200; `/api/ready` 200 again after `docker start` |
| `docker pause app_garage` | `/api/ready` 503 in 2.0 s |
| `docker compose -f docker-compose.prod.yml config` | no published port for Garage |

Still to check on the production server:

```sh
df -h /var/lib/docker                                 # free space above STORAGE_TOTAL_LIMIT_BYTES
curl -m 5 http://<server ip>:3900                     # from another machine: must fail
```
