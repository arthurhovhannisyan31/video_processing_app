use std::time::Duration;

/// Page size of the job list when the client sends none
pub const JOBS_DEFAULT_LIMIT: i64 = 20;
pub const JOBS_MAX_LIMIT: i64 = 100;
// User jobs expire this many days after their last status change
pub const STORAGE_RETENTION_DAYS: u64 = 30;
pub const STORAGE_CLEANUP_INTERVAL_SEC: u64 = 3600;
// Jobs changed by one statement of the cleanup
pub const CLEANUP_BATCH_SIZE: i64 = 100;
// An upload, and the reservation it makes, takes far less than this
pub const ABANDONED_UPLOAD_AGE: Duration = Duration::from_secs(15 * 60);
// Objects are stored after their row, so a young one without a row is rather a deletion under way
pub const ORPHANED_OBJECT_AGE: Duration = Duration::from_secs(60 * 60);
