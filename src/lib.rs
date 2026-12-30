pub mod budget;
pub mod date;
pub mod db;
pub mod format;
pub mod interfaces;
pub mod live;
pub mod processes;
pub mod recorder;

use std::path::PathBuf;

/// Where the system-wide daemon, or ambr run as root, keeps its database.
#[cfg(target_os = "macos")]
pub const SYSTEM_DATA_DIR: &str = "/Library/Application Support/ambr";
#[cfg(not(target_os = "macos"))]
pub const SYSTEM_DATA_DIR: &str = "/var/lib/ambr";

pub fn default_db_path() -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let dir = if is_root() {
        PathBuf::from(SYSTEM_DATA_DIR)
    } else {
        dirs::data_local_dir()
            .or_else(dirs::home_dir)
            .map(|p| p.join("ambr"))
            .ok_or("could not resolve user data directory")?
    };
    create_private_dir(&dir)?;
    Ok(dir.join("ambr.db"))
}

/// Create `dir` if it is missing, readable only by its owner: usage history is private.
pub fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

pub fn is_root() -> bool {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

#[cfg(unix)]
pub mod daemon;

#[cfg(target_os = "linux")]
pub mod service;

#[cfg(all(target_os = "linux", feature = "ebpf"))]
pub mod ebpf;
