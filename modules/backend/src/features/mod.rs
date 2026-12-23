pub mod auth;
// Reading files is used by the binary from ticket 08 (file preview and download) onwards
#[allow(dead_code)]
pub mod files;
// Reading and deleting jobs is used by the binary from ticket 07 (list, details and logs) onwards
#[allow(dead_code)]
pub mod jobs;
pub mod system;
pub mod video;
