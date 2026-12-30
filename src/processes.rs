use std::collections::HashMap;
use std::sync::{Arc, Mutex};
#[cfg(any(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_os = "windows", not(feature = "npcap"))
))]
use std::time::Duration;

#[cfg(any(unix, feature = "npcap"))]
const MIB: f64 = 1024.0 * 1024.0;

/// Name that traffic is recorded under when no owning process could be found.
pub const UNATTRIBUTED: &str = "(unattributed)";

/// Bytes by process name, as `(rx, tx)`.
pub type ByteCounts = HashMap<String, (u64, u64)>;

#[derive(Clone, Debug, Default)]
pub struct ProcessSnapshot {
    /// Processes seen since the sampler started, for display.
    pub processes: Vec<ProcessUsage>,
    /// Bytes counted but not yet written to the database. Samplers add to this as
    /// they count, and the process recorder drains it. Because it does not depend on
    /// a process still being alive, short-lived processes are recorded in full.
    pub pending: ByteCounts,
}

impl ProcessSnapshot {
    pub fn add_pending(&mut self, counts: ByteCounts) {
        for (name, (rx, tx)) in counts {
            let entry = self.pending.entry(name).or_default();
            entry.0 = entry.0.saturating_add(rx);
            entry.1 = entry.1.saturating_add(tx);
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessUsage {
    pub pid: i32,
    pub name: String,
    /// Raw received bytes since this sampler started.
    pub rx_bytes: u64,
    /// Raw transmitted bytes since this sampler started.
    pub tx_bytes: u64,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

pub type SharedProcessSnapshot = Arc<Mutex<ProcessSnapshot>>;

#[cfg(any(unix, feature = "npcap"))]
mod capture;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::spawn_process_sampler;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::spawn_process_sampler;

#[cfg(all(target_os = "windows", feature = "npcap"))]
mod windows;
#[cfg(all(target_os = "windows", feature = "npcap"))]
pub use windows::spawn_process_sampler;

/// No per-process sampler on this build: the snapshot stays empty.
#[cfg(any(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_os = "windows", not(feature = "npcap"))
))]
pub fn spawn_process_sampler(_interval: Duration) -> SharedProcessSnapshot {
    Arc::new(Mutex::new(ProcessSnapshot::default()))
}
