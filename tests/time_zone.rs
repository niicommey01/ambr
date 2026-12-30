//! History is shown in local time. This is a separate test program with a single test
//! because the time zone applies to the whole process.

#![cfg(unix)]

use ambr::{db, interfaces::InterfaceDelta, processes::ByteCounts};
use sqlx::sqlite::SqlitePoolOptions;

#[test]
fn history_follows_local_time() {
    // UTC+5:30: its hours and days do not start on a UTC hour. Written out because the
    // test machine may have no time zone database.
    // SAFETY: no other threads exist yet.
    unsafe { std::env::set_var("TZ", "IST-5:30") };
    tokio::runtime::Runtime::new().unwrap().block_on(check());
}

async fn check() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::init(&pool).await.unwrap();

    // Midnight on 1 June 2026 in India is 18:30 UTC on 31 May.
    let midnight = 1_780_252_200;
    for time in [midnight - 60, midnight, midnight + 59 * 60] {
        let traffic = InterfaceDelta {
            name: "eth0".into(),
            counted: true,
            rx: 1024 * 1024,
            tx: 0,
        };
        db::save(&pool, time, &[traffic], &ByteCounts::new())
            .await
            .unwrap();
    }

    // The result must be the same before and after minutes are merged into hours.
    for _ in 0..2 {
        let h = db::history(&pool, midnight + 3600).await.unwrap();
        let rows = |rows: Vec<db::PeriodUsage>| -> Vec<(String, u64)> {
            rows.into_iter()
                .map(|r| (r.start, r.usage.rx >> 20))
                .collect()
        };
        assert_eq!(
            rows(h.hours),
            [
                ("2026-06-01 00:00".into(), 2),
                ("2026-05-31 23:00".into(), 1)
            ]
        );
        assert_eq!(
            rows(h.days),
            [("2026-06-01".into(), 2), ("2026-05-31".into(), 1)]
        );
        assert_eq!(
            rows(h.months),
            [("2026-06-01".into(), 2), ("2026-05-01".into(), 1)]
        );
        // 1 June 2026 is a Monday.
        assert_eq!(
            rows(h.weeks),
            [("2026-06-01".into(), 2), ("2026-05-25".into(), 1)]
        );
        let june = ambr::date::Date::parse("2026-06-01").unwrap();
        assert_eq!(db::local_midnight(&pool, june).await.unwrap(), midnight);
        db::compact(&pool, midnight + 10 * 24 * 3600).await.unwrap();
    }
    let buckets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM interface_usage")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(buckets, 2);
}
