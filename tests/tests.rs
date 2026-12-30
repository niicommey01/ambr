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
    for rows in [h.hours, h.days, h.weeks, h.months] {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].usage.rx, 3 * MIB);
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
    let hour = db::app_usage(&pool, NOW - HOUR).await.unwrap();
    assert_eq!(hour.len(), 1);
    assert_eq!(hour[0].name, "recent");
    let day = db::app_usage(&pool, NOW - 24 * HOUR).await.unwrap();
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
    let rows = db::app_usage(&pool, NOW).await.unwrap();
    let rows: Vec<_> = rows
        .iter()
        .map(|r| (r.name.as_str(), r.usage.rx / MIB))
        .collect();
    assert_eq!(rows, [("large", 5), ("small", 1)]);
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
        let all = db::app_usage(&pool, 0).await.unwrap();
        assert_eq!(all[0].usage.rx, 3 * 24 * 60 * MIB);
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
        assert_eq!(h.months[0].usage.rx, 2 * MIB); // without lo
        let curl = db::app_usage(&pool, NOW - HOUR).await.unwrap();
        assert_eq!(curl[0].usage.rx, 2 * MIB);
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
    assert_eq!(recorder.live_apps()["curl"], (MIB, 0));
    let rows = recorder.apps(1).await.unwrap().0;
    assert_eq!((rows.len(), rows[0].usage.rx), (1, MIB));

    pending.lock().unwrap().extend(process("curl", MIB));
    pool.close().await;
    assert!(recorder.flush().await.is_err());
    assert_eq!(pending.lock().unwrap()["curl"], (MIB, 0));
    assert_eq!(recorder.live_apps()["curl"], (2 * MIB, 0));
}

const DAY: i64 = 24 * HOUR;
const GB: u64 = 1_000_000_000;

async fn use_data(pool: &SqlitePool, time: i64, gb: u64) {
    db::save(
        pool,
        time,
        &[interface("eth0", true, gb * GB)],
        &process("a", gb * GB),
    )
    .await
    .unwrap();
}

fn budget(limit: &str, reset: &str, used: &str) -> Option<ambr::budget::Request> {
    Some(ambr::budget::Request::parse(limit, reset, used).unwrap())
}

#[tokio::test]
async fn budget_forecast() {
    use ambr::budget;
    let pool = test_pool().await;
    assert_eq!(budget::status(&pool, NOW).await.unwrap(), None);
    // NOW is 15 June. 20 GB in the last cycle, then 2 GB a day for five days.
    use_data(&pool, NOW - 20 * DAY, 20).await;
    for day in 1..=5 {
        use_data(&pool, NOW - day * DAY, 2).await;
    }
    budget::set(&pool, budget("20 GB", "10", ""), NOW)
        .await
        .unwrap();
    let s = budget::status(&pool, NOW).await.unwrap().unwrap();
    assert_eq!(
        (s.starts.to_string(), s.ends.to_string()),
        ("2026-06-10".into(), "2026-07-10".into())
    );
    assert_eq!(s.used, 10 * GB);
    assert_eq!(s.apps[0].usage.rx, 10 * GB);
    assert_eq!(s.per_day, Some(2 * GB));
    assert_eq!(s.runs_out.unwrap().to_string(), "2026-06-20");

    // Plenty left: no run-out date.
    budget::set(&pool, budget("500 GB", "10", ""), NOW)
        .await
        .unwrap();
    let s = budget::status(&pool, NOW).await.unwrap().unwrap();
    assert_eq!(s.runs_out, None);
    assert!(s.outlook().starts_with("On track"));

    budget::set(&pool, budget("5 GB", "10", ""), NOW)
        .await
        .unwrap();
    let s = budget::status(&pool, NOW).await.unwrap().unwrap();
    assert_eq!(
        (s.left(), s.outlook().as_str()),
        (0, "Over budget by 5.00 GB")
    );

    budget::set(&pool, None, NOW).await.unwrap();
    assert_eq!(budget::status(&pool, NOW).await.unwrap(), None);
}

#[tokio::test]
async fn budget_correction_lasts_one_cycle() {
    use ambr::budget;
    let pool = test_pool().await;
    use_data(&pool, NOW - HOUR, 1).await;
    // A phone on the same plan used 6 GB more.
    budget::set(&pool, budget("50", "30d", "7"), NOW)
        .await
        .unwrap();
    let used = |now| {
        let pool = pool.clone();
        async move { budget::status(&pool, now).await.unwrap().unwrap().used }
    };
    assert_eq!(used(NOW).await, 7 * GB);
    use_data(&pool, NOW + DAY, 2).await;
    assert_eq!(used(NOW + DAY).await, 9 * GB);
    // Raising the limit keeps the correction and the cycle.
    budget::set(&pool, budget("60", "30d", ""), NOW + 2 * DAY)
        .await
        .unwrap();
    let s = budget::status(&pool, NOW + 2 * DAY).await.unwrap().unwrap();
    assert_eq!(
        (s.used, s.starts.to_string()),
        (9 * GB, "2026-06-15".into())
    );
    use_data(&pool, NOW + 31 * DAY, 3).await;
    assert_eq!(used(NOW + 31 * DAY).await, 3 * GB);
}

#[tokio::test]
async fn invalid_budgets_are_refused() {
    use ambr::budget::{self, Request, Reset};
    let pool = test_pool().await;
    let good = budget("50", "14", "").unwrap();
    for bad in [
        Request {
            limit: 0,
            ..good.clone()
        },
        Request {
            limit: u64::MAX,
            ..good.clone()
        },
        Request {
            reset: Reset::EveryDays(0),
            ..good.clone()
        },
        Request {
            reset: Reset::EveryDays(u32::MAX),
            ..good.clone()
        },
        Request {
            reset: Reset::MonthDay(0),
            ..good.clone()
        },
        Request {
            used: Some(u64::MAX),
            ..good.clone()
        },
    ] {
        assert!(budget::set(&pool, Some(bad), NOW).await.is_err());
    }
    assert_eq!(budget::status(&pool, NOW).await.unwrap(), None);
}
