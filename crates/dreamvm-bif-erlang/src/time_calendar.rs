//! Calendar and time BIFs: `erlang:now/0`, `erlang:timestamp/0`,
//! `erlang:date/0`, `erlang:time/0`, `erlang:localtime/0`,
//! `erlang:universaltime/0`, `erlang:localtime_to_universaltime/1,2`,
//! `erlang:universaltime_to_posixtime/1`, and `erlang:is_builtin/3`.
//!
//! The POSIX-to-calendar conversions use Howard Hinnant's days-from-civil and
//! civil-from-days algorithms
//! (<http://howardhinnant.github.io/date_algorithms.html>).
//!
//! ## `erlang:now/0` monotonicity
//!
//! OTP's `now/0` guarantees strictly increasing values: if two calls happen
//! within the same microsecond the result is bumped by one. DREAM keeps a
//! process-global `AtomicI64` `LAST_NOW_US` tracking the last emitted value
//! and bumps if needed, the same technique OTP uses. The bump is bounded to a
//! few microseconds of correction; it does not attempt to guarantee
//! monotonicity past a wall-clock jump of more than 1 second.
//!
//! ## Timezone for local-time BIFs
//!
//! `erlang:date/0`, `erlang:time/0`, `erlang:localtime/0`, and
//! `erlang:date/0`, `time/0`, and `localtime/0` read the host timezone through
//! `chrono::Local`. On Unix, `localtime_to_universaltime/{1,2}` calls the host
//! `mktime` and `gmtime_r` through the narrow `time_calendar_ffi` module, as
//! OTP does. Explicit DST hints and nonexistent local times require libc's
//! `tm_isdst` conversion rather than a timezone offset approximation.
//!
//! ## `erlang:is_builtin/3`
//!
//! OTP `bif.c` `is_builtin_3` delegates to `beam_common.c`
//! `erts_is_builtin`: returns `true` iff `M:F/A` is a BIF *implemented in
//! the emulator* (an export with a real `bif_number`, i.e. a `bif.tab`
//! entry), plus the three instruction-implemented special cases
//! (`erlang:apply/2,3`, `erlang:yield/0`). This is a strictly smaller set
//! than DREAM's `BIF_REGISTRY`, which also holds functions C BEAM
//! implements in Erlang (e.g. `erlang:binary_to_integer/1`,
//! `unicode:characters_to_binary/1`, `lists:reverse/1`). DREAM therefore
//! consults the canonical [`canonical_bifs`][super::canonical_bifs] set, not
//! its Rust-BIF registry. Used by `erl_eval`, `dialyzer`, `xref`, and OTP's
//! test framework; not on the hot path.

use std::sync::atomic::{AtomicI64, Ordering};

#[cfg(not(unix))]
use chrono::TimeZone;
use chrono::{Datelike, Local, Timelike, Utc};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `{Year, Month, Day}` tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn date_tuple(y: i64, m: i64, d: i64) -> Term {
    Term::tuple(vec![Term::int(y), Term::int(m), Term::int(d)])
}

/// Build a `{Hour, Minute, Second}` tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn time_tuple(h: i64, mi: i64, s: i64) -> Term {
    Term::tuple(vec![Term::int(h), Term::int(mi), Term::int(s)])
}

/// Build a `{{Y,M,D},{H,Mi,S}}` nested tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn datetime_tuple(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Term {
    Term::tuple(vec![date_tuple(y, mo, d), time_tuple(h, mi, s)])
}

/// Extract the six integer fields from a `{{Y,M,D},{H,Mi,S}}` term, returning
/// `None` on any structural mismatch. Used by the localtime_to_universaltime
/// BIFs to validate their datetime argument, and by `stdlib.rs`
/// `universaltime_to_localtime_1` (now fixed to use real timezone data).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn extract_datetime_pub(dt: &Term) -> Option<(i64, u32, u32, u32, u32, u32)> {
    extract_datetime(dt)
}

/// Whether `year` is a leap year in the proleptic Gregorian calendar.
///
/// Matches OTP's `is_leap_year` macro in `erl_time_sup.c`:
/// `(y % 4 == 0 && y % 100 != 0) || y % 400 == 0`.
fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Last day of `month` (1-12) in `year`, leap-aware. The OTP `mdays` table
/// in `erl_time_sup.c` plus the `+1` Feb-leap adjustment in
/// `univ_to_seconds` / `local_to_univ`.
fn last_day_of_month(year: i64, month: u32) -> u32 {
    const MDAYS: [u32; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let base = MDAYS[month as usize];
    if month == 2 && is_leap_year(year) {
        base + 1
    } else {
        base
    }
}

/// Extract and range-validate the six fields of a `{{Y,M,D},{H,Mi,S}}` tuple.
///
/// Validates structure plus the field ranges OTP enforces in
/// `erl_time_sup.c` (`univ_to_seconds` / `local_to_univ`): month 1-12, day
/// `1..=last_day_of_month(year, month)` (leap-aware -- Feb 31 and Feb 30 on a
/// leap year both fail), hour 0-23, minute/second 0-59. The year is *not*
/// lower-bounded here because the two BIFs disagree on the floor
/// (`universaltime_to_posixtime` allows >= 1600, `localtime_to_universaltime`
/// >= 1902); each caller applies its own bound. Returns `None` on any mismatch.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn extract_datetime(dt: &Term) -> Option<(i64, u32, u32, u32, u32, u32)> {
    let ReprView::Tuple(top) = dt.view() else {
        return None;
    };
    if top.len() != 2 {
        return None;
    }
    let ReprView::Tuple(date) = top[0].view() else {
        return None;
    };
    let ReprView::Tuple(time) = top[1].view() else {
        return None;
    };
    if date.len() != 3 || time.len() != 3 {
        return None;
    }
    let yi = match date[0].view() {
        ReprView::Int(n) => n,
        _ => return None,
    };
    let mo = match date[1].view() {
        ReprView::Int(n) if (1..=12).contains(&n) => n as u32,
        _ => return None,
    };
    let dy = match date[2].view() {
        ReprView::Int(n) if n >= 1 && n as u32 <= last_day_of_month(yi, mo) => n as u32,
        _ => return None,
    };
    let h = match time[0].view() {
        ReprView::Int(n) if (0..=23).contains(&n) => n as u32,
        _ => return None,
    };
    let mi = match time[1].view() {
        ReprView::Int(n) if (0..=59).contains(&n) => n as u32,
        _ => return None,
    };
    let s = match time[2].view() {
        ReprView::Int(n) if (0..=59).contains(&n) => n as u32,
        _ => return None,
    };
    Some((yi, mo, dy, h, mi, s))
}

