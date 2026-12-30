//! Just enough calendar arithmetic for budget cycles and labels.

use serde::{Deserialize, Serialize};
use std::fmt;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// A calendar date. Its string form is `YYYY-MM-DD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

impl Date {
    /// The given day of a month, or the month's last day if it is shorter.
    pub fn in_month(year: i64, month: u32, day: u32) -> Self {
        Self {
            year,
            month,
            day: day.min(days_in_month(year, month)),
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '-');
        let date = Self {
            year: parts.next()?.parse().ok()?,
            month: parts.next()?.parse().ok()?,
            day: parts.next()?.parse().ok()?,
        };
        let valid = (1..=12).contains(&date.month)
            && (1..=days_in_month(date.year, date.month)).contains(&date.day);
        valid.then_some(date)
    }

    /// Days since 1970-01-01. (Howard Hinnant's `days_from_civil`.)
    pub fn day_number(self) -> i64 {
        let y = self.year - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let doy = (153 * ((i64::from(self.month) + 9) % 12) + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }

    pub fn from_day_number(n: i64) -> Self {
        let z = n + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        Self {
            year: yoe + era * 400 + i64::from(month <= 2),
            month,
            day: (doy - (153 * mp + 2) / 5 + 1) as u32,
        }
    }

    pub fn plus_days(self, days: i64) -> Self {
        Self::from_day_number(self.day_number() + days)
    }

    /// `(year, month)` of the previous and next month.
    pub fn neighbour_months(self) -> ((i64, u32), (i64, u32)) {
        let previous = match self.month {
            1 => (self.year - 1, 12),
            m => (self.year, m - 1),
        };
        let next = match self.month {
            12 => (self.year + 1, 1),
            m => (self.year, m + 1),
        };
        (previous, next)
    }

    pub fn month_name(self) -> &'static str {
        MONTHS[self.month as usize - 1]
    }

    /// `14 Jan`
    pub fn short(self) -> String {
        format!("{} {}", self.day, self.month_name())
    }

    /// `Wed 14 Jan`
    pub fn with_weekday(self) -> String {
        // 1970-01-01 was a Thursday.
        let weekday = (self.day_number() + 3).rem_euclid(7) as usize;
        format!(
            "{} {:>2} {}",
            WEEKDAYS[weekday],
            self.day,
            self.month_name()
        )
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_numbers_round_trip() {
        assert_eq!(Date::parse("1970-01-01").unwrap().day_number(), 0);
        assert_eq!(Date::parse("2026-12-30").unwrap().day_number(), 20_817);
        let mut previous = Date::from_day_number(-1000);
        for n in -999..60_000 {
            let date = Date::from_day_number(n);
            assert_eq!(date.day_number(), n);
            assert!(date > previous);
            assert_eq!(Date::parse(&date.to_string()), Some(date));
            previous = date;
        }
    }

    #[test]
    fn labels_and_short_months() {
        let date = Date::parse("2026-12-30").unwrap();
        assert_eq!(date.with_weekday(), "Wed 30 Dec");
        assert_eq!(Date::in_month(2027, 2, 31).to_string(), "2027-02-28");
        assert_eq!(Date::parse("2026-02-30"), None);
    }
}
