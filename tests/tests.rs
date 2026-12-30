//! Integration tests for ambr (db layer with in-memory SQLite).

use ambr::db;
use sqlx::SqlitePool;

const MIB: f64 = 1024.0 * 1024.0;

async fn test_pool() -> SqlitePool {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    db::init_db(&pool).await.unwrap();
    pool
}

#[tokio::test]
async fn test_init_db() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &1000, &2000).await.unwrap();
    let (rx, tx, total) = db::recent_totals(&pool, 60).await.unwrap();
    assert!(rx > 0.0 && tx > 0.0 && total > 0.0);
}

#[tokio::test]
async fn test_save_delta_and_recent_totals() {
    let pool = test_pool().await;
    db::save_delta(&pool, "lo", &1024, &2048).await.unwrap();
    db::save_delta(&pool, "lo", &512, &256).await.unwrap();

    let (rx, tx, total) = db::recent_totals(&pool, 60).await.unwrap();
    let expected_rx = (1024 + 512) as f64 / MIB;
    let expected_tx = (2048 + 256) as f64 / MIB;
    assert!((rx - expected_rx).abs() < 1e-6);
    assert!((tx - expected_tx).abs() < 1e-6);
    assert!((total - (expected_rx + expected_tx)).abs() < 1e-6);
}

#[tokio::test]
async fn test_recent_by_interface() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &1000, &500).await.unwrap();
    db::save_delta(&pool, "wlan0", &2000, &1000).await.unwrap();

    let rows = db::recent_by_interface(&pool, 60).await.unwrap();
    assert_eq!(rows.len(), 2);
    let names: Vec<_> = rows.iter().map(|r| r.interface.as_str()).collect();
    assert!(names.contains(&"eth0"));
    assert!(names.contains(&"wlan0"));
    assert_eq!(rows[0].interface, "wlan0");
    assert_eq!(rows[1].interface, "eth0");
}

#[tokio::test]
async fn test_usage_by_day() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &100_000, &50_000)
        .await
        .unwrap();
    let rows = db::usage_by_day(&pool, 10).await.unwrap();
    assert!(!rows.is_empty());
    assert!((rows[0].total_mib - (rows[0].rx_mib + rows[0].tx_mib)).abs() < 1e-6);
}

#[tokio::test]
async fn test_usage_by_hour() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &2000, &1000).await.unwrap();
    let rows = db::usage_by_hour(&pool, 24).await.unwrap();
    assert!(!rows.is_empty());
}

#[tokio::test]
async fn test_usage_by_month() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &5000, &3000).await.unwrap();
    let rows = db::usage_by_month(&pool, 12).await.unwrap();
    assert!(!rows.is_empty());
}

#[tokio::test]
async fn test_usage_by_week() {
    let pool = test_pool().await;
    db::save_delta(&pool, "eth0", &4000, &2000).await.unwrap();
    let rows = db::usage_by_week(&pool, 8).await.unwrap();
    assert!(!rows.is_empty());
}

// ---- Per-process history ----

async fn current_hour(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT strftime('%Y-%m-%d %H:00', 'now')")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn test_process_traffic_upsert() {
    let pool = test_pool().await;
    let hour = current_hour(&pool).await;

    db::save_process_delta(&pool, "firefox", &hour, 1024, 2048)
        .await
        .unwrap();
    db::save_process_delta(&pool, "firefox", &hour, 512, 256)
        .await
        .unwrap();

    let rows = db::process_usage_since(&pool, "-1 hours").await.unwrap();
    let row = rows.iter().find(|r| r.name == "firefox").unwrap();
    let expected_rx = (1024 + 512) as f64 / MIB;
    let expected_tx = (2048 + 256) as f64 / MIB;
    assert!((row.rx_mib - expected_rx).abs() < 1e-6);
    assert!((row.tx_mib - expected_tx).abs() < 1e-6);
    assert!((row.total_mib - (expected_rx + expected_tx)).abs() < 1e-6);
}

#[tokio::test]
async fn test_process_usage_since_order() {
    let pool = test_pool().await;
    let hour = current_hour(&pool).await;

    db::save_process_delta(&pool, "small", &hour, 1000, 0)
        .await
        .unwrap();
    db::save_process_delta(&pool, "large", &hour, 9000, 0)
        .await
        .unwrap();
    db::save_process_delta(&pool, "medium", &hour, 4000, 0)
        .await
        .unwrap();

    let rows = db::process_usage_since(&pool, "-1 hours").await.unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["large", "medium", "small"]);
}

#[tokio::test]
async fn test_prune_process_history() {
    let pool = test_pool().await;
    let hour = current_hour(&pool).await;
    let old_hour: String =
        sqlx::query_scalar("SELECT strftime('%Y-%m-%d %H:00', 'now', '-13 months')")
            .fetch_one(&pool)
            .await
            .unwrap();

    db::save_process_delta(&pool, "recent", &hour, 100, 100)
        .await
        .unwrap();
    db::save_process_delta(&pool, "old", &old_hour, 100, 100)
        .await
        .unwrap();

    db::prune_process_history(&pool).await.unwrap();

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM process_traffic")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn test_flush_saves_pending_once_and_keeps_it_on_failure() {
    use ambr::{process_recorder::flush, processes::ProcessSnapshot};
    use std::sync::{Arc, Mutex};

    let pool = test_pool().await;
    let state = Arc::new(Mutex::new(ProcessSnapshot::default()));
    // The process is not in `processes`: it has already exited.
    let counts = [("curl".to_string(), (4096, 1024))];
    state.lock().unwrap().add_pending(counts.clone().into());
    flush(&pool, &state).await.unwrap();
    flush(&pool, &state).await.unwrap();
    let rows = db::process_usage_since(&pool, "-1 hours").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!((rows[0].total_mib - 5120.0 / MIB).abs() < 1e-9);

    state.lock().unwrap().add_pending(counts.into());
    pool.close().await;
    assert!(flush(&pool, &state).await.is_err());
    assert_eq!(state.lock().unwrap().pending["curl"], (4096, 1024));
}
