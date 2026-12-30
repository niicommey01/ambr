//! Database tests, using in-memory SQLite. Tests that depend on the local time zone are
//! in `time_zone.rs`.

use ambr::interfaces::InterfaceDelta;
use ambr::{db, processes::ByteCounts, recorder::Recorder};
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};

const MIB: u64 = 1024 * 1024;
const HOUR: i64 = 3600;
/// 2026-06-15 12:34:00 UTC
const NOW: i64 = 1_781_526_840;

async fn empty_pool() -> SqlitePool {
    // Each connection to :memory: would be a separate database.
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap()
}

async fn test_pool() -> SqlitePool {
    let pool = empty_pool().await;
    db::init(&pool).await.unwrap();
    pool
}

fn interface(name: &str, counted: bool, rx: u64) -> InterfaceDelta {
    InterfaceDelta {
        name: name.into(),
        counted,
        rx,
        tx: 0,
    }
}

fn process(name: &str, rx: u64) -> ByteCounts {
    [(name.to_string(), (rx, 0))].into()
}

async fn count(pool: &SqlitePool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn totals_leave_out_interfaces_that_do_not_count() {
    let pool = test_pool().await;
    let traffic = [
        interface("wlan0", true, 3 * MIB),
        interface("lo", false, 50 * MIB),
        interface("tun0", false, 3 * MIB),
    ];
    db::save(&pool, NOW, &traffic, &ByteCounts::new())
        .await
        .unwrap();
    let h = db::history(&pool, NOW).await.unwrap();
    for rows in [h.hourly, h.daily, h.weekly, h.monthly] {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total_mib, 3.0);
    }
}

#[tokio::test]
async fn windows_roll_with_the_clock() {
    let pool = test_pool().await;
    for (name, minutes_ago) in [("recent", 59), ("older", 61)] {
        db::save(&pool, NOW - minutes_ago * 60, &[], &process(name, MIB))
            .await
            .unwrap();
    }
    let hour = db::process_usage(&pool, NOW - HOUR).await.unwrap();
    assert_eq!(hour.len(), 1);
    assert_eq!(hour[0].name, "recent");
    let day = db::process_usage(&pool, NOW - 24 * HOUR).await.unwrap();
    assert_eq!(day.len(), 2);
}

#[tokio::test]
async fn same_minute_adds_up_and_highest_comes_first() {
    let pool = test_pool().await;
    for (name, mib) in [("small", 1), ("large", 2), ("large", 3)] {
        db::save(&pool, NOW, &[], &process(name, mib * MIB))
            .await
            .unwrap();
    }
    let rows = db::process_usage(&pool, NOW).await.unwrap();
    let rows: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.rx_mib)).collect();
    assert_eq!(rows, [("large", 5.0), ("small", 1.0)]);
}

#[tokio::test]
async fn compacting_keeps_totals_and_recent_detail() {
    let pool = test_pool().await;
    // One row a minute for three days.
    for minute in 0..3 * 24 * 60 {
        let time = NOW - minute * 60;
        db::save(
            &pool,
            time,
            &[interface("eth0", true, MIB)],
            &process("a", MIB),
        )
        .await
        .unwrap();
    }
    let before = db::history(&pool, NOW).await.unwrap();
    for _ in 0..2 {
        db::compact(&pool, NOW).await.unwrap();
        // 48 hours of minutes, up to an hour more to end on a whole hour, and 24 hours.
        for table in ["interface_usage", "process_usage"] {
            let rows = count(&pool, table).await;
            assert!((2880 + 23..=2880 + 60 + 25).contains(&rows), "{rows}");
        }
        assert_eq!(db::history(&pool, NOW).await.unwrap(), before);
        let all = db::process_usage(&pool, 0).await.unwrap();
        assert_eq!(all[0].rx_mib, 3.0 * 24.0 * 60.0);
    }
}

#[tokio::test]
async fn compacting_drops_process_history_after_a_year() {
    let pool = test_pool().await;
    for days_ago in [360, 370] {
        let time = NOW - days_ago * 24 * HOUR;
        db::save(
            &pool,
            time,
            &[interface("eth0", true, 1)],
            &process("a", MIB),
        )
        .await
        .unwrap();
    }
    db::compact(&pool, NOW).await.unwrap();
    assert_eq!(count(&pool, "process_usage").await, 1);
    assert_eq!(count(&pool, "interface_usage").await, 2);
}

const OLD_SCHEMA: &str = "
    CREATE TABLE traffic (id INTEGER PRIMARY KEY AUTOINCREMENT, interface TEXT NOT NULL,
        rx_bytes INTEGER NOT NULL, tx_bytes INTEGER NOT NULL,
        timestamp DATETIME DEFAULT CURRENT_TIMESTAMP);
    CREATE TABLE process_traffic (process_name TEXT NOT NULL, hour TEXT NOT NULL,
        rx_bytes INTEGER NOT NULL, tx_bytes INTEGER NOT NULL,
        PRIMARY KEY (process_name, hour));
    INSERT INTO traffic (interface, rx_bytes, tx_bytes, timestamp) VALUES
        ('wlan0', 1048576, 0, '2026-06-15 12:00:05'), ('wlan0', 1048576, 0, '2026-06-15 12:00:15'),
        ('wlan0', 0, 0, '2026-06-15 12:00:25'), ('lo', 999, 999, '2026-06-15 12:00:05');
    INSERT INTO process_traffic VALUES ('curl', '2026-06-15 12:00', 2097152, 0);";

#[tokio::test]
async fn old_databases_are_upgraded_once() {
    let pool = empty_pool().await;
    sqlx::raw_sql(OLD_SCHEMA).execute(&pool).await.unwrap();
    for _ in 0..2 {
        db::init(&pool).await.unwrap();
        assert_eq!(count(&pool, "interface_usage").await, 2);
        let h = db::history(&pool, NOW).await.unwrap();
        assert_eq!(h.monthly[0].total_mib, 2.0); // without lo
        let curl = db::process_usage(&pool, NOW - HOUR).await.unwrap();
        assert_eq!(curl[0].rx_mib, 2.0);
    }
    let old: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name = 'traffic'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old, 0);
}

#[tokio::test]
async fn upgrade_that_would_lose_data_changes_nothing() {
    let pool = empty_pool().await;
    sqlx::raw_sql(OLD_SCHEMA).execute(&pool).await.unwrap();
    // A row that cannot be placed in time.
    sqlx::raw_sql("INSERT INTO traffic (interface, rx_bytes, tx_bytes, timestamp) VALUES ('wlan0', 5, 5, 'junk')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(db::init(&pool).await.is_err());
    assert_eq!(count(&pool, "traffic").await, 5);
}

#[tokio::test]
async fn flush_saves_once_and_keeps_counts_on_failure() {
    let pool = test_pool().await;
    let pending = ambr::processes::PendingBytes::default();
    let recorder = Recorder::new(pool.clone(), pending.clone());

    pending.lock().unwrap().extend(process("curl", MIB));
    recorder.flush().await.unwrap();
    recorder.flush().await.unwrap();
    let rows = recorder.process_usage(1).await.unwrap();
    assert_eq!((rows.len(), rows[0].total_mib), (1, 1.0));

    pending.lock().unwrap().extend(process("curl", MIB));
    pool.close().await;
    assert!(recorder.flush().await.is_err());
    assert_eq!(pending.lock().unwrap()["curl"], (MIB, 0));
}
