use crate::db;
use std::collections::HashMap;
use std::time::Duration;
use sysinfo::Networks;

pub async fn run_recorder(
    pool: sqlx::SqlitePool,
    interval_secs: u64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut last: HashMap<String, (u64, u64)> = HashMap::new();
    let interval = Duration::from_secs(interval_secs);
    let mut networks = Networks::new_with_refreshed_list();

    loop {
        tokio::time::sleep(interval).await;
        networks.refresh(true);

        for (name, data) in &networks {
            let rx = data.total_received();
            let tx = data.total_transmitted();
            if let Some(&(prev_rx, prev_tx)) = last.get(name.as_str()) {
                let rx_delta = rx.saturating_sub(prev_rx) as i64;
                let tx_delta = tx.saturating_sub(prev_tx) as i64;

                // Idle interfaces would otherwise add a row of zeros every interval.
                if rx_delta > 0 || tx_delta > 0 {
                    if let Err(e) = db::save_delta(&pool, name, &rx_delta, &tx_delta).await {
                        eprintln!("ambr recorder: failed to save delta for {name}: {e}");
                    }
                }
            }
            last.insert(name.clone(), (rx, tx));
        }
    }
}
