//! Storage timestamps.
//!
//! Every persisted timestamp uses one layout, `YYYY-MM-DDTHH:mm:ss.SSSZ`
//! (UTC, exactly three fractional digits), mirroring
//! `packages/core/src/clock.ts`. The format is fixed-width so lexical order and
//! chronological order agree, which the SQLite indexes rely on.

use std::time::{SystemTime, UNIX_EPOCH};

pub const TIMESTAMP_LAYOUT: &str = "YYYY-MM-DDTHH:mm:ss.SSSZ";

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis() as i64,
        // A clock before 1970 is not a state a ResearchOS workspace can be in;
        // clamp instead of panicking inside a migration.
        Err(_) => 0,
    }
}

/// Formats milliseconds since the epoch as the storage layout.
pub fn format_timestamp(ms: i64) -> String {
    let seconds = ms.div_euclid(1_000);
    let millis = ms.rem_euclid(1_000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Strict inverse of [`format_timestamp`]. `None` for anything the layout does
/// not describe: another offset, missing milliseconds, or an impossible date.
pub fn parse_timestamp(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 24 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'.'
        || bytes[23] != b'Z'
    {
        return None;
    }
    let year = digits(bytes, 0, 4)?;
    let month = digits(bytes, 5, 2)?;
    let day = digits(bytes, 8, 2)?;
    let hour = digits(bytes, 11, 2)?;
    let minute = digits(bytes, 14, 2)?;
    let second = digits(bytes, 17, 2)?;
    let millis = digits(bytes, 20, 3)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(seconds * 1_000 + millis)
}

/// `YYYYMMDD-HHMMSS` in UTC, the snapshot file stem.
pub fn snapshot_stamp(ms: i64) -> String {
    let formatted = format_timestamp(ms);
    let day = formatted[0..10].replace('-', "");
    let clock = formatted[11..19].replace(':', "");
    format!("{day}-{clock}")
}

fn digits(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
    let mut value: i64 = 0;
    for byte in &bytes[start..start + len] {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    Some(value)
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_the_storage_layout() {
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00.000Z");
        let text = format_timestamp(1_700_000_000_123);
        assert_eq!(text, "2023-11-14T22:13:20.123Z");
        assert_eq!(parse_timestamp(&text), Some(1_700_000_000_123));
        for ms in [0, 1, 999, 1_000, 951_782_400_000, 1_893_456_000_000] {
            let text = format_timestamp(ms);
            assert_eq!(text.len(), 24, "{text}");
            assert_eq!(parse_timestamp(&text), Some(ms), "{text}");
        }
    }

    #[test]
    fn rejects_anything_but_the_exact_layout() {
        assert_eq!(parse_timestamp("2023-11-14T22:13:20Z"), None);
        assert_eq!(parse_timestamp("2023-11-14T22:13:20.12Z"), None);
        assert_eq!(parse_timestamp("2023-11-14T22:13:20.1234Z"), None);
        assert_eq!(parse_timestamp("2023-11-14T22:13:20.123+00:00"), None);
        assert_eq!(parse_timestamp("2023-02-29T00:00:00.000Z"), None);
        assert_eq!(parse_timestamp("2024-02-29T00:00:00.000Z").is_some(), true);
        assert_eq!(parse_timestamp("2023-13-01T00:00:00.000Z"), None);
        assert_eq!(parse_timestamp("2023-01-01T24:00:00.000Z"), None);
    }
}
