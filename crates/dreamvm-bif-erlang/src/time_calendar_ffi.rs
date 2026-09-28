//! Host calendar conversion matching OTP `erl_time_sup.c::local_to_univ`.
//!
//! OTP passes an explicit `tm_isdst` to `mktime`, then validates the resulting
//! UTC instant with `gmtime_r`. `chrono::Local` cannot force that flag, cannot
//! normalize a spring DST gap the same way, and rejects years that the host C
//! library accepts. These calls are confined here under ADR 0021's necessary
//! FFI exception. Every C field is initialized, the host owns no Rust memory,
//! and the returned `gmtime_r` pointer is checked before use.
#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn tzset();
    static daylight: libc::c_int;
}

/// Convert a validated local calendar to POSIX UTC seconds.
///
/// `isdst` is 1, 0, or -1 for OTP's `true`, `false`, or `undefined` hint.
pub(crate) fn local_to_utc_seconds(
    (year, month, day, hour, minute, second): (i64, u32, u32, u32, u32, u32),
    isdst: i32,
) -> Option<i64> {
    let tm_year = i32::try_from(year.checked_sub(1900)?).ok()?;
    // SAFETY: POSIX `struct tm` consists of scalar fields. All fields are
    // initialized to zero before the named calendar inputs are assigned.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    local.tm_year = tm_year;
    local.tm_mon = i32::try_from(month).ok()? - 1;
    local.tm_mday = i32::try_from(day).ok()?;
    local.tm_hour = i32::try_from(hour).ok()?;
    local.tm_min = i32::try_from(minute).ok()?;
    local.tm_sec = i32::try_from(second).ok()?;
    local.tm_isdst = isdst;

    #[cfg(target_os = "linux")]
    {
        // SAFETY: `tzset` initializes the process-global timezone table from
        // the environment as libc's `mktime` does. `daylight` is a scalar
        // exported by the same libc and is read after initialization. OTP
        // resets a forced DST hint when the timezone has no DST at all.
        unsafe {
            tzset();
            if daylight == 0 {
                local.tm_isdst = 0;
            }
        }
    }

    // SAFETY: `local` is an initialized writable `tm`; `mktime` may normalize
    // its scalar fields in place and retains no pointer to it.
    let mut clock = unsafe { libc::mktime(&mut local) };
    if clock == -1 {
        // OTP's `erl_mktime` accepts a valid epoch second -1 by retrying the
        // preceding second and checking that it maps to -2.
        local.tm_sec -= 1;
        // SAFETY: same initialized `tm` contract as the first `mktime` call.
        let retry = unsafe { libc::mktime(&mut local) };
        if retry != -2 {
            return None;
        }
        clock = -1;
    }
    // SAFETY: `clock` points to a valid `time_t`, `utc` is writable, and
    // `gmtime_r` writes only that output object. A null result is rejected.
    let mut utc: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::gmtime_r(&clock, &mut utc) }.is_null() {
        return None;
    }
    i64::try_from(clock).ok()
}
