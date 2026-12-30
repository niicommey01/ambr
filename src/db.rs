//! The SQLite database: schema, migration and queries.
//!
//! Traffic is stored in time buckets identified by their start in Unix time. New traffic
//! goes into one-minute buckets. [`compact`] merges those older than two days into one
//! bucket per hour of local time, so recent windows are precise and the file stays small.

use crate::interfaces::{is_uplink, InterfaceDelta};
use crate::processes::ByteCounts;
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions},
    FromRow, SqliteConnection,
};
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;
/// How long to keep one-minute detail. Must cover the 24-hour views.
const DETAIL_SECONDS: i64 = 48 * 3600;
const MIB: f64 = 1024.0 * 1024.0;

/// Start of the local hour containing `$t`. Not every time zone is a whole number of
/// hours from UTC.
macro_rules! local_hour {
    ($t:literal) => {
        concat!(
            $t,
            " - CAST(strftime('%s', ",
            $t,
            ", 'unixepoch', 'localtime') AS INTEGER) % 3600"
        )
    };
}

/// Open the database at `path`, creating or upgrading it if needed.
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
    init(&pool).await?;
    Ok(pool)
}

pub async fn init(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("PRAGMA journal_mode = WAL")
        .execute(pool)
        .await?;

    // IMMEDIATE, so that two processes starting together cannot both upgrade.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *tx)
        .await?;
    if version > SCHEMA_VERSION {
        return Err(error("this database was made by a newer version of ambr"));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    sqlx::raw_sql(
        "CREATE TABLE interfaces (
             name    TEXT PRIMARY KEY,
             counted INTEGER NOT NULL  -- whether its traffic belongs in totals
         ) WITHOUT ROWID;
         CREATE TABLE interface_usage (
             bucket    INTEGER NOT NULL,
             interface TEXT NOT NULL,
             rx_bytes  INTEGER NOT NULL,
             tx_bytes  INTEGER NOT NULL,
             PRIMARY KEY (bucket, interface)
         ) WITHOUT ROWID;
         CREATE TABLE process_usage (
             bucket   INTEGER NOT NULL,
             process  TEXT NOT NULL,
             rx_bytes INTEGER NOT NULL,
             tx_bytes INTEGER NOT NULL,
             PRIMARY KEY (bucket, process)
         ) WITHOUT ROWID;",
    )
    .execute(&mut *tx)
    .await?;
    let upgraded = import_version_0(&mut tx).await?;
    sqlx::raw_sql(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    if upgraded {
        // Give the space of the old tables back. Harmless if it fails.
        let _ = sqlx::raw_sql("VACUUM").execute(pool).await;
    }
    Ok(())
}

/// Move data from the original tables: `traffic`, with a row per interface every 10
/// seconds, and `process_traffic`, by UTC hour. Returns whether there was any.
async fn import_version_0(db: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
    let mut found = false;
    for (old, name, time, new, new_name) in [
        (
            "traffic",
            "interface",
            "timestamp",
            "interface_usage",
            "interface",
        ),
        (
            "process_traffic",
            "process_name",
            "hour",
            "process_usage",
            "process",
        ),
    ] {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = ?)")
                .bind(old)
                .fetch_one(&mut *db)
                .await?;
        if !exists {
            continue;
        }
        found = true;
        sqlx::raw_sql(&format!(
            "INSERT INTO {new} (bucket, {new_name}, rx_bytes, tx_bytes)
             SELECT CAST(strftime('%s', {time}) AS INTEGER) / 60 * 60 AS minute,
                    {name}, SUM(rx_bytes), SUM(tx_bytes)
             FROM {old}
             WHERE rx_bytes > 0 OR tx_bytes > 0
             GROUP BY minute, {name}"
        ))
        .execute(&mut *db)
        .await?;

        // Only delete the original once every byte is accounted for.
        let mut sums = Vec::new();
        for table in [old, new] {
            let sum: (i64, i64) = sqlx::query_as(&format!(
                "SELECT COALESCE(SUM(rx_bytes), 0), COALESCE(SUM(tx_bytes), 0) FROM {table}"
            ))
            .fetch_one(&mut *db)
            .await?;
            sums.push(sum);
        }
        if sums[0] != sums[1] {
            return Err(error("upgrading the database would lose data"));
        }
        sqlx::raw_sql(&format!("DROP TABLE {old}"))
            .execute(&mut *db)
            .await?;
    }

    let names: Vec<String> = sqlx::query_scalar("SELECT DISTINCT interface FROM interface_usage")
        .fetch_all(&mut *db)
        .await?;
    for name in names {
        save_interface(&mut *db, &name, is_uplink(&name)).await?;
    }
    Ok(found)
}

fn error(message: &'static str) -> sqlx::Error {
    sqlx::Error::Configuration(message.into())
}

async fn save_interface(
    db: &mut SqliteConnection,
    name: &str,
    counted: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO interfaces (name, counted) VALUES (?1, ?2)
         ON CONFLICT DO UPDATE SET counted = ?2 WHERE counted != ?2",
    )
    .bind(name)
    .bind(counted)
    .execute(db)
    .await?;
    Ok(())
}

