CREATE TABLE IF NOT EXISTS jobs
(
    id               UUID PRIMARY KEY     DEFAULT gen_random_uuid(),
    user_id          UUID        NULL REFERENCES users (id) ON DELETE CASCADE,
    guest_session_id UUID        NULL,
    status           TEXT        NOT NULL DEFAULT 'inspecting',
    file_name        TEXT        NULL,
    options          JSONB       NULL,
    error            TEXT        NULL,
    attempts         INTEGER     NOT NULL DEFAULT 0,
    queued_at        timestamptz NULL,
    started_at       timestamptz NULL,
    finished_at      timestamptz NULL,
    created_at       timestamptz NOT NULL DEFAULT NOW(),
    updated_at       timestamptz NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_jobs_owner CHECK (num_nonnulls(user_id, guest_session_id) = 1),
    CONSTRAINT chk_jobs_status CHECK (
        status IN ('inspecting', 'ready', 'queued', 'processing', 'done', 'error', 'expired')
        ),
    CONSTRAINT chk_jobs_file_name_len CHECK (length(file_name) <= 255),
    CONSTRAINT chk_jobs_error CHECK (error IS NULL OR status = 'error'),
    CONSTRAINT chk_jobs_error_len CHECK (length(error) <= 1024),
    CONSTRAINT chk_jobs_attempts CHECK (attempts >= 0)
);

CREATE INDEX IF NOT EXISTS idx_jobs_user_id_created_at
    ON jobs (user_id, created_at DESC, id) WHERE user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_jobs_guest_session_id_created_at
    ON jobs (guest_session_id, created_at DESC, id) WHERE guest_session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_jobs_queued_at
    ON jobs (queued_at) WHERE status = 'queued';
