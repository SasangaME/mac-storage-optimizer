//! Text for sizes and dates. The CLI, the GUI, and the reason texts use the same format.

/// A size in decimal units (1 KB = 1000 bytes), as Finder shows them.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    // Move up when the value would round to 1000.0 at one decimal place.
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Reads a size such as `500MB`, `1.5 GB`, `750k`, or `1000000` (bytes).
///
/// The units are decimal, as in [`format_size`]: B, KB, MB, GB, TB, and PB. The letter case
/// does not matter, and the `B` after the prefix is optional (`1g` is 1 GB). Returns `None`
/// for text that is not a size, or for a size that does not fit in a `u64`.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.strip_suffix('b').unwrap_or(&unit);
    let exp = match unit {
        "" => 0,
        "k" => 1,
        "m" => 2,
        "g" => 3,
        "t" => 4,
        "p" => 5,
        _ => return None,
    };
    let scale = 1000u64.pow(exp);
    if let Ok(whole) = number.parse::<u64>() {
        return whole.checked_mul(scale);
    }
    // A decimal fraction: only with a unit, and rounded to whole bytes.
    let value: f64 = number.parse().ok().filter(|_| exp > 0)?;
    let bytes = (value * scale as f64).round();
    (bytes.is_finite() && bytes >= 0.0 && bytes < u64::MAX as f64).then_some(bytes as u64)
}

/// A Unix time in seconds as a UTC date, `YYYY-MM-DD`.
pub fn format_date(unix_secs: i64) -> String {
    let (y, m, d) = civil_from_days(unix_secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// A Unix time in seconds as a UTC time in RFC 3339 form, `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_timestamp(unix_secs: i64) -> String {
    let secs = unix_secs.rem_euclid(86_400);
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        format_date(unix_secs),
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian (year, month, day).
///
/// The algorithm is `civil_from_days` from Howard Hinnant, "chrono-Compatible Low-Level Date
/// Algorithms".
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March is 0
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1.0 KB");
        assert_eq!(format_size(1_500_000), "1.5 MB");
        assert_eq!(format_size(999_999), "1.0 MB");
        assert_eq!(format_size(2_000_000_000_000), "2.0 TB");
        assert_eq!(format_size(u64::MAX), "18.4 EB");
    }

    #[test]
    fn parse_sizes() {
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("1000000"), Some(1_000_000));
        assert_eq!(parse_size("500MB"), Some(500_000_000));
        assert_eq!(parse_size("500 mb"), Some(500_000_000));
        assert_eq!(parse_size("1g"), Some(1_000_000_000));
        assert_eq!(parse_size("1.5GB"), Some(1_500_000_000));
        assert_eq!(parse_size("750K"), Some(750_000));
        assert_eq!(parse_size("2TB"), Some(2_000_000_000_000));
        assert_eq!(parse_size("12B"), Some(12));
        for bad in [
            "",
            "MB",
            "1.5",
            "-1",
            "1 XB",
            "1..5GB",
            "99999999999PB",
            "1e3",
        ] {
            assert_eq!(parse_size(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(86_399), "1970-01-01");
        assert_eq!(format_date(-1), "1969-12-31");
        assert_eq!(format_date(951_782_400), "2000-02-29");
        assert_eq!(format_date(1_709_251_199), "2024-02-29");
        assert_eq!(format_date(1_709_251_200), "2024-03-01");
        assert_eq!(format_date(1_798_761_599), "2026-12-31");
    }

    #[test]
    fn timestamps() {
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_timestamp(-1), "1969-12-31T23:59:59Z");
        assert_eq!(format_timestamp(1_798_761_599), "2026-12-31T23:59:59Z");
        assert_eq!(format_timestamp(1_765_706_405), "2025-12-14T10:00:05Z");
    }
}
