//! Calendar and POSIX microsecond helpers for `core_bifs`.

use std::time::{SystemTime, UNIX_EPOCH};

/// Convert a proleptic Gregorian `(year, month, day)` to days-since-1970-01-01
/// using Howard Hinnant's `days_from_civil` algorithm.
fn civil_to_days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y / 400 } else { (y - 399) / 400 };
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Convert a UTC `{{Y,M,D},{H,Mi,S}}` calendar tuple to POSIX seconds.
#[must_use]
pub(crate) fn calendar_to_posix(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    let days = civil_to_days(y, m, d);
    days * 86_400 + h as i64 * 3_600 + mi as i64 * 60 + s as i64
}

/// Current OS wall-clock time in microseconds since Unix epoch.
#[must_use]
pub(crate) fn os_system_time_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

/// Split POSIX microseconds into `{MegaSecs, Secs, MicroSecs}`.
pub(crate) fn us_to_triple(us: i64) -> (i64, i64, i64) {
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    (mega, secs, micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_leap_day_roundtrip() {
        assert_eq!(calendar_to_posix(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(calendar_to_posix(2000, 2, 29, 0, 0, 0), 951_782_400);
        assert_eq!(us_to_triple(1_700_000_123_456_789), (1_700, 123, 456_789));
    }
}
