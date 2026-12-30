use std::collections::HashMap;
use std::sync::{Arc, Mutex};
#[cfg(any(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_os = "windows", not(feature = "npcap"))
))]
use std::time::Duration;

/// Name that traffic is recorded under when no owning process could be found.
pub const UNATTRIBUTED: &str = "(unattributed)";

/// Bytes by process name, as `(rx, tx)`.
pub type ByteCounts = HashMap<String, (u64, u64)>;

/// Bytes counted but not yet written to the database. Samplers add to this as they
/// count, and the process recorder drains it. It does not depend on a process still
/// being alive, so short-lived processes are recorded in full.
pub type PendingBytes = Arc<Mutex<ByteCounts>>;

/// Add `counts` to the running counts in `total`.
pub fn add_counts(total: &mut ByteCounts, counts: ByteCounts) {
    for (name, (rx, tx)) in counts {
        let entry = total.entry(name).or_default();
        entry.0 = entry.0.saturating_add(rx);
        entry.1 = entry.1.saturating_add(tx);
    }
}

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

/// No per-process sampler on this build: nothing is ever counted.
#[cfg(any(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_os = "windows", not(feature = "npcap"))
))]
pub fn spawn_process_sampler(_interval: Duration) -> PendingBytes {
    PendingBytes::default()
}
