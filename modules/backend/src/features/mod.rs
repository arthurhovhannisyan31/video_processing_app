pub mod auth;
// Reading files is used by the binary from ticket 08 (file preview and download) onwards
#[allow(dead_code)]
pub mod files;
// Deleting jobs is used by the binary from ticket 12 onwards
#[allow(dead_code)]
pub mod jobs;
pub mod system;
pub mod video;
