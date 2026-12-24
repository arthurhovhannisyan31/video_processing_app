-- Jobs of two users and two guests. Needs `create_user` and `create_second_user`.
--
-- The last two digits of an id give the job's place in its owner's history, oldest first. Jobs 07
-- and 08 of the first user have the same `created_at`.
INSERT INTO jobs (id, user_id, status, file_name, options, error, queued_at, started_at, finished_at,
                  created_at, updated_at)
SELECT job.id::uuid, users.id, job.status, job.file_name, job.options::jsonb, job.error,
       job.queued_at::timestamptz, job.started_at::timestamptz, job.finished_at::timestamptz,
       job.created_at::timestamptz, job.created_at::timestamptz + INTERVAL '10 minutes'
FROM (VALUES
          ('test@test.com', 'a0000000-0000-4000-8000-000000000001', 'inspecting', 'one.mp4', NULL, NULL,
           NULL, NULL, NULL, '2026-01-01 01:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000002', 'ready', 'two.mp4', NULL, NULL,
           NULL, NULL, NULL, '2026-01-01 02:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000003', 'queued', 'three.mp4',
           '{"codec": "libx264"}', NULL,
           '2026-01-01 03:01Z', NULL, NULL, '2026-01-01 03:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000004', 'processing', 'four.mp4',
           '{"codec": "libx264"}', NULL,
           '2026-01-01 04:01Z', '2026-01-01 04:02Z', NULL, '2026-01-01 04:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000005', 'done', 'five.mp4',
           '{"codec": "libx264"}', NULL,
           '2026-01-01 05:01Z', '2026-01-01 05:02Z', '2026-01-01 05:03Z', '2026-01-01 05:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000006', 'error', NULL, NULL, 'Broken file',
           NULL, NULL, NULL, '2026-01-01 06:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000007', 'expired', 'seven.mp4', NULL, NULL,
           NULL, NULL, NULL, '2026-01-01 07:00Z'),
          ('test@test.com', 'a0000000-0000-4000-8000-000000000008', 'ready', 'eight.mp4', NULL, NULL,
           NULL, NULL, NULL, '2026-01-01 07:00Z'),
          ('second@test.com', 'b0000000-0000-4000-8000-000000000001', 'ready', 'second.mp4', NULL, NULL,
           NULL, NULL, NULL, '2026-01-01 01:00Z')) AS job (email, id, status, file_name, options, error,
                                                          queued_at, started_at, finished_at, created_at)
         JOIN users ON users.email = job.email;

INSERT INTO jobs (id, guest_session_id, status, file_name, error, created_at, updated_at)
VALUES ('c0000000-0000-4000-8000-000000000001', 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', 'ready', 'guest.mp4',
        NULL, '2026-01-01 01:00Z', '2026-01-01 01:10Z'),
       ('c0000000-0000-4000-8000-000000000002', 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', 'error', NULL,
        'Broken file', '2026-01-01 02:00Z', '2026-01-01 02:10Z'),
       ('d0000000-0000-4000-8000-000000000001', 'dddddddd-dddd-4ddd-8ddd-dddddddddddd', 'done', 'other.mp4',
        NULL, '2026-01-01 01:00Z', '2026-01-01 01:10Z');

-- A source for every job that has got a file: only reserved while inspecting, deleted once expired
INSERT INTO files (user_id, guest_session_id, job_id, kind, name, size_bytes, mime_type, meta, path,
                   stored_at, deleted_at)
SELECT user_id, guest_session_id, id, 'source', file_name, 1000, 'video/mp4',
       '{"duration_seconds": 1.5, "file_size_bytes": 1000,
         "video_streams": [{"id": "0x1", "bit_rate": 1000, "codec": "h264", "fps": 30.0, "height": 720, "width": 1280}],
         "audio_streams": []}',
       'jobs/' || id || '/source.mp4',
       CASE WHEN status <> 'inspecting' THEN created_at END,
       CASE WHEN status = 'expired' THEN updated_at END
FROM jobs
WHERE file_name IS NOT NULL;

-- A known id for tests that queue the first user's ready job
UPDATE files
SET id = 'f0000000-0000-4000-8000-000000000002'
WHERE job_id = 'a0000000-0000-4000-8000-000000000002';

-- Metadata that can't be read must not break the job
INSERT INTO files (user_id, guest_session_id, job_id, kind, name, size_bytes, mime_type, meta, path, stored_at)
SELECT user_id, guest_session_id, id, 'output', 'output.webm', 500, 'video/webm', '{}',
       'jobs/' || id || '/output.webm', updated_at
FROM jobs
WHERE status = 'done';

INSERT INTO job_logs (job_id, type, progress)
SELECT id, 'inspection', 'start' FROM jobs;
INSERT INTO job_logs (job_id, type, progress, details)
SELECT id, 'inspection', 'error', error FROM jobs WHERE status = 'error';
INSERT INTO job_logs (job_id, type, progress)
SELECT id, 'inspection', 'finish' FROM jobs WHERE status NOT IN ('inspecting', 'error');
