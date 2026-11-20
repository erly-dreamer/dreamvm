//! Calendar and POSIX microsecond helpers for `core_bifs`.

use std::time::{SystemTime, UNIX_EPOCH};

/// Convert a proleptic Gregorian `(year, month, day)` to days-since-1970-01-01
/// using Howard Hinnant's `days_from_civil` algorithm.
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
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
    let days = days_from_civil(y, m, d);
    days * 86_400 + h as i64 * 3_600 + mi as i64 * 60 + s as i64
}

/// The proleptic Gregorian `(year, month, day)` of a day counted from
/// 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Split POSIX seconds into a UTC `{{Y,M,D},{H,Mi,S}}` calendar tuple.
#[must_use]
pub(crate) fn posix_to_calendar(seconds: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let secs = seconds.rem_euclid(86_400);
    (
        year,
        month,
        day,
        (secs / 3_600) as u32,
        (secs / 60 % 60) as u32,
        (secs % 60) as u32,
    )
}

/// The Gregorian year containing the POSIX instant `seconds`.
pub(crate) fn year_of_epoch_seconds(seconds: i64) -> i64 {
    civil_from_days(seconds.div_euclid(86_400)).0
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
        for posix in [0, 951_782_400, -1, 9_466_848_000_000, -2_208_988_800] {
            let (y, mo, d, h, mi, s) = posix_to_calendar(posix);
            assert_eq!(calendar_to_posix(y, mo, d, h, mi, s), posix);
        }
    }
}