// ---------------------------------------------------------------------------
// Howard Hinnant civil <-> days round-trip
// ---------------------------------------------------------------------------

/// Convert a proleptic Gregorian `(year, month, day)` to days-since-1970-01-01.
///
/// Howard Hinnant's civil-to-days algorithm, the inverse of `days_to_civil` in
/// `stdlib.rs`. Defined for all `(y, m, d)` in the proleptic Gregorian calendar.
/// Reference: <http://howardhinnant.github.io/date_algorithms.html>
/// `days_from_civil`.
fn civil_to_days(y: i64, m: u32, d: u32) -> i64 {
    // Shift March 1 to be the start of the year so leap-year logic is trivial.
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y / 400 } else { (y - 399) / 400 };
    let yoe = (y - era * 400) as u64; // [0, 399]
    let m = m as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe as i64 - 719_468
}

/// Convert a UTC `{{Y,M,D},{H,Mi,S}}` calendar tuple to POSIX seconds
/// (seconds since 1970-01-01T00:00:00Z).
///
/// Pure arithmetic; does not consult the OS clock. Negative for pre-epoch dates.
pub fn calendar_to_posix(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    let days = civil_to_days(y, m, d);
    days * 86_400 + h as i64 * 3_600 + mi as i64 * 60 + s as i64
}

// ---------------------------------------------------------------------------
// POSIX seconds <-> Erlang microsecond tuple
// ---------------------------------------------------------------------------

/// Current OS wall-clock time in microseconds since Unix epoch, virtualised on a
/// test VM. Under a virtual clock this derives from `virtual monotonic +
/// time_offset` (matching `erlang:system_time`), so `os:timestamp`,
/// `erlang:timestamp`, and `erlang:now` all follow frozen/advanced time; on a
/// production VM it reads the OS wall clock unchanged.
pub fn os_system_time_us() -> i64 {
    if dreamvm_timer::virtual_clock_enabled() {
        return dreamvm_timer::now_ns().saturating_add(crate::stdlib::time_offset_ns()) / 1_000;
    }
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

/// Split POSIX microseconds into `{MegaSecs, Secs, MicroSecs}` -- the shape
/// that both `erlang:now/0` and `erlang:timestamp/0` return.
///
/// OTP `bif.c` `time_to_timeval`: `tv.tv_sec = Time / 1000000`,
/// `tv.tv_usec = Time % 1000000`. Same for `now/0` and `timestamp/0`.
///
/// Used by `os:timestamp/0` in `stdlib.rs` via `crate::time_calendar`.
pub(crate) fn us_to_triple(us: i64) -> (i64, i64, i64) {
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    (mega, secs, micros)
}

// ---------------------------------------------------------------------------
// erlang:now/0
// ---------------------------------------------------------------------------

/// Last value (in microseconds) emitted by `erlang:now/0`. Used to guarantee
/// strictly increasing output -- OTP `bif.c` `now_0` does the same.
static LAST_NOW_US: AtomicI64 = AtomicI64::new(0);

fn monotonic_now_us() -> i64 {
    let mut us = os_system_time_us();
    loop {
        let last = LAST_NOW_US.load(Ordering::SeqCst);
        if us <= last {
            us = last + 1;
        }
        match LAST_NOW_US.compare_exchange(last, us, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return us,
            Err(new_last) => {
                if us <= new_last {
                    us = new_last + 1;
                }
            }
        }
    }
}

/// `erlang:now/0` -- deprecated legacy wall-clock as `{MegaSecs, Secs, MicroSecs}`.
///
/// Deprecated since OTP 18. Returns the current wall-clock time as a 3-tuple
/// of non-negative integers: `{MegaSecs, Secs, MicroSecs}` where the tuple
/// value equals `MegaSecs * 1_000_000_000_000 + Secs * 1_000_000 + MicroSecs`
/// microseconds since the Unix epoch.
///
/// Strictly increasing: if two calls land in the same microsecond the second is
/// bumped forward by 1 us, exactly as OTP does (`bif.c: now_0`). This guarantee
/// is bounded to a few microseconds of correction.
///
/// Use `erlang:timestamp/0` for new code.
///
/// OTP source: `erts/preloaded/src/erlang.erl:5082` (NIF stub);
/// real body in `erts/emulator/beam/bif.c` `now_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "now", arity = 0, cost = 2)]
pub fn bif_erlang_now_0() -> Result<Term, Exception> {
    let (mega, secs, micros) = us_to_triple(monotonic_now_us());
    Ok(Term::tuple(vec![
        Term::int(mega),
        Term::int(secs),
        Term::int(micros),
    ]))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "now", arity = 0, cost = 2)]
pub fn bif_erlang_now_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_timestamp_result(call, args, monotonic_now_us())
}

