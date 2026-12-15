# 03. File storage abstraction

**Depends on:** –

## Goal

Store and read files through one interface, without the rest of the code knowing about S3.

## Scope

- `FileStorage` trait in `src/core`: store from a local file, read as a stream, read a byte range, copy to a local file, delete, list with last-modified time, check availability
- Implementation on the `object_store` crate, with an S3 backend (custom endpoint) and an in-memory backend for tests
- Streaming in both directions; never hold a whole file in memory
- Storage errors: not found, storage full, unavailable, other. Map them to `ServerError`
- `StorageConfig` in `core/app_config.rs`: `BACKEND_STORAGE_ENDPOINT`, `BACKEND_STORAGE_REGION`, `BACKEND_STORAGE_BUCKET`, `BACKEND_STORAGE_ACCESS_KEY_ID`, `BACKEND_STORAGE_SECRET_ACCESS_KEY`
- Wire it into `AppState` as a shared trait object, with the in-memory version in the test setup

## Acceptance criteria

- [ ] A stored file reads back byte for byte, in full and by range
- [ ] Reading a missing key returns the not-found error
- [ ] Deleting a missing key succeeds
- [ ] A failed upload leaves no readable object
- [ ] Credentials never appear in logs or error messages, including `Debug` output of the config

## Tests

- Trait behaviour against the in-memory backend, using a file from `tests/fixtures/media/`
- The test suite needs no running Garage
