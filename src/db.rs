use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions},
    FromRow,
};
use std::path::Path;

/// Open the database at `path`, creating it if needed.
pub async fn open(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    // Each connection costs a thread and a page cache, and one is enough here.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await?;
    init_db(&pool).await?;
    Ok(pool)
}

pub async fn init_db(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("PRAGMA journal_mode = WAL")
        .execute(pool)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS traffic (
            id INTEGER PRIMARY KEY AUTOINCREMENT, 
            interface TEXT NOT NULL, 
            rx_bytes INTEGER NOT NULL,
            tx_bytes INTEGER NOT NULL,
            timestamp DATETIME DEFAULT CURRENT_TIMESTAMP
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS process_traffic (
            process_name TEXT NOT NULL,
            hour TEXT NOT NULL,
            rx_bytes INTEGER NOT NULL,
            tx_bytes INTEGER NOT NULL,
            PRIMARY KEY (process_name, hour)
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_process_traffic_hour ON process_traffic(hour)")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn save_delta(
    pool: &SqlitePool,
    interface: &str,
    rx_delta: &i64,
    tx_delta: &i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO traffic (interface, rx_bytes, tx_bytes) VALUES (?, ?, ?)")
        .bind(interface)
        .bind(rx_delta)
        .bind(tx_delta)
        .execute(pool)
        .await?;

    Ok(())
}

#[derive(FromRow)]
struct AggRow {
    period: String,
    rx: i64,
    tx: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeriodRow {
    pub period: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

const MIB: f64 = 1024.0 * 1024.0;

fn agg_to_period(r: AggRow) -> PeriodRow {
    let rx_mib = r.rx as f64 / MIB;
    let tx_mib: f64 = r.tx as f64 / MIB;
    PeriodRow {
        period: r.period,
        rx_mib,
        tx_mib,
        total_mib: rx_mib + tx_mib,
    }
}

pub async fn usage_by_hour(pool: &SqlitePool, limit: u32) -> Result<Vec<PeriodRow>, sqlx::Error> {
    let rows = sqlx::query_as(
        r#"
        SELECT
            strftime('%Y-%m-%d %H:00', timestamp) AS period,
            SUM(rx_bytes) AS rx,
            SUM(tx_bytes) AS tx
        FROM traffic
        WHERE timestamp >= datetime('now', '-7 days')
        GROUP BY period
        ORDER BY period DESC
        LIMIT ?
        "#,
    )
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;

    let out = rows.into_iter().map(agg_to_period).collect();

    Ok(out)
}

pub async fn usage_by_day(pool: &SqlitePool, limit: u32) -> Result<Vec<PeriodRow>, sqlx::Error> {
    let rows = sqlx::query_as(
        r#"
        SELECT
            strftime('%Y-%m-%d', timestamp) AS period,
            SUM(rx_bytes) AS rx,
            SUM(tx_bytes) AS tx
        FROM traffic
        GROUP BY period
        ORDER BY period DESC
        LIMIT ?
        "#,
    )
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;

    let out = rows.into_iter().map(agg_to_period).collect();
    Ok(out)
}

pub async fn usage_by_week(pool: &SqlitePool, limit: u32) -> Result<Vec<PeriodRow>, sqlx::Error> {
    let rows = sqlx::query_as(
        r#"
        SELECT
            strftime('%Y-W%W', timestamp) AS period,
            SUM(rx_bytes) AS rx,
            SUM(tx_bytes) AS tx
        FROM traffic
        GROUP BY period
        ORDER by period DESC
        LIMIT ?
        "#,
    )
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;

    let out = rows.into_iter().map(agg_to_period).collect();
    Ok(out)
}

pub async fn usage_by_month(pool: &SqlitePool, limit: u32) -> Result<Vec<PeriodRow>, sqlx::Error> {
    let rows = sqlx::query_as(
        r#"
        SELECT
            strftime('%Y-%m', timestamp) AS period,
            SUM(rx_bytes) AS rx,
            SUM(tx_bytes) AS tx
        FROM traffic
        GROUP BY period
        ORDER BY period DESC
        LIMIT ?
        "#,
    )
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;

    let out = rows.into_iter().map(agg_to_period).collect();

    Ok(out)
}

/// Rows for all the history tabs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub hourly: Vec<PeriodRow>,
    pub daily: Vec<PeriodRow>,
    pub weekly: Vec<PeriodRow>,
    pub monthly: Vec<PeriodRow>,
}

pub async fn history(pool: &SqlitePool) -> Result<History, sqlx::Error> {
    Ok(History {
        hourly: usage_by_hour(pool, 24).await?,
        daily: usage_by_day(pool, 31).await?,
        weekly: usage_by_week(pool, 12).await?,
        monthly: usage_by_month(pool, 12).await?,
    })
}

// ---- Live tab: recent usage (totals and per-interface) ----

/// Total rx/tx in MiB for the last `since_minutes` minutes.
pub async fn recent_totals(
    pool: &SqlitePool,
    since_minutes: u32,
) -> Result<(f64, f64, f64), sqlx::Error> {
    let row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        r#"
        SELECT SUM(rx_bytes), SUM(tx_bytes)
        FROM traffic
        WHERE timestamp >= datetime('now', ?)
        "#,
    )
    .bind(format!("-{} minutes", since_minutes))
    .fetch_one(pool)
    .await?;

    let rx = row.0.unwrap_or(0) as f64 / MIB;
    let tx = row.1.unwrap_or(0) as f64 / MIB;
    Ok((rx, tx, rx + tx))
}

#[derive(Debug, Clone)]
pub struct LiveInterfaceRow {
    pub interface: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

#[derive(FromRow)]
struct LiveAggRow {
    interface: String,
    rx: i64,
    tx: i64,
}

/// Per-interface usage in MiB for the last `since_minutes` minutes.
pub async fn recent_by_interface(
    pool: &SqlitePool,
    since_minutes: u32,
) -> Result<Vec<LiveInterfaceRow>, sqlx::Error> {
    let rows: Vec<LiveAggRow> = sqlx::query_as(
        r#"
        SELECT interface, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
        FROM traffic
        WHERE timestamp >= datetime('now', ?)
        GROUP BY interface
        ORDER BY (rx + tx) DESC
        "#,
    )
    .bind(format!("-{} minutes", since_minutes))
    .fetch_all(pool)
    .await?;

    let out = rows
        .into_iter()
        .map(|r| {
            let rx_mib = r.rx as f64 / MIB;
            let tx_mib = r.tx as f64 / MIB;
            LiveInterfaceRow {
                interface: r.interface,
                rx_mib,
                tx_mib,
                total_mib: rx_mib + tx_mib,
            }
        })
        .collect();
    Ok(out)
}

// ---- Per-process history ----

/// Accumulate a per-process byte delta into the current hour bucket (upsert).
pub async fn save_process_delta(
    db: impl sqlx::SqliteExecutor<'_>,
    name: &str,
    hour: &str,
    rx_delta: i64,
    tx_delta: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO process_traffic (process_name, hour, rx_bytes, tx_bytes) VALUES (?, ?, ?, ?)
         ON CONFLICT (process_name, hour) DO UPDATE SET
             rx_bytes = rx_bytes + excluded.rx_bytes,
             tx_bytes = tx_bytes + excluded.tx_bytes",
    )
    .bind(name)
    .bind(hour)
    .bind(rx_delta)
    .bind(tx_delta)
    .execute(db)
    .await?;
    Ok(())
}

/// Write a batch of per-process byte counts into one hour bucket, all or nothing.
pub async fn save_process_deltas(
    pool: &SqlitePool,
    hour: &str,
    counts: &crate::processes::ByteCounts,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for (name, (rx_bytes, tx_bytes)) in counts {
        save_process_delta(&mut *tx, name, hour, *rx_bytes as i64, *tx_bytes as i64).await?;
    }
    tx.commit().await
}

/// Remove process history older than 12 months.
pub async fn prune_process_history(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM process_traffic WHERE hour < datetime('now', '-12 months')")
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessPeriodRow {
    pub name: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

#[derive(FromRow)]
struct ProcessAggRow {
    process_name: String,
    rx: i64,
    tx: i64,
}

/// Total per-process usage in MiB for a time window (`since` is a SQLite
/// time modifier such as "-1 hours", "-7 days", etc).
pub async fn process_usage_since(
    pool: &SqlitePool,
    since: &str,
) -> Result<Vec<ProcessPeriodRow>, sqlx::Error> {
    let rows: Vec<ProcessAggRow> = sqlx::query_as(
        r#"
        SELECT process_name, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
        FROM process_traffic
        WHERE hour >= datetime('now', ?)
        GROUP BY process_name
        ORDER BY (rx + tx) DESC
        "#,
    )
    .bind(since)
    .fetch_all(pool)
    .await?;

    let out = rows
        .into_iter()
        .map(|r| {
            let rx_mib = r.rx as f64 / MIB;
            let tx_mib = r.tx as f64 / MIB;
            ProcessPeriodRow {
                name: r.process_name,
                rx_mib,
                tx_mib,
                total_mib: rx_mib + tx_mib,
            }
        })
        .collect();
    Ok(out)
}
