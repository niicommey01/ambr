//! Showing and reading sizes, using decimal units as internet providers do.

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// A size such as `734 MB` or `1.25 GB`, with about three significant digits.
pub fn bytes(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    // 999.5 would round up to "1000".
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let decimals = match (unit, value) {
        (0 | 1, _) => 0,
        (_, v) if v < 9.995 => 2,
        (_, v) if v < 99.95 => 1,
        _ => 0,
    };
    format!("{value:.decimals$} {}", UNITS[unit])
}

/// A speed such as `1.25 MB/s`.
pub fn rate(bytes_per_second: f64) -> String {
    format!("{}/s", bytes(bytes_per_second.max(0.0) as u64))
}

/// Read a size such as `50 GB`, `1.5tb` or `500 MB`. A bare number means GB.
pub fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim().to_lowercase();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let scale = match unit.trim() {
        "k" | "kb" => 1e3,
        "m" | "mb" => 1e6,
        "" | "g" | "gb" => 1e9,
        "t" | "tb" => 1e12,
        "mib" => 1024f64.powi(2),
        "gib" => 1024f64.powi(3),
        "tib" => 1024f64.powi(4),
        _ => return None,
    };
    let value = number.parse::<f64>().ok()? * scale;
    (value < 1e18).then_some(value.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        for (n, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (1_500, "2 KB"),
            (999_499, "999 KB"),
            (999_999, "1.00 MB"),
            (12_340_000, "12.3 MB"),
            (734_000_000, "734 MB"),
            (50_000_000_000, "50.0 GB"),
        ] {
            assert_eq!(bytes(n), text);
        }
    }

    #[test]
    fn sizes_parse() {
        for (text, n) in [
            ("50", Some(50_000_000_000)),
            (" 50 GB ", Some(50_000_000_000)),
            ("1.5tb", Some(1_500_000_000_000)),
            ("1GiB", Some(1 << 30)),
            ("0", Some(0)),
            ("", None),
            ("-5", None),
            ("5 apples", None),
            ("1.2.3", None),
        ] {
            assert_eq!(parse_bytes(text), n, "{text}");
        }
    }
}
