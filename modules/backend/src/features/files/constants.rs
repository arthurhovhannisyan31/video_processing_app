pub const FILES_JOB_KIND_CONSTRAINT: &str = "uq_files_job_id_kind";
// Storage limits in bytes; reservations count towards them
pub const STORAGE_USER_LIMIT_BYTES: i64 = 100 * 1024 * 1024;
pub const STORAGE_GUEST_LIMIT_BYTES: i64 = 20 * 1024 * 1024;
// For all guests together
pub const STORAGE_GUEST_TOTAL_LIMIT_BYTES: i64 = 1024 * 1024 * 1024;
// Every object key starts with this segment
pub const OBJECTS_ROOT: &str = "jobs";
// Orphaned objects are looked up in the database in batches of this size
pub const ORPHAN_BATCH_SIZE: usize = 500;
