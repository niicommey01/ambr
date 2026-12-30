//! Background task that flushes per-process byte deltas into hourly SQLite buckets.
//!
//! Reads the shared [`ProcessSnapshot`] (which holds "since start" cumulative totals)
//! every 60 seconds, computes per-PID deltas, sums them by process name, and upserts
//! them into the current hour bucket of `process_traffic`.

use crate::db;
use crate::processes::{ProcessUsage, SharedProcessSnapshot};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const FLUSH_INTERVAL: Duration = Duration::from_secs(60);
const RETENTION_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Compute per-name byte deltas from a cumulative snapshot.
///
/// `last_seen` tracks `pid -> (name, rx_bytes, tx_bytes)` of the previous flush.
/// A name change for a PID indicates PID reuse: no delta is computed and the new
/// process starts a fresh baseline. PIDs absent from `snapshot` are pruned from
/// `last_seen`.
fn compute_deltas(
    snapshot: &[ProcessUsage],
    last_seen: &mut HashMap<i32, (String, u64, u64)>,
) -> HashMap<String, (u64, u64)> {
    let mut name_deltas: HashMap<String, (u64, u64)> = HashMap::new();
    let mut present: HashSet<i32> = HashSet::with_capacity(snapshot.len());

    for p in snapshot {
        present.insert(p.pid);

        let (rx_delta, tx_delta) = match last_seen.get(&p.pid) {
            Some((old_name, old_rx, old_tx)) if old_name == &p.name => (
                p.rx_bytes.saturating_sub(*old_rx),
                p.tx_bytes.saturating_sub(*old_tx),
            ),
            _ => (0, 0),
        };

        if rx_delta > 0 || tx_delta > 0 {
            let entry = name_deltas.entry(p.name.clone()).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(rx_delta);
            entry.1 = entry.1.saturating_add(tx_delta);
        }

        last_seen.insert(p.pid, (p.name.clone(), p.rx_bytes, p.tx_bytes));
    }

    // Prune PIDs that disappeared from the snapshot (processes that died).
    last_seen.retain(|pid, _| present.contains(pid));

    name_deltas
}

fn current_hour() -> String {
    Utc::now().format("%Y-%m-%d %H:00").to_string()
}

pub async fn run_process_recorder(
    pool: sqlx::SqlitePool,
    snapshot: SharedProcessSnapshot,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut last_seen: HashMap<i32, (String, u64, u64)> = HashMap::new();
    let mut last_cleanup = std::time::Instant::now();

    loop {
        tokio::time::sleep(FLUSH_INTERVAL).await;

        let name_deltas = {
            let guard = match snapshot.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            compute_deltas(&guard.processes, &mut last_seen)
        };

        let hour = current_hour();
        for (name, (rx, tx)) in &name_deltas {
            if let Err(e) = db::save_process_delta(&pool, name, &hour, *rx as i64, *tx as i64).await
            {
                eprintln!("ambr process recorder: failed to save delta for {name}: {e}");
            }
        }

        if last_cleanup.elapsed() >= RETENTION_INTERVAL {
            if let Err(e) = db::prune_process_history(&pool).await {
                eprintln!("ambr process recorder: retention cleanup failed: {e}");
            }
            last_cleanup = std::time::Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(pid: i32, name: &str, rx: u64, tx: u64) -> ProcessUsage {
        let mib = 1024.0 * 1024.0;
        ProcessUsage {
            pid,
            name: name.to_string(),
            rx_bytes: rx,
            tx_bytes: tx,
            rx_mib: rx as f64 / mib,
            tx_mib: tx as f64 / mib,
            total_mib: (rx + tx) as f64 / mib,
        }
    }

    #[test]
    fn test_deltas_accumulate() {
        let mut last_seen = HashMap::new();
        let snap = vec![usage(1, "a", 100, 50)];
        let d = compute_deltas(&snap, &mut last_seen);
        // First observation establishes baseline; no delta yet.
        assert!(d.is_empty());

        let snap = vec![usage(1, "a", 300, 80)];
        let d = compute_deltas(&snap, &mut last_seen);
        assert_eq!(d.get("a"), Some(&(200, 30)));
    }

    #[test]
    fn test_pid_reuse_resets_baseline() {
        let mut last_seen = HashMap::new();
        // Process "a" accumulates, then PID 1 is reused by "b".
        compute_deltas(&[usage(1, "a", 1000, 0)], &mut last_seen);
        let snap = vec![usage(1, "b", 10, 0)];
        let d = compute_deltas(&snap, &mut last_seen);
        // Name changed: no delta from the old process's 1000 bytes.
        assert!(d.is_empty());
        assert_eq!(last_seen[&1], ("b".to_string(), 10, 0));

        // Subsequent growth is counted from the new baseline.
        let snap = vec![usage(1, "b", 30, 0)];
        let d = compute_deltas(&snap, &mut last_seen);
        assert_eq!(d.get("b"), Some(&(20, 0)));
    }

    #[test]
    fn test_dead_pid_pruned() {
        let mut last_seen = HashMap::new();
        compute_deltas(&[usage(1, "a", 100, 0)], &mut last_seen);
        compute_deltas(
            &[usage(1, "a", 200, 0), usage(2, "b", 50, 0)],
            &mut last_seen,
        );
        assert!(last_seen.contains_key(&1));
        assert!(last_seen.contains_key(&2));
        // PID 1 disappears.
        compute_deltas(&[usage(2, "b", 70, 0)], &mut last_seen);
        assert!(!last_seen.contains_key(&1));
        assert!(last_seen.contains_key(&2));
    }
}
