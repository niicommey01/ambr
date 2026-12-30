//! Data budgets: a limit that resets every month or every few days.

use crate::date::Date;
use crate::db::{self, Usage};
use crate::format::{bytes, parse_bytes};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

const DAY: i64 = 24 * 3600;
/// The forecast uses the average of this many recent days.
const PACE_DAYS: i64 = 7;

/// When a budget starts again.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reset {
    /// On this day of each month, or the last day of shorter months.
    MonthDay(u32),
    EveryDays(u32),
}

impl Reset {
    /// Read `14` (day of the month) or `30d` (every 30 days).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_lowercase();
        if let Some(days) = text.strip_suffix("days").or_else(|| text.strip_suffix('d')) {
            let days = days.trim().parse().ok()?;
            return (1..=366).contains(&days).then_some(Self::EveryDays(days));
        }
        let day = text.parse().ok()?;
        (1..=31).contains(&day).then_some(Self::MonthDay(day))
    }
}

impl std::fmt::Display for Reset {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::MonthDay(day) => write!(f, "{day}"),
            Self::EveryDays(days) => write!(f, "{days}d"),
        }
    }
}

/// What the user asks for when setting a budget.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub limit: u64,
    pub reset: Reset,
    /// Actual usage this cycle, if it differs from what ambr measured: other devices may
    /// share the plan, or ambr may not have been recording. Applies to this cycle only.
    pub used: Option<u64>,
}

impl Request {
    /// Requests also arrive over the daemon's socket, so check them where they are used.
    fn is_valid(&self) -> bool {
        const MAX: u64 = 1_000_000_000_000_000_000;
        let reset = match self.reset {
            Reset::MonthDay(day) => (1..=31).contains(&day),
            Reset::EveryDays(days) => (1..=366).contains(&days),
        };
        reset && (1..MAX).contains(&self.limit) && self.used.is_none_or(|used| used < MAX)
    }

    /// Build from text as typed. An empty `used` means "as measured".
    pub fn parse(limit: &str, reset: &str, used: &str) -> Result<Self, String> {
        let limit = parse_bytes(limit)
            .filter(|limit| *limit > 0)
            .ok_or("Limit should be a size, like 50 GB")?;
        let reset =
            Reset::parse(reset).ok_or("Resets should be a day of the month, or like 30d")?;
        let used = match used.trim() {
            "" => None,
            used => Some(parse_bytes(used).ok_or("Used should be a size, like 12 GB")?),
        };
        Ok(Self { limit, reset, used })
    }
}

/// A budget as stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Budget {
    limit: u64,
    reset: Reset,
    /// First day of the first cycle, for `EveryDays`.
    start: Date,
    correction: Option<Correction>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Correction {
    /// The cycle this applies to.
    cycle: Date,
    /// Added to what was measured.
    bytes: i64,
}

/// How a budget is going.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub limit: u64,
    pub used: u64,
    pub reset: Reset,
    pub starts: Date,
    /// The day the next cycle starts.
    pub ends: Date,
    pub seconds_left: i64,
    /// Recent average use per day, once there is a day of data.
    pub per_day: Option<u64>,
    /// When the limit will be reached at that pace, if before the reset.
    pub runs_out: Option<Date>,
    /// Traffic measured by app this cycle.
    pub apps: Vec<db::AppUsage>,
}

impl Status {
    pub fn fraction(&self) -> f64 {
        self.used as f64 / self.limit as f64
    }

