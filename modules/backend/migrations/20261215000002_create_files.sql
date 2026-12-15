CREATE TABLE IF NOT EXISTS files
(
    id               UUID PRIMARY KEY     DEFAULT gen_random_uuid(),
    user_id          UUID        NULL REFERENCES users (id) ON DELETE CASCADE,
    guest_session_id UUID        NULL,
    job_id           UUID        NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    kind             TEXT        NOT NULL,
    name             TEXT        NOT NULL,
    size_bytes       BIGINT      NOT NULL,
    mime_type        TEXT        NOT NULL,
    meta             JSONB       NOT NULL DEFAULT '{}',
    path             TEXT        NOT NULL UNIQUE,
    stored_at        timestamptz NULL,
    deleted_at       timestamptz NULL,
    created_at       timestamptz NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_files_job_id_kind UNIQUE (job_id, kind),
    CONSTRAINT chk_files_owner CHECK (num_nonnulls(user_id, guest_session_id) = 1),
    CONSTRAINT chk_files_kind CHECK (kind IN ('source', 'output')),
    CONSTRAINT chk_files_name_len CHECK (length(name) <= 255),
    CONSTRAINT chk_files_mime_type_len CHECK (length(mime_type) <= 255),
    CONSTRAINT chk_files_path_len CHECK (length(path) <= 1024),
    CONSTRAINT chk_files_size_bytes CHECK (size_bytes >= 0)
);

-- Quota sums: all files of an owner that aren't deleted, reservations included
CREATE INDEX IF NOT EXISTS idx_files_user_id
    ON files (user_id) WHERE user_id IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_files_guest_session_id
    ON files (guest_session_id) WHERE guest_session_id IS NOT NULL AND deleted_at IS NULL;
