pub mod db;
pub mod live;
pub mod process_recorder;
pub mod processes;
pub mod recorder;

use std::path::PathBuf;

pub fn default_db_path() -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let dir = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .map(|p| p.join("ambr"))
        .ok_or("could not resolve user data directory")?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("ambr.db"))
}

#[cfg(unix)]
pub mod daemon;

#[cfg(all(target_os = "linux", feature = "ebpf"))]
pub mod ebpf;
