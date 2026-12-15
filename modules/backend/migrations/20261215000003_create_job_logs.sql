CREATE TABLE IF NOT EXISTS job_logs
(
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id     UUID        NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    type       TEXT        NOT NULL,
    progress   TEXT        NOT NULL,
    details    TEXT        NULL,
    created_at timestamptz NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_job_logs_type CHECK (type IN ('inspection', 'upload', 'processing')),
    CONSTRAINT chk_job_logs_progress CHECK (progress IN ('start', 'error', 'finish')),
    CONSTRAINT chk_job_logs_details_len CHECK (length(details) <= 1024)
);

CREATE INDEX IF NOT EXISTS idx_job_logs_job_id ON job_logs (job_id, id);