/// Add traffic to the bucket for `minute`, all or nothing.
pub async fn save(
    pool: &SqlitePool,
    minute: i64,
    interfaces: &[InterfaceDelta],
    processes: &ByteCounts,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for i in interfaces {
        save_interface(&mut tx, &i.name, i.counted).await?;
        sqlx::query(
            "INSERT INTO interface_usage (bucket, interface, rx_bytes, tx_bytes)
             VALUES (?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET rx_bytes = rx_bytes + excluded.rx_bytes,
                                       tx_bytes = tx_bytes + excluded.tx_bytes",
        )
        .bind(minute)
        .bind(&i.name)
        .bind(i.rx as i64)
        .bind(i.tx as i64)
        .execute(&mut *tx)
        .await?;
    }
    for (name, (rx, tx_bytes)) in processes {
        sqlx::query(
            "INSERT INTO process_usage (bucket, process, rx_bytes, tx_bytes)
             VALUES (?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET rx_bytes = rx_bytes + excluded.rx_bytes,
                                       tx_bytes = tx_bytes + excluded.tx_bytes",
        )
        .bind(minute)
        .bind(name)
        .bind(*rx as i64)
        .bind(*tx_bytes as i64)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Merge minute buckets older than two days into hours, and drop process history older
/// than 12 months.
pub async fn compact(pool: &SqlitePool, now: i64) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for (table, name) in [
        ("interface_usage", "interface"),
        ("process_usage", "process"),
    ] {
        // End on a whole hour, so that no hour is ever half merged.
        let hour = local_hour!("bucket");
        let cutoff = format!("bucket < (SELECT {})", local_hour!("?1"));
        sqlx::query(&format!(
            "INSERT INTO {table} (bucket, {name}, rx_bytes, tx_bytes)
             SELECT {hour} AS hour, {name}, SUM(rx_bytes), SUM(tx_bytes)
             FROM {table}
             WHERE {cutoff} AND bucket != {hour}
             GROUP BY hour, {name}
             ON CONFLICT DO UPDATE SET rx_bytes = rx_bytes + excluded.rx_bytes,
                                       tx_bytes = tx_bytes + excluded.tx_bytes"
        ))
        .bind(now - DETAIL_SECONDS)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "DELETE FROM {table} WHERE {cutoff} AND bucket != {hour}"
        ))
        .bind(now - DETAIL_SECONDS)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "DELETE FROM process_usage
         WHERE bucket < CAST(strftime('%s', ?, 'unixepoch', '-12 months') AS INTEGER)",
    )
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

#[derive(FromRow)]
struct Sums {
    label: String,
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

impl From<Sums> for PeriodRow {
    fn from(s: Sums) -> Self {
        Self {
            period: s.label,
            rx_mib: s.rx as f64 / MIB,
            tx_mib: s.tx as f64 / MIB,
            total_mib: (s.rx + s.tx) as f64 / MIB,
        }
    }
}

/// Rows for all the history tabs, newest first, in local time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub hourly: Vec<PeriodRow>,
    pub daily: Vec<PeriodRow>,
    pub weekly: Vec<PeriodRow>,
    pub monthly: Vec<PeriodRow>,
}

pub async fn history(pool: &SqlitePool, now: i64) -> Result<History, sqlx::Error> {
    let week_ago = now - 7 * 24 * 3600;
    Ok(History {
        hourly: usage_by(pool, "%Y-%m-%d %H:00", week_ago, 24).await?,
        daily: usage_by(pool, "%Y-%m-%d", 0, 31).await?,
        // ISO weeks, which do not split at New Year.
        weekly: usage_by(pool, "%G-W%V", 0, 12).await?,
        monthly: usage_by(pool, "%Y-%m", 0, 12).await?,
    })
}

async fn usage_by(
    pool: &SqlitePool,
    period: &str,
    since: i64,
    limit: u32,
) -> Result<Vec<PeriodRow>, sqlx::Error> {
    let rows: Vec<Sums> = sqlx::query_as(
        "SELECT strftime(?, bucket, 'unixepoch', 'localtime') AS label,
                SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
         FROM interface_usage JOIN interfaces ON name = interface
         WHERE counted AND bucket >= ?
         GROUP BY label
         ORDER BY label DESC
         LIMIT ?",
    )
    .bind(period)
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessRow {
    pub name: String,
    pub rx_mib: f64,
    pub tx_mib: f64,
    pub total_mib: f64,
}

/// Total usage per process since a point in Unix time, highest first.
pub async fn process_usage(pool: &SqlitePool, since: i64) -> Result<Vec<ProcessRow>, sqlx::Error> {
    let rows: Vec<Sums> = sqlx::query_as(
        "SELECT process AS label, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
         FROM process_usage
         WHERE bucket >= ?
         GROUP BY process
         ORDER BY rx + tx DESC",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|s| ProcessRow {
            name: s.label,
            rx_mib: s.rx as f64 / MIB,
            tx_mib: s.tx as f64 / MIB,
            total_mib: (s.rx + s.tx) as f64 / MIB,
        })
        .collect())
}
