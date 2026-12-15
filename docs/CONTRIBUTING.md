# Contributing

Rules for structuring code in this repository. Coding style, testing and database conventions are in the
`coding-standards` skill (`.claude/skills/coding-standards/`).

## Backend: one feature module per domain entity

Each domain entity gets its own feature module in `modules/backend/src/features/<entity>/`. A domain entity is a
concept with its own identity and lifecycle, usually a table with its own id, such as users, jobs or files.

- **Keep each entity's code in its own module.** The module holds the entity's model, repository and constants, and
  later its service, DTOs and routes. Don't put a second entity's types or repository in an existing module because
  the two are related.
- **Name the module after the entity**, in the plural: `jobs`, `files`. Register it in `src/features/mod.rs`.
- **Keep child records with their parent.** A record that only exists as part of another entity, and has no id or
  API of its own, stays in the parent's module. For example, job logs live in `jobs`.
- **Depend in one direction.** A module may import another module's ids and models, as `files` imports `JobId` from
  `jobs`. Two modules must not import each other.
- **Put shared building blocks in `src/core/`.** Code that several features use and no single entity owns goes there,
  for example `SessionId` (`core/session.rs`) and the `text_enum!` macro (`core/text_enum.rs`).
- **Split tests the same way.** Use one integration test file per feature, such as `tests/jobs_repository.rs` and
  `tests/files_repository.rs`. Put helpers that several files share in `tests/common/`.

| Module | Owns |
|---|---|
| `auth` | Users, password reset tokens, JWT middleware |
| `jobs` | Jobs, job logs, status transitions |
| `files` | Stored files and quota reservations |
| `video` | ffprobe and ffmpeg processing |
| `system` | Health and readiness |

When a new entity appears, add a module and a row to this table.