// ---------------------------------------------------------------------------
// erlang:timestamp/0
// ---------------------------------------------------------------------------

/// `erlang:timestamp/0` -- preferred `{MegaSecs, Secs, MicroSecs}` wall-clock.
///
/// Same shape as `os:timestamp/0`. Does NOT guarantee strictly increasing
/// values (OTP: "is equivalent to `os:timestamp/0`; use `erlang:timestamp/0`
/// or `erlang:monotonic_time/1` where monotonicity is needed").
///
/// OTP source: `erlang:timestamp/0` is defined in `erlang.erl` as
/// `erlang:now()` conceptually but without the strictly-increasing patch;
/// the BEAM emulator exposes it via a separate NIF stub.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "timestamp", arity = 0, cost = 2)]
pub fn bif_erlang_timestamp_0() -> Result<Term, Exception> {
    let us = os_system_time_us();
    let (mega, secs, micros) = us_to_triple(us);
    Ok(Term::tuple(vec![
        Term::int(mega),
        Term::int(secs),
        Term::int(micros),
    ]))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "timestamp", arity = 0, cost = 2)]
pub fn bif_erlang_timestamp_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_timestamp_result(call, args, os_system_time_us())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timestamp_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    us: i64,
) -> NativeOutcome<'call> {
    let (mega, secs, micros) = us_to_triple(us);
    match call.return_built(args, &[], move |builder| {
        let mega = builder.small(mega)?;
        let secs = builder.small(secs)?;
        let micros = builder.small(micros)?;
        let result = builder.tuple(&[mega, secs, micros])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected timestamp result leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:date/0, erlang:time/0, erlang:localtime/0
// ---------------------------------------------------------------------------

/// `erlang:date/0` -- `{Year, Month, Day}` of the current local date.
///
/// OTP source: `bif.c` `date_0` (NIF stub in `erlang.erl:5093`). Uses the
/// host's timezone via `chrono::Local`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "date", arity = 0, cost = 1)]
pub fn bif_erlang_date_0() -> Result<Term, Exception> {
    let dt = Local::now();
    Ok(date_tuple(
        dt.year() as i64,
        dt.month() as i64,
        dt.day() as i64,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "date", arity = 0, cost = 1)]
pub fn bif_erlang_date_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let dt = Local::now();
    let fields = [
        i64::from(dt.year()),
        i64::from(dt.month()),
        i64::from(dt.day()),
    ];
    match call.return_built(args, &[], move |builder| {
        let year = builder.small(fields[0])?;
        let month = builder.small(fields[1])?;
        let day = builder.small(fields[2])?;
        let result = builder.tuple(&[year, month, day])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected date result leaves the terminal available"),
    }
}

/// `erlang:time/0` -- `{Hour, Minute, Second}` of the current local time.
///
/// OTP source: `bif.c` `time_0` (NIF stub in `erlang.erl:5095`). Uses the
/// host's timezone via `chrono::Local`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "time", arity = 0, cost = 1)]
pub fn bif_erlang_time_0() -> Result<Term, Exception> {
    let dt = Local::now();
    Ok(time_tuple(
        dt.hour() as i64,
        dt.minute() as i64,
        dt.second() as i64,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "time", arity = 0, cost = 1)]
pub fn bif_erlang_time_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let dt = Local::now();
    let fields = [
        i64::from(dt.hour()),
        i64::from(dt.minute()),
        i64::from(dt.second()),
    ];
    match call.return_built(args, &[], move |builder| {
        let hour = builder.small(fields[0])?;
        let minute = builder.small(fields[1])?;
        let second = builder.small(fields[2])?;
        let result = builder.tuple(&[hour, minute, second])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected time result leaves the terminal available"),
    }
}

/// `erlang:localtime/0` -- `{{Year,Month,Day},{Hour,Minute,Second}}` of local time.
///
/// OTP source: `bif.c` `localtime_0` (NIF stub in `erlang.erl:5097`). Uses
/// `chrono::Local` for the host timezone.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "localtime", arity = 0, cost = 1)]
pub fn bif_erlang_localtime_0() -> Result<Term, Exception> {
    let dt = Local::now();
    Ok(datetime_tuple(
        dt.year() as i64,
        dt.month() as i64,
        dt.day() as i64,
        dt.hour() as i64,
        dt.minute() as i64,
        dt.second() as i64,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "localtime", arity = 0, cost = 1)]
pub fn bif_erlang_localtime_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let dt = Local::now();
    selected_datetime_result(
        call,
        args,
        [
            i64::from(dt.year()),
            i64::from(dt.month()),
            i64::from(dt.day()),
            i64::from(dt.hour()),
            i64::from(dt.minute()),
            i64::from(dt.second()),
        ],
    )
}

// ---------------------------------------------------------------------------
// erlang:universaltime/0
// ---------------------------------------------------------------------------

/// `erlang:universaltime/0` -- `{{Year,Month,Day},{Hour,Minute,Second}}` in UTC.
///
/// OTP source: `bif.c` `universaltime_0` (NIF stub in `erlang.erl:5099`).
/// Returns the current wall-clock time as a nested tuple in UTC.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "universaltime", arity = 0, cost = 1)]
pub fn bif_erlang_universaltime_0() -> Result<Term, Exception> {
    let dt = Utc::now();
    Ok(datetime_tuple(
        dt.year() as i64,
        dt.month() as i64,
        dt.day() as i64,
        dt.hour() as i64,
        dt.minute() as i64,
        dt.second() as i64,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "universaltime", arity = 0, cost = 1)]
pub fn bif_erlang_universaltime_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let dt = Utc::now();
    selected_datetime_result(
        call,
        args,
        [
            i64::from(dt.year()),
            i64::from(dt.month()),
            i64::from(dt.day()),
            i64::from(dt.hour()),
            i64::from(dt.minute()),
            i64::from(dt.second()),
        ],
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_datetime_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    fields: [i64; 6],
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let year = builder.small(fields[0])?;
        let month = builder.small(fields[1])?;
        let day = builder.small(fields[2])?;
        let hour = builder.small(fields[3])?;
        let minute = builder.small(fields[4])?;
        let second = builder.small(fields[5])?;
        let date = builder.tuple(&[year, month, day])?;
        let time = builder.tuple(&[hour, minute, second])?;
        let result = builder.tuple(&[date, time])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected datetime result leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:localtime_to_universaltime/1,2
// ---------------------------------------------------------------------------

/// `erlang:localtime_to_universaltime/1` -- convert a local calendar tuple
/// `{{Y,M,D},{H,Mi,S}}` to UTC.
///
/// OTP source: `bif.c` `localtime_to_universaltime_1` (NIF stub
/// `erlang.erl:5101`). The /1 form is equivalent to the /2 form with
/// the second argument `unknown` (no DST disambiguation hint).
///
/// DREAM uses `chrono::Local` to convert the local datetime to UTC. For a
/// datetime that is ambiguous due to DST transitions the `earliest`
/// interpretation is taken -- the same default OTP uses (`bif.c` comment:
/// "fall back to is_dst = false on ambiguity"). Raises `badarg` on a
/// structurally invalid datetime tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "localtime_to_universaltime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_localtime_to_universaltime_1(local_dt: Term) -> Result<Term, Exception> {
    local_to_utc_tuple(&local_dt, DstHint::Unknown)
}

/// `erlang:localtime_to_universaltime/2` -- convert with an explicit DST hint.
///
/// OTP source: `bif.c` `localtime_to_universaltime_2` (NIF stub
/// `erlang.erl:5103`). The second argument is `true` (DST active), `false`
/// (DST not active), or `undefined` (no DST hint). Raises `badarg` on a
/// structurally invalid datetime or an unrecognised DST hint.
///
/// DREAM uses the hint to select `earliest` vs `latest` in the ambiguous-time
/// window, which matches OTP's `bif.c` `ERTS_WALL_CLOCK_IS_DST_ON/OFF` check.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "localtime_to_universaltime",
    arity = 2,
    cost = 1
)]
pub fn bif_erlang_localtime_to_universaltime_2(
    local_dt: Term,
    dst: Term,
) -> Result<Term, Exception> {
    // OTP `bif.c` `localtime_to_universaltime_2`: the hint atom is
    // `true` | `false` | `undefined` (am_undefined). NOT `unknown`.
    let hint = match dst.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => DstHint::On,
            "false" => DstHint::Off,
            "undefined" => DstHint::Unknown,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    local_to_utc_tuple(&local_dt, hint)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "localtime_to_universaltime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_localtime_to_universaltime_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_localtime_to_universaltime(call, args, DstHint::Unknown)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "localtime_to_universaltime",
    arity = 2,
    cost = 1
)]
pub fn bif_erlang_localtime_to_universaltime_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let hint = match args.with_term_ref(1, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => match atom.as_str() {
            "true" => DstHint::On,
            "false" => DstHint::Off,
            "undefined" => DstHint::Unknown,
            _ => return selected_calendar_exception(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(None)) => return selected_calendar_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    selected_localtime_to_universaltime(call, args, hint)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_localtime_to_universaltime<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    hint: DstHint,
) -> NativeOutcome<'call> {
    let fields = match args.with_term_ref(0, selected_datetime_fields) {
        Ok(Ok(Some(fields))) => fields,
        Ok(Ok(None)) => return selected_calendar_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    let Some(seconds) = local_to_utc_seconds(fields, hint) else {
        return selected_calendar_exception(call, ExceptionSpec::Badarg);
    };
    selected_datetime_result(call, args, posix_to_utc_fields(seconds))
}

/// DST disambiguation hint for the `localtime_to_universaltime/2` BIF.
enum DstHint {
    On,
    Off,
    Unknown,
}

/// Convert a local `{{Y,M,D},{H,Mi,S}}` term to a UTC `{{Y,M,D},{H,Mi,S}}` term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_to_utc_tuple(local_dt: &Term, hint: DstHint) -> Result<Term, Exception> {
    let fields = extract_datetime(local_dt).ok_or_else(Exception::badarg_no_interner)?;
    let utc_secs = local_to_utc_seconds(fields, hint).ok_or_else(Exception::badarg_no_interner)?;
    Ok(posix_to_utc_tuple(utc_secs))
}

fn local_to_utc_seconds(
    (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32),
    hint: DstHint,
) -> Option<i64> {
    // OTP `erl_time_sup.c` `local_to_univ`: IN_RANGE(BASEYEAR=1902, year,
    // INT_MAX-1). The 1902 floor is the earliest year OTP guarantees mktime
    // handles on all platforms; it is stricter than the 1600 floor that
    // `universaltime_to_posixtime` (pure arithmetic) uses.
    if !(1902..=i64::from(i32::MAX - 1)).contains(&y) {
        return None;
    }

    #[cfg(unix)]
    {
        let isdst = match hint {
            DstHint::On => 1,
            DstHint::Off => 0,
            DstHint::Unknown => -1,
        };
        return crate::time_calendar_ffi::local_to_utc_seconds((y, mo, d, h, mi, s), isdst);
    }

    #[cfg(not(unix))]
    let naive =
        chrono::NaiveDate::from_ymd_opt(y as i32, mo, d).and_then(|nd| nd.and_hms_opt(h, mi, s))?;

    // On non-Unix hosts, chrono is the available fallback. OTP
    // `local_to_univ` forces the interpretation via `mktime(tm_isdst)`:
    // `true` treats the wall clock as DST (summer-time offset), `false` as
    // standard time, `undefined` lets the OS pick per the date. chrono's
    // `LocalResult` only disambiguates the genuinely-ambiguous fold hour, so
    // for the common unambiguous case we must apply the offset ourselves to
    // mirror the forced interpretation. Derive the zone's standard and DST
    // offsets by probing two unambiguous instants in the same year.
    #[cfg(not(unix))]
    let utc_secs = match hint {
        DstHint::Unknown => {
            // Natural offset for this instant (OS decides per the date).
            chrono_natural_utc_secs(&naive, y, mo, d, h, mi, s)
        }
        DstHint::On | DstHint::Off => {
            let (std_off, dst_off) = zone_offsets_for_year(y as i32);
            let off = match hint {
                DstHint::On => dst_off,
                _ => std_off,
            };
            // utc = local_wall_clock - utc_offset.
            naive.and_utc().timestamp().saturating_sub(i64::from(off))
        }
    };

    #[cfg(not(unix))]
    Some(utc_secs)
}

/// UTC seconds for `naive` interpreted in `chrono::Local`, taking the OS's
/// natural DST decision for the date. Falls back to the pure-UTC reading on a
/// DST gap (non-existent local time) -- matching the prior behaviour.
#[cfg(not(unix))]
fn chrono_natural_utc_secs(
    naive: &chrono::NaiveDateTime,
    y: i64,
    mo: u32,
    d: u32,
    h: u32,
    mi: u32,
    s: u32,
) -> i64 {
    use chrono::LocalResult;
    match Local.from_local_datetime(naive) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc).timestamp(),
        // Fall hour: the earlier instant is DST (summer-time), the later is
        // standard. `undefined` takes the standard (later) reading, matching
        // OTP's `tm_isdst = -1` -> non-DST default on the overlap.
        LocalResult::Ambiguous(_early, late) => late.with_timezone(&Utc).timestamp(),
        // Spring gap: the wall clock does not exist; read as pure UTC.
        LocalResult::None => calendar_to_posix(y, mo, d, h, mi, s),
    }
}

