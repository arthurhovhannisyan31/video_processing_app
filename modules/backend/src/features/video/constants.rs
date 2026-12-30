use std::time::Duration;

pub const VIDEO_MAX_BODY_SIZE: usize = 5 * 1024 * 1024;
pub const VIDEO_INSPECT_TIMEOUT: u32 = 20;
pub const VIDEO_PROCESS_TIMEOUT: u32 = 300;
// Workers, each running one ffmpeg job at a time
pub const VIDEO_MAX_CONCURRENT_JOBS: usize = 8;
// # When quota exceeded replenish 1 more element each 60 seconds
pub const VIDEO_RATE_LIMIT_PERIOD: u64 = 60;
pub const VIDEO_RATE_LIMIT_SIZE: u32 = 100;
pub const VIDEO_MIN_PROGRESS_VALUE: f64 = 0.0;
pub const VIDEO_MAX_PROGRESS_VALUE: f64 = 1.0;
pub static FILE_EXTENSIONS_WHITE_LIST: &[&str] = &["mp4"];
pub const UPLOAD_WRITE_BUFFER_SIZE: usize = 1024 * 1024;
// Guest sessions and their files are kept for this many hours after the last use
pub const GUEST_RETENTION_HOURS: u64 = 24;
// Form field of `POST /video/inspect`
pub const UPLOAD_FIELD_NAME: &str = "video";
// Local name of an upload while it is inspected
pub const SOURCE_FILE_NAME: &str = "source.mp4";
pub const SOURCE_EXTENSION: &str = "mp4";
// Column limits of `jobs` and `job_logs`, in characters
pub const FILE_NAME_MAX_LEN: usize = 255;
pub const ERROR_MESSAGE_MAX_LEN: usize = 1024;
// A job is failed when a restart interrupts its last attempt
pub const JOB_MAX_ATTEMPTS: i32 = 3;
// Idle workers are woken for new jobs; polling is the fallback, also after a database error
pub const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(5);
pub const WS_MAX_CONNECTIONS_PER_OWNER: usize = 10;
// Updates waiting for one WebSocket. Progress may not use the reserved part, which is for statuses
pub const WS_CONNECTION_BUFFER_SIZE: usize = 64;
pub const WS_STATUS_RESERVED_SIZE: usize = 32;
// A client that hasn't answered a ping by the next one is gone
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
pub const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
