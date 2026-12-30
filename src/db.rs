//! The SQLite database: schema, migration and queries.
//!
//! Traffic is stored in time buckets identified by their start in Unix time. New traffic
//! goes into one-minute buckets. [`compact`] merges those older than two days into one
//! bucket per hour of local time, so recent windows are precise and the file stays small.

use crate::date::Date;
use crate::interfaces::{is_uplink, InterfaceDelta};
use crate::processes::ByteCounts;
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions},
    FromRow, SqliteConnection,
};
use std::path::Path;

const SCHEMA_VERSION: i64 = 2;
/// How long to keep one-minute detail. Must cover the 24-hour views.
const DETAIL_SECONDS: i64 = 48 * 3600;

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
    let mut upgraded = false;
    if version < 1 {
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
        upgraded = import_version_0(&mut tx).await?;
    }
    // Version 2 added settings.
    sqlx::raw_sql(
        "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID",
    )
    .execute(&mut *tx)
    .await?;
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

/// Bytes received and transmitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, FromRow)]
pub struct Usage {
    #[sqlx(try_from = "i64")]
    pub rx: u64,
    #[sqlx(try_from = "i64")]
    pub tx: u64,
}

impl Usage {
    pub fn total(self) -> u64 {
        self.rx + self.tx
    }
}

/// Usage over one hour, day, week or month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromRow)]
pub struct PeriodUsage {
    /// Local start of the period: `YYYY-MM-DD HH:00`, or `YYYY-MM-DD`.
    pub start: String,
    #[sqlx(flatten)]
    pub usage: Usage,
}

/// Usage by one app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromRow)]
pub struct AppUsage {
    pub name: String,
    #[sqlx(flatten)]
    pub usage: Usage,
}

/// Usage by period, newest first, in local time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub hours: Vec<PeriodUsage>,
    pub days: Vec<PeriodUsage>,
    pub weeks: Vec<PeriodUsage>,
    pub months: Vec<PeriodUsage>,
}

pub async fn history(pool: &SqlitePool, now: i64) -> Result<History, sqlx::Error> {
    let week_ago = now - 7 * 24 * 3600;
    let day = "strftime('%Y-%m-%d', bucket, 'unixepoch', 'localtime')";
    // The Monday on or before: go to the next Sunday, then back six days.
    let week = "date(bucket, 'unixepoch', 'localtime', 'weekday 0', '-6 days')";
    let month = "strftime('%Y-%m-01', bucket, 'unixepoch', 'localtime')";
    let hour = "strftime('%Y-%m-%d %H:00', bucket, 'unixepoch', 'localtime')";
    Ok(History {
        hours: usage_by(pool, hour, week_ago, 24).await?,
        days: usage_by(pool, day, 0, 31).await?,
        weeks: usage_by(pool, week, 0, 12).await?,
        months: usage_by(pool, month, 0, 12).await?,
    })
}

async fn usage_by(
    pool: &SqlitePool,
    period: &'static str,
    since: i64,
    limit: u32,
) -> Result<Vec<PeriodUsage>, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT {period} AS start, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
         FROM interface_usage JOIN interfaces ON name = interface
         WHERE counted AND bucket >= ?
         GROUP BY 1
         ORDER BY 1 DESC
         LIMIT ?"
    ))
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Usage per app since a point in Unix time, highest first.
pub async fn app_usage(pool: &SqlitePool, since: i64) -> Result<Vec<AppUsage>, sqlx::Error> {
    sqlx::query_as(
        "SELECT process AS name, SUM(rx_bytes) AS rx, SUM(tx_bytes) AS tx
         FROM process_usage
         WHERE bucket >= ?
         GROUP BY process
         ORDER BY SUM(rx_bytes) + SUM(tx_bytes) DESC, process",
    )
    .bind(since)
    .fetch_all(pool)
    .await
}

/// Usage of all interfaces that count, since a point in Unix time.
pub async fn interface_total(pool: &SqlitePool, since: i64) -> Result<Usage, sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(SUM(rx_bytes), 0) AS rx, COALESCE(SUM(tx_bytes), 0) AS tx
         FROM interface_usage JOIN interfaces ON name = interface
         WHERE counted AND bucket >= ?",
    )
    .bind(since)
    .fetch_one(pool)
    .await
}

/// The earliest recorded time from `since` on.
pub async fn first_bucket(pool: &SqlitePool, since: i64) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT MIN(bucket) FROM interface_usage WHERE bucket >= ?")
        .bind(since)
        .fetch_one(pool)
        .await
}

pub async fn setting(pool: &SqlitePool, key: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
}

/// Store a setting, or remove it.
pub async fn set_setting(
    pool: &SqlitePool,
    key: &str,
    value: Option<&str>,
) -> Result<(), sqlx::Error> {
    let query = match value {
        Some(value) => sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
            .bind(key)
            .bind(value),
        None => sqlx::query("DELETE FROM settings WHERE key = ?").bind(key),
    };
    query.execute(pool).await.map(|_| ())
}

/// The local date at a point in Unix time.
pub async fn local_date(pool: &SqlitePool, time: i64) -> Result<Date, sqlx::Error> {
    let text: String = sqlx::query_scalar("SELECT date(?, 'unixepoch', 'localtime')")
        .bind(time)
        .fetch_one(pool)
        .await?;
    Date::parse(&text).ok_or_else(|| error("SQLite returned an invalid date"))
}

/// When a local date begins, in Unix time.
pub async fn local_midnight(pool: &SqlitePool, date: Date) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT CAST(strftime('%s', ?, 'utc') AS INTEGER)")
        .bind(date.to_string())
        .fetch_one(pool)
        .await
}
