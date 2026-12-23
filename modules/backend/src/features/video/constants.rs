pub const VIDEO_MAX_BODY_SIZE: usize = 5 * 1024 * 1024;
pub const VIDEO_INSPECT_TIMEOUT: u32 = 20;
pub const VIDEO_PROCESS_TIMEOUT: u32 = 300;
// Max ffmpeg jobs running at once, extra jobs wait for a free slot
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
// Local name of an upload while it is inspected
pub const SOURCE_FILE_NAME: &str = "source.mp4";
pub const SOURCE_EXTENSION: &str = "mp4";
// Column limits of `jobs` and `job_logs`, in characters
pub const FILE_NAME_MAX_LEN: usize = 255;
pub const ERROR_MESSAGE_MAX_LEN: usize = 1024;