    pub fn left(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    /// How much can be used each day to last until the reset.
    pub fn allowance(&self) -> u64 {
        let days = (self.seconds_left as f64 / DAY as f64).max(1.0);
        (self.left() as f64 / days) as u64
    }

    /// Expected use by the reset, at the recent pace.
    pub fn expected(&self) -> Option<u64> {
        let days = self.seconds_left as f64 / DAY as f64;
        Some(self.used + (self.per_day? as f64 * days) as u64)
    }

    /// One sentence on whether the budget will last.
    pub fn outlook(&self) -> String {
        if self.used >= self.limit {
            return format!("Over budget by {}", bytes(self.used - self.limit));
        }
        match (self.runs_out, self.expected()) {
            (Some(date), _) => format!(
                "Runs out around {} at this pace",
                date.with_weekday().replace("  ", " ")
            ),
            (None, Some(expected)) => format!(
                "On track, with about {} to spare",
                bytes(self.limit.saturating_sub(expected))
            ),
            (None, None) => "A forecast appears after a day of recording".into(),
        }
    }
}

/// The first day of the cycle containing `today`, and of the one after it.
fn cycle(reset: Reset, start: Date, today: Date) -> (Date, Date) {
    match reset {
        Reset::MonthDay(day) => {
            let this = Date::in_month(today.year, today.month, day);
            let (previous, next) = today.neighbour_months();
            if today >= this {
                (this, Date::in_month(next.0, next.1, day))
            } else {
                (Date::in_month(previous.0, previous.1, day), this)
            }
        }
        Reset::EveryDays(days) => {
            let days = i64::from(days);
            let since = (today.day_number() - start.day_number()).rem_euclid(days);
            let first = today.plus_days(-since);
            (first, first.plus_days(days))
        }
    }
}

async fn load(pool: &SqlitePool) -> Result<Option<Budget>, sqlx::Error> {
    let json = db::setting(pool, "budget").await?;
    json.map(|json| serde_json::from_str(&json).map_err(|e| sqlx::Error::Decode(e.into())))
        .transpose()
}

/// Set the budget, or remove it.
pub async fn set(pool: &SqlitePool, request: Option<Request>, now: i64) -> Result<(), sqlx::Error> {
    let Some(request) = request else {
        return db::set_setting(pool, "budget", None).await;
    };
    if !request.is_valid() {
        return Err(sqlx::Error::Protocol("invalid budget".into()));
    }
    let today = db::local_date(pool, now).await?;
    let previous = load(pool).await?.filter(|b| b.reset == request.reset);
    // Changing only the limit must not move the cycle.
    let start = previous.as_ref().map_or(today, |b| b.start);
    let (first, _) = cycle(request.reset, start, today);
    let correction = match request.used {
        Some(used) => {
            let since = db::local_midnight(pool, first).await?;
            let measured = db::interface_total(pool, since).await?.total();
            Some(Correction {
                cycle: first,
                bytes: used as i64 - measured as i64,
            })
        }
        None => previous.and_then(|b| b.correction),
    };
    let budget = Budget {
        limit: request.limit,
        reset: request.reset,
        start,
        correction,
    };
    let json = serde_json::to_string(&budget).map_err(|e| sqlx::Error::Encode(e.into()))?;
    db::set_setting(pool, "budget", Some(&json)).await
}

pub async fn status(pool: &SqlitePool, now: i64) -> Result<Option<Status>, sqlx::Error> {
    let Some(budget) = load(pool).await? else {
        return Ok(None);
    };
    let today = db::local_date(pool, now).await?;
    let (starts, ends) = cycle(budget.reset, budget.start, today);
    let since = db::local_midnight(pool, starts).await?;
    let seconds_left = (db::local_midnight(pool, ends).await? - now).max(0);

    let measured = db::interface_total(pool, since).await?.total() as i64;
    let correction = budget
        .correction
        .filter(|c| c.cycle == starts)
        .map_or(0, |c| c.bytes);
    let used = (measured + correction).max(0) as u64;

    let pace_since = now - PACE_DAYS * DAY;
    let per_day = match db::first_bucket(pool, pace_since).await? {
        Some(first) if now - first >= DAY => {
            let recent: Usage = db::interface_total(pool, pace_since).await?;
            Some((recent.total() as f64 / (now - first) as f64 * DAY as f64) as u64)
        }
        _ => None,
    };
    let runs_out = match per_day {
        Some(per_day) if per_day > 0 && used < budget.limit => {
            let seconds = (budget.limit - used) as f64 / per_day as f64 * DAY as f64;
            if seconds < seconds_left as f64 {
                Some(db::local_date(pool, now + seconds as i64).await?)
            } else {
                None
            }
        }
        _ => None,
    };

    Ok(Some(Status {
        limit: budget.limit,
        used,
        reset: budget.reset,
        starts,
        ends,
        seconds_left,
        per_day,
        runs_out,
        apps: db::app_usage(pool, since).await?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> Date {
        Date::parse(text).unwrap()
    }

    #[test]
    fn cycles() {
        let check = |reset, today, first, next| {
            let start = date("2026-12-01");
            assert_eq!(
                cycle(reset, start, date(today)),
                (date(first), date(next)),
                "{today}"
            );
        };
        use Reset::*;
        check(MonthDay(14), "2026-12-30", "2026-12-14", "2027-01-14");
        check(MonthDay(14), "2026-12-14", "2026-12-14", "2027-01-14");
        check(MonthDay(14), "2026-12-13", "2026-11-14", "2026-12-14");
        check(MonthDay(31), "2027-02-28", "2027-02-28", "2027-03-31");
        check(MonthDay(31), "2027-02-27", "2027-01-31", "2027-02-28");
        check(EveryDays(30), "2026-12-30", "2026-12-01", "2026-12-31");
        check(EveryDays(30), "2026-12-31", "2026-12-31", "2027-01-30");
        check(EveryDays(7), "2026-11-30", "2026-11-24", "2026-12-01");
    }

    #[test]
    fn input() {
        assert_eq!(Reset::parse("14"), Some(Reset::MonthDay(14)));
        assert_eq!(Reset::parse(" 30 days"), Some(Reset::EveryDays(30)));
        for bad in ["", "0", "32", "0d", "d", "soon"] {
            assert_eq!(Reset::parse(bad), None, "{bad}");
        }
        let r = Request::parse("50", "30d", "").unwrap();
        assert_eq!((r.limit, r.used), (50_000_000_000, None));
        assert!(Request::parse("0", "14", "").is_err());
        assert!(Request::parse("50", "14", "lots").is_err());
    }
}
