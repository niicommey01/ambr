use std::sync::{Arc, Mutex};
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
use std::time::Duration;

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Debug, Default)]
pub struct ProcessSnapshot {
    pub processes: Vec<ProcessUsage>,
}

#[derive(Clone, Debug)]
pub struct ProcessUsage {
    pub pid: i32,
    pub name: String,
    /// Raw received bytes since this sampler started (byte-exact, for persistence).
    pub rx_bytes: u64,
    /// Raw transmitted bytes since this sampler started (byte-exact, for persistence).
    pub tx_bytes: u64,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

pub type SharedProcessSnapshot = Arc<Mutex<ProcessSnapshot>>;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::spawn_process_sampler;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::spawn_process_sampler;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::spawn_process_sampler;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn spawn_process_sampler(_interval: Duration) -> SharedProcessSnapshot {
    Arc::new(Mutex::new(ProcessSnapshot::default()))
}
