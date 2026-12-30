use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sysinfo::Networks;

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Debug, Default)]
pub struct InterfaceStats {
    pub interface: String,
    /// Total rx in MiB since this ambr session started.
    pub rx_mib_total: f64,
    /// Total tx in MiB since this ambr session started.
    pub tx_mib_total: f64,
    /// Total (rx + tx) in MiB since this ambr session started.
    pub total_mib_total: f64,
}

#[derive(Clone, Debug, Default)]
pub struct LiveSnapshot {
    /// Total rx/tx/total since this ambr session started (all interfaces), in MiB.
    pub session_total: (f64, f64, f64),
    /// Per-interface totals since this ambr session started, in MiB, sorted by total desc.
    pub by_interface: Vec<InterfaceStats>,
}

struct InterfaceWindow {
    last_rx: u64,
    last_tx: u64,
    have_baseline: bool,
    // Cumulative totals since this sampler started.
    total_rx: u64,
    total_tx: u64,
}

impl InterfaceWindow {
    fn new() -> Self {
        Self {
            last_rx: 0,
            last_tx: 0,
            have_baseline: false,
            total_rx: 0,
            total_tx: 0,
        }
    }

    fn push_delta(&mut self, rx: u64, tx: u64) {
        let (rx_delta, tx_delta) = if !self.have_baseline {
            self.have_baseline = true;
            self.last_rx = rx;
            self.last_tx = tx;
            return;
        } else {
            let rx_delta = rx.saturating_sub(self.last_rx);
            let tx_delta = tx.saturating_sub(self.last_tx);
            self.last_rx = rx;
            self.last_tx = tx;
            (rx_delta, tx_delta)
        };

        // Cumulative totals since sampler started.
        self.total_rx = self.total_rx.saturating_add(rx_delta);
        self.total_tx = self.total_tx.saturating_add(tx_delta);
    }
}

/// Shared live state type used by the TUI and background sampler.
pub type SharedLiveSnapshot = Arc<Mutex<LiveSnapshot>>;

/// Spawn a background task that samples network interfaces at the given interval
/// and maintains cumulative byte totals in memory.
/// This uses `sysinfo::Networks`, which in turn talks to platform-specific
/// networking APIs on Linux, macOS, and Windows.
pub fn spawn_live_sampler(interval: Duration) -> SharedLiveSnapshot {
    let shared: SharedLiveSnapshot = Arc::new(Mutex::new(LiveSnapshot::default()));
    let shared_for_task = Arc::clone(&shared);

    tokio::spawn(async move {
        let mut windows: HashMap<String, InterfaceWindow> = HashMap::new();

        loop {
            tokio::time::sleep(interval).await;

            let networks = Networks::new_with_refreshed_list();

            for (name, data) in &networks {
                let rx = data.total_received();
                let tx = data.total_transmitted();
                let entry = windows
                    .entry(name.to_string())
                    .or_insert_with(InterfaceWindow::new);
                entry.push_delta(rx, tx);
            }

            // Build snapshot
            let mut total_rx_session: u64 = 0;
            let mut total_tx_session: u64 = 0;
            let mut per_interface: Vec<InterfaceStats> = Vec::new();

            for (name, w) in &windows {
                if !w.have_baseline {
                    continue;
                }

                total_rx_session = total_rx_session.saturating_add(w.total_rx);
                total_tx_session = total_tx_session.saturating_add(w.total_tx);

                let rx_mib_total = w.total_rx as f64 / MIB;
                let tx_mib_total = w.total_tx as f64 / MIB;
                per_interface.push(InterfaceStats {
                    interface: name.clone(),
                    rx_mib_total,
                    tx_mib_total,
                    total_mib_total: rx_mib_total + tx_mib_total,
                });
            }

            per_interface.sort_by(|a, b| {
                b.total_mib_total
                    .partial_cmp(&a.total_mib_total)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            let rx_session_mib = total_rx_session as f64 / MIB;
            let tx_session_mib = total_tx_session as f64 / MIB;

            let snapshot = LiveSnapshot {
                session_total: (
                    rx_session_mib,
                    tx_session_mib,
                    rx_session_mib + tx_session_mib,
                ),
                by_interface: per_interface,
            };

            if let Ok(mut guard) = shared_for_task.lock() {
                *guard = snapshot;
            }
        }
    });

    shared
}