/// The (standard, dst) UTC offsets in seconds for `year` in `chrono::Local`.
///
/// Probes two unambiguous local noons (mid-January and mid-July) and returns
/// the smaller offset as standard time and the larger as DST. In a zone
/// without DST both probes agree and the pair is equal -- mirroring OTP's
/// `!sys_daylight` path where the hint becomes a no-op.
#[cfg(not(unix))]
fn zone_offsets_for_year(year: i32) -> (i32, i32) {
    use chrono::Offset;
    let probe = |month: u32| -> i32 {
        chrono::NaiveDate::from_ymd_opt(year, month, 15)
            .and_then(|nd| nd.and_hms_opt(12, 0, 0))
            .and_then(|naive| Local.from_local_datetime(&naive).single())
            .map(|dt| dt.offset().fix().local_minus_utc())
            .unwrap_or(0)
    };
    let a = probe(1);
    let b = probe(7);
    (a.min(b), a.max(b))
}

// ---------------------------------------------------------------------------
// erlang:universaltime_to_posixtime/1
// ---------------------------------------------------------------------------

/// `erlang:universaltime_to_posixtime/1` -- convert UTC calendar tuple to
/// POSIX seconds (Unix epoch seconds).
///
/// OTP source: `bif.c` `universaltime_to_posixtime_1` (NIF stub
/// `erlang.erl:5107`). The inverse of `erlang:posixtime_to_universaltime/1`.
///
/// Raises `badarg` on a structurally invalid `{{Y,M,D},{H,Mi,S}}` tuple or
/// on integers outside the valid calendar range (month 1-12, day 1-31,
/// hour 0-23, minute/second 0-59).
///
/// Algorithm: Howard Hinnant's `days_from_civil`
/// (<http://howardhinnant.github.io/date_algorithms.html>), inverted here
/// as [`civil_to_days`]. Verified against OTP:
/// `erlang:universaltime_to_posixtime({{1970,1,1},{0,0,0}}) = 0`,
/// `erlang:universaltime_to_posixtime({{2023,11,14},{22,13,20}}) = 1700000000`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "universaltime_to_posixtime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_universaltime_to_posixtime_1(utc_dt: Term) -> Result<Term, Exception> {
    let (y, mo, d, h, mi, s) =
        extract_datetime(&utc_dt).ok_or_else(Exception::badarg_no_interner)?;
    // OTP `erl_time_sup.c` `univ_to_seconds`: IN_RANGE(1600, year, INT_MAX-1).
    if !(1600..=i64::from(i32::MAX - 1)).contains(&y) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(Term::int(calendar_to_posix(y, mo, d, h, mi, s)))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "universaltime_to_posixtime",
    arity = 1,
    cost = 1
)]
pub fn bif_erlang_universaltime_to_posixtime_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let fields = match args.with_term_ref(0, selected_datetime_fields) {
        Ok(Ok(Some(fields))) => fields,
        Ok(Ok(None)) => return selected_calendar_exception(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_calendar_exception(
                call,
                crate::arith::selected_access_exception(rejection),
            );
        }
    };
    let (year, month, day, hour, minute, second) = fields;
    if !(1600..=i64::from(i32::MAX - 1)).contains(&year) {
        return selected_calendar_exception(call, ExceptionSpec::Badarg);
    }
    let seconds = calendar_to_posix(year, month, day, hour, minute, second);
    match call.return_small(args, seconds) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_calendar_exception(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_calendar_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("rejected calendar result leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn selected_datetime_fields(
    datetime: TermRef<'_>,
) -> Result<Option<(i64, u32, u32, u32, u32, u32)>, RegionSetTermProjectionRejection> {
    if datetime.tuple_arity()? != Some(2) {
        return Ok(None);
    }
    let Some(date) = datetime.with_tuple_element(0, |date| {
        selected_calendar_triplet(date, [i64::MIN, 1, 1], [i64::MAX, 12, 31])
    })?
    else {
        return Ok(None);
    };
    let Some((year, month, day)) = date? else {
        return Ok(None);
    };
    let Some(time) = datetime.with_tuple_element(1, |time| {
        selected_calendar_triplet(time, [0, 0, 0], [23, 59, 59])
    })?
    else {
        return Ok(None);
    };
    let Some((hour, minute, second)) = time? else {
        return Ok(None);
    };
    if day < 1 || day > i64::from(last_day_of_month(year, month as u32)) {
        return Ok(None);
    }
    Ok(Some((
        year,
        month as u32,
        day as u32,
        hour as u32,
        minute as u32,
        second as u32,
    )))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_calendar_triplet(
    tuple: TermRef<'_>,
    min: [i64; 3],
    max: [i64; 3],
) -> Result<Option<(i64, i64, i64)>, RegionSetTermProjectionRejection> {
    if tuple.tuple_arity()? != Some(3) {
        return Ok(None);
    }
    let mut fields = [0; 3];
    for index in 0..3 {
        let Some(Some(value)) = tuple.with_tuple_element(index, |field| field.as_small())? else {
            return Ok(None);
        };
        if value < min[index] || value > max[index] {
            return Ok(None);
        }
        fields[index] = value;
    }
    Ok(Some((fields[0], fields[1], fields[2])))
}

/// Convert POSIX seconds to a `{{Y,M,D},{H,Mi,S}}` UTC tuple.
///
/// Shared helper -- inverse of `universaltime_to_posixtime`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn posix_to_utc_tuple(secs: i64) -> Term {
    let [y, m, d, h, mi, s] = posix_to_utc_fields(secs);
    datetime_tuple(y, m, d, h, mi, s)
}

fn posix_to_utc_fields(secs: i64) -> [i64; 6] {
    use crate::stdlib::days_to_civil_pub as dtc;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = dtc(days);
    let h = sod / 3_600;
    let mi = (sod % 3_600) / 60;
    let s = sod % 60;
    [y, m as i64, d as i64, h, mi, s]
}

// ---------------------------------------------------------------------------
// erlang:is_builtin/3
// ---------------------------------------------------------------------------

/// `erlang:is_builtin/3` -- true iff `Module:Function/Arity` is a BEAM
/// built-in function.
///
/// Used by `erl_eval`, `dialyzer`, and OTP's own test suite to distinguish
/// BIFs from user-module functions. Consults OTP's canonical C-BIF set.
///
/// Raises `badarg` unless `Module` and `Function` are atoms and `Arity` is a
/// small integer. Negative small arities return `false`.
///
/// OTP source: `bif.c` `is_builtin_3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_builtin", arity = 3, cost = 1)]
pub fn bif_erlang_is_builtin_3(
    module: Term,
    function: Term,
    arity: Term,
) -> Result<Term, Exception> {
    let mod_idx = match module.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let fun_idx = match function.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let ar: u32 = match arity.view() {
        ReprView::Int(n) if n >= 0 => n as u32,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // `is_builtin/3` asks "is this an emulator BIF?", which is a strictly
    // smaller set than "does DREAM serve this from BIF_REGISTRY?". DREAM
    // implements many stdlib functions natively (e.g.
    // erlang:binary_to_integer/1, unicode:characters_to_binary/1,
    // lists:reverse/1) that C BEAM implements in Erlang; those are NOT
    // builtins for is_builtin/3. Consult the canonical OTP C-BIF set
    // (bif.tab + special cases) rather than DREAM's Rust-BIF registry. See
    // `canonical_bifs` and OTP `beam_common.c::erts_is_builtin`.
    let found = crate::canonical_bifs::is_canonical_bif(
        mod_idx.atom().as_str(),
        fun_idx.atom().as_str(),
        ar,
    );
    let atom = if found {
        erly_symbols::Atom::from_utf8(b"true").expect("true")
    } else {
        erly_symbols::Atom::from_utf8(b"false").expect("false")
    };
    Ok(Term::atom_indexed(
        dreamvm_atom_table::AtomTable::default()
            .intern(atom.as_str())
            .expect("intern"),
    ))
}

/// Selected `erlang:is_builtin/3` projects only immediate atom and small
/// operands. OTP accepts negative small arities and returns `false` for them.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_builtin", arity = 3, cost = 1)]
pub fn bif_erlang_is_builtin_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let inputs = (|| {
        let module = match args.with_term_ref(0, |value| value.as_atom()) {
            Ok(Ok(Some(atom))) => atom,
            Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
            Ok(Err(rejection)) => {
                return Err(crate::arith::selected_projection_exception(rejection));
            }
            Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
        };
        let function = match args.with_term_ref(1, |value| value.as_atom()) {
            Ok(Ok(Some(atom))) => atom,
            Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
            Ok(Err(rejection)) => {
                return Err(crate::arith::selected_projection_exception(rejection));
            }
            Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
        };
        let arity = match args.with_term_ref(2, |value| value.as_small()) {
            Ok(Some(arity)) => arity,
            Ok(None) => return Err(ExceptionSpec::Badarg),
            Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
        };
        Ok::<_, ExceptionSpec>((module, function, arity))
    })();
    let (module, function, arity) = match inputs {
        Ok(inputs) => inputs,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("invalid is_builtin arguments leave the terminal available");
        }
    };
    let found = u32::try_from(arity).is_ok_and(|arity| {
        crate::canonical_bifs::is_canonical_bif(module.as_str(), function.as_str(), arity)
    });
    match call.return_bool(args, found) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected is_builtin result leaves the terminal available"),
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};
    use erly_symbols::Atom;

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn atom_term(name: &str) -> Term {
        let a = Atom::from_utf8(name.as_bytes()).expect("valid atom");
        Term::atom_indexed(
            dreamvm_atom_table::AtomTable::default()
                .intern(a.as_str())
                .expect("intern"),
        )
    }

    /// Extract the atom name from a Term, panicking if it is not an atom.
    fn atom_name(t: &Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            _ => panic!("expected Atom, got {:?}", t),
        }
    }

    // -- now/0 --

    #[test]
    fn now_returns_three_tuple() {
        let t = bif_erlang_now_0_inner().expect("now ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 3, "now/0 must return a 3-tuple");
        for e in elems.iter() {
            assert!(
                matches!(e.view(), ReprView::Int(_)),
                "each element must be Int"
            );
        }
    }

    #[test]
    fn now_strictly_increasing() {
        let t1 = bif_erlang_now_0_inner().expect("now ok");
        let t2 = bif_erlang_now_0_inner().expect("now ok");
        // Convert both to microseconds.
        fn to_us(t: &Term) -> i64 {
            let ReprView::Tuple(elems) = t.view() else {
                panic!()
            };
            let ReprView::Int(mega) = elems[0].view() else {
                panic!()
            };
            let ReprView::Int(secs) = elems[1].view() else {
                panic!()
            };
            let ReprView::Int(us) = elems[2].view() else {
                panic!()
            };
            mega * 1_000_000_000_000 + secs * 1_000_000 + us
        }
        assert!(to_us(&t2) > to_us(&t1), "now/0 must be strictly increasing");
    }

    // -- timestamp/0 --

    #[test]
    fn timestamp_returns_three_tuple() {
        let t = bif_erlang_timestamp_0_inner().expect("timestamp ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 3, "timestamp/0 must return a 3-tuple");
        for e in elems.iter() {
            assert!(
                matches!(e.view(), ReprView::Int(_)),
                "each element must be Int"
            );
        }
    }

    #[test]
    fn timestamp_megasecs_positive() {
        let t = bif_erlang_timestamp_0_inner().expect("timestamp ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!()
        };
        let ReprView::Int(mega) = elems[0].view() else {
            panic!()
        };
        // We are well past year 2000; MegaSecs >= 1
        assert!(mega >= 1, "megasecs should be >= 1 post-2000");
    }

    // -- date/0 --

    #[test]
    fn date_returns_date_triple() {
        let t = bif_erlang_date_0_inner().expect("date ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 3, "date/0 must return a 3-tuple");
        let ReprView::Int(y) = elems[0].view() else {
            panic!("year")
        };
        let ReprView::Int(m) = elems[1].view() else {
            panic!("month")
        };
        let ReprView::Int(d) = elems[2].view() else {
            panic!("day")
        };
        assert!(y >= 2024, "year >= 2024");
        assert!((1..=12).contains(&m), "month in 1-12");
        assert!((1..=31).contains(&d), "day in 1-31");
    }

    // -- time/0 --

    #[test]
    fn time_returns_time_triple() {
        let t = bif_erlang_time_0_inner().expect("time ok");
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 3, "time/0 must return a 3-tuple");
        let ReprView::Int(h) = elems[0].view() else {
            panic!("hour")
        };
        let ReprView::Int(mi) = elems[1].view() else {
            panic!("minute")
        };
        let ReprView::Int(s) = elems[2].view() else {
            panic!("second")
        };
        assert!((0..=23).contains(&h), "hour in 0-23");
        assert!((0..=59).contains(&mi), "minute in 0-59");
        assert!((0..=59).contains(&s), "second in 0-59");
    }

    // -- localtime/0 --

    #[test]
    fn localtime_returns_nested_tuple() {
        let t = bif_erlang_localtime_0_inner().expect("localtime ok");
        let ReprView::Tuple(top) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(top.len(), 2, "localtime/0 must be {{Date,Time}}");
        let ReprView::Tuple(date) = top[0].view() else {
            panic!("expected date tuple")
        };
        let ReprView::Tuple(time) = top[1].view() else {
            panic!("expected time tuple")
        };
        assert_eq!(date.len(), 3, "date must be 3-tuple");
        assert_eq!(time.len(), 3, "time must be 3-tuple");
    }

    // -- universaltime/0 --

    #[test]
    fn universaltime_returns_nested_tuple() {
        let t = bif_erlang_universaltime_0_inner().expect("universaltime ok");
        let ReprView::Tuple(top) = t.view() else {
            panic!("expected tuple")
        };
        assert_eq!(top.len(), 2, "universaltime/0 must be {{Date,Time}}");
        let ReprView::Tuple(date) = top[0].view() else {
            panic!("expected date tuple")
        };
        let ReprView::Tuple(time) = top[1].view() else {
            panic!("expected time tuple")
        };
        assert_eq!(date.len(), 3, "date 3-tuple");
        assert_eq!(time.len(), 3, "time 3-tuple");
        let ReprView::Int(y) = date[0].view() else {
            panic!("year")
        };
        assert!(y >= 2024, "universaltime year >= 2024");
    }

    // -- universaltime_to_posixtime/1 --

    /// Reference: `erlang:universaltime_to_posixtime({{1970,1,1},{0,0,0}}) = 0`
    #[test]
    fn universaltime_to_posixtime_unix_epoch() {
        // Build {{1970,1,1},{0,0,0}}
        let dt = datetime_tuple(1970, 1, 1, 0, 0, 0);
        let result = bif_erlang_universaltime_to_posixtime_1_inner(dt).expect("ok");
        assert_eq!(result, Term::int(0), "epoch -> 0");
    }

    /// Reference: `erlang:universaltime_to_posixtime({{2023,11,14},{22,13,20}}) = 1700000000`
    #[test]
    fn universaltime_to_posixtime_known_value() {
        let dt = datetime_tuple(2023, 11, 14, 22, 13, 20);
        let result = bif_erlang_universaltime_to_posixtime_1_inner(dt).expect("ok");
        assert_eq!(result, Term::int(1700000000), "known posix value");
    }

    #[test]
    fn universaltime_to_posixtime_badarg_on_invalid() {
        // Bad month (13)
        let dt = datetime_tuple(2020, 13, 1, 0, 0, 0);
        assert!(bif_erlang_universaltime_to_posixtime_1_inner(dt).is_err());
    }

    // -- localtime_to_universaltime/1 --

    #[test]
    fn localtime_to_universaltime_1_returns_nested_tuple() {
        // Use the epoch in UTC as input (UTC == local on most CI environments,
        // but we only check the shape, not the exact value, since TZ varies).
        let dt = datetime_tuple(2024, 1, 1, 12, 0, 0);
        let result = bif_erlang_localtime_to_universaltime_1_inner(dt).expect("ok");
        let ReprView::Tuple(top) = result.view() else {
            panic!("expected tuple")
        };
        assert_eq!(top.len(), 2, "{{Date,Time}}");
        let ReprView::Tuple(date) = top[0].view() else {
            panic!()
        };
        assert_eq!(date.len(), 3);
    }

    #[test]
    fn localtime_to_universaltime_1_badarg_on_invalid() {
        let bad = Term::int(42);
        assert!(bif_erlang_localtime_to_universaltime_1_inner(bad).is_err());
    }

    // -- localtime_to_universaltime/2 --

    #[test]
    fn localtime_to_universaltime_2_returns_nested_tuple() {
        let dt = datetime_tuple(2024, 6, 15, 10, 30, 0);
        let dst = atom_term("undefined");
        let result = bif_erlang_localtime_to_universaltime_2_inner(dt, dst).expect("ok");
        let ReprView::Tuple(top) = result.view() else {
            panic!()
        };
        assert_eq!(top.len(), 2);
    }

    #[test]
    fn localtime_to_universaltime_2_badarg_on_bad_dst_hint() {
        let dt = datetime_tuple(2024, 6, 15, 10, 30, 0);
        let bad_dst = atom_term("maybe");
        assert!(bif_erlang_localtime_to_universaltime_2_inner(dt, bad_dst).is_err());
    }

    // -- civil_to_days round-trip --

    #[test]
    fn civil_to_days_epoch() {
        assert_eq!(civil_to_days(1970, 1, 1), 0);
    }

    #[test]
    fn civil_to_days_round_trip() {
        use crate::stdlib::days_to_civil_pub;
        // Spot-check a handful of known dates.
        for &(y, m, d) in &[
            (1970i64, 1u32, 1u32),
            (2023, 11, 14),
            (2000, 2, 29),  // leap year
            (1969, 12, 31), // day -1
        ] {
            let days = civil_to_days(y, m, d);
            let (ry, rm, rd) = days_to_civil_pub(days);
            assert_eq!((ry, rm, rd), (y, m, d), "round-trip for {y}-{m:02}-{d:02}");
        }
    }

    // -- is_builtin/3 --

    #[test]
    fn is_builtin_true_for_erlang_plus() {
        let m = atom_term("erlang");
        let f = atom_term("+");
        let a = int(2);
        let result = bif_erlang_is_builtin_3_inner(m, f, a).expect("ok");
        assert_eq!(atom_name(&result).as_str(), "true");
    }

    #[test]
    fn is_builtin_false_for_user_module() {
        let m = atom_term("my_module");
        let f = atom_term("foo");
        let a = int(1);
        let result = bif_erlang_is_builtin_3_inner(m, f, a).expect("ok");
        assert_eq!(atom_name(&result).as_str(), "false");
    }

    #[test]
    fn is_builtin_badarg_on_non_atom_module() {
        let m = int(42);
        let f = atom_term("foo");
        let a = int(1);
        assert!(bif_erlang_is_builtin_3_inner(m, f, a).is_err());
    }

    #[test]
    fn is_builtin_true_for_erlang_self() {
        // erlang:self/0 is in PROCESS_BIF_REGISTRY
        let m = atom_term("erlang");
        let f = atom_term("self");
        let a = int(0);
        let result = bif_erlang_is_builtin_3_inner(m, f, a).expect("ok");
        assert_eq!(atom_name(&result).as_str(), "true");
    }

    #[test]
    fn is_builtin_true_for_every_pdict_bif() {
        // OTP 29 returns true for all seven pdict BIFs (verified live
        // against the mise.toml-pinned 29.0.5). The pdict ops are served
        // by the interp intercept, but they are still BIFs in OTP's
        // bif.tab -- each needs a #[bif] registration for is_builtin/3
        // and function_exported/3 BEAM compat.
        for &(f, a) in &[
            ("get", 0),
            ("get", 1),
            ("put", 2),
            ("erase", 0),
            ("erase", 1),
            ("get_keys", 0),
            ("get_keys", 1),
        ] {
            let result = bif_erlang_is_builtin_3_inner(atom_term("erlang"), atom_term(f), int(a))
                .expect("ok");
            assert_eq!(
                atom_name(&result).as_str(),
                "true",
                "erlang:is_builtin(erlang, {f}, {a}) must be true (OTP 29 parity)"
            );
        }
    }
}
