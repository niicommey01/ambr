//! Background task that flushes per-process byte counts into hourly SQLite buckets.
//!
//! Samplers add every byte they count to [`ProcessSnapshot::pending`]. Every 60 seconds
//! (and on shutdown) the pending counts are moved into the current hour bucket.
//!
//! [`ProcessSnapshot::pending`]: crate::processes::ProcessSnapshot::pending

use crate::db;
use crate::processes::SharedProcessSnapshot;
use chrono::Utc;
use std::time::Duration;

const FLUSH_INTERVAL: Duration = Duration::from_secs(60);
const RETENTION_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn current_hour() -> String {
    Utc::now().format("%Y-%m-%d %H:00").to_string()
}

/// Write all pending counts to the database. If that fails they are put back, so the
/// next flush retries them.
pub async fn flush(
    pool: &sqlx::SqlitePool,
    snapshot: &SharedProcessSnapshot,
) -> Result<(), sqlx::Error> {
    let counts = match snapshot.lock() {
        Ok(mut guard) => std::mem::take(&mut guard.pending),
        Err(_) => return Ok(()),
    };
    if counts.is_empty() {
        return Ok(());
    }
    let result = db::save_process_deltas(pool, &current_hour(), &counts).await;
    if result.is_err() {
        if let Ok(mut guard) = snapshot.lock() {
            guard.add_pending(counts);
        }
    }
    result
}

pub async fn run_process_recorder(
    pool: sqlx::SqlitePool,
    snapshot: SharedProcessSnapshot,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut last_cleanup = std::time::Instant::now();

    loop {
        tokio::time::sleep(FLUSH_INTERVAL).await;

        if let Err(e) = flush(&pool, &snapshot).await {
            eprintln!("ambr process recorder: failed to save process counts: {e}");
        }

        if last_cleanup.elapsed() >= RETENTION_INTERVAL {
            if let Err(e) = db::prune_process_history(&pool).await {
                eprintln!("ambr process recorder: retention cleanup failed: {e}");
            }
            last_cleanup = std::time::Instant::now();
        }
    }
}
