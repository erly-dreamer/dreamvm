//! Direct Micro-Core `CoreBifRegistration` entries for OTP kernel-boot, runtime, and stdlib BIFs
//! across `os`, `re`, `zlib`, `atomics`, `counters`, `prim_buffer`, `erlang`, `erts_internal`,
//! and `code`, backed by `CompatNativeCall` (`compat_v1_shim`) and `SharedColdResourceTable`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write as _;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use adler::{Adler32, adler32_slice};
use chrono::{Datelike as _, Local, TimeZone as _, Timelike as _, Utc};
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuilt, CompatExceptionSpec, CompatNativeCall, CompatOutcome,
    CompatTermRef, CompatV1BifKind, dispatch_v1_as_core_bif,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_heap::origin_alloc::{AllocCategory as _, Binary, Code, Ets, Processes};
use dreamvm_core_word::RawWord;

use crate::checksum::{Md5Context, adler32_combine, adler32_update, crc32_bytes, crc32_combine};
use crate::prim_tty_nif::{
    impl_isatty_1, impl_isprint_1, impl_read_nif_3, impl_setlocale_1, impl_setupterm_nif_0,
    impl_sizeof_wchar_0, impl_tigetflag_nif_1, impl_tigetnum_nif_1, impl_tigetstr_nif_1,
    impl_tinfo_nif_0, impl_tputs_nif_2, impl_tty_create_1, impl_tty_encoding_1, impl_tty_init_2,
    impl_tty_is_open_2, impl_tty_select_2, impl_tty_window_size_1, impl_wcswidth_1, impl_wcwidth_1,
    impl_write_nif_2,
};
use crate::re::selected::{
    RunResult, WorkerFailure, annotate_list_conversion, decode_pattern, error_message, run_engine,
};
use crate::re::{
    BsrMode, CaptureKey, CaptureSpec, CaptureType, CompileFlags, CompiledRegex, NewlineConvention,
    RunOptions, compile_engine,
};
use crate::time_calendar::{calendar_to_posix, os_system_time_us, us_to_triple};
use crate::zlib_deflate_ffi::{DeflateFlush, DeflateInitError, DeflateStepStatus, RawDeflate};
use crate::zlib_inflate_ffi::{InflateInitError, InflateStatus, RawInflate};
use crate::zlib_mod::{EosBehavior, ZlibMode};

// ============================================================================
// Shared Helpers
// ============================================================================

static NEXT_UNIQUE_INT: AtomicI64 = AtomicI64::new(1);
static NEXT_MONO_UNIQUE: AtomicI64 = AtomicI64::new(1);
static LAST_NOW_US: AtomicI64 = AtomicI64::new(0);

pub(crate) fn flatten_iodata_ref(root: CompatTermRef<'_>) -> Option<Vec<u8>> {
    if let Some(bytes) = root.as_aligned_bytes() {
        return Some(bytes.into_owned());
    }
    if root.is_nil() {
        return Some(Vec::new());
    }
    let _ = root.list_head_tail()?;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        if let Some(bytes) = cur.as_aligned_bytes() {
            out.extend_from_slice(&bytes);
            continue;
        }
        let mut iter = cur;
        while let Some((head, tail)) = iter.list_head_tail() {
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(byte) = head.as_u64().and_then(|v| u8::try_from(v).ok()) {
                out.push(byte);
                break;
            } else if let Some(bytes) = head.as_aligned_bytes() {
                out.extend_from_slice(&bytes);
                break;
            } else if head.is_nil() {
                break;
            } else if head.list_head_tail().is_some() {
                iter = head;
            } else {
                return None;
            }
        }
        if iter.list_head_tail().is_none() && !iter.is_nil() && iter.as_aligned_bytes().is_none() {
            return None;
        }
    }
    Some(out)
}

/// Reads an Erlang string/chardata argument (for `os:getenv`, `os:putenv`, `re` charlists).
fn read_os_string(term: CompatTermRef<'_>) -> Option<String> {
    if let Some(bytes) = term.as_aligned_bytes() {
        return std::str::from_utf8(&bytes).ok().map(str::to_owned);
    }
    let cps = term
        .try_fold_list(Vec::new(), |mut acc, item| {
            let cp = item
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .and_then(char::from_u32)
                .ok_or(())?;
            acc.push(cp);
            Ok::<_, ()>(acc)
        })
        .ok()??;
    let s: String = cps.into_iter().collect();
    if s.contains('\0') { None } else { Some(s) }
}

/// Reads a regex subject or pattern (binary or Unicode/byte charlist).
fn read_re_bytes(term: CompatTermRef<'_>, unicode: bool) -> Option<Vec<u8>> {
    if let Some(bytes) = term.as_aligned_bytes() {
        return Some(bytes.into_owned());
    }
    if term.is_nil() {
        return Some(Vec::new());
    }
    if unicode {
        let mut out = String::new();
        let mut stack = vec![term];
        while let Some(cur) = stack.pop() {
            if cur.is_nil() {
                continue;
            }
            if let Some(bytes) = cur.as_aligned_bytes() {
                out.push_str(std::str::from_utf8(&bytes).ok()?);
                continue;
            }
            let (head, tail) = cur.list_head_tail()?;
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(cp) = head.as_u64().and_then(|v| u32::try_from(v).ok()) {
                out.push(char::from_u32(cp)?);
            } else {
                stack.push(head);
            }
        }
        Some(out.into_bytes())
    } else {
        flatten_iodata_ref(term)
    }
}

fn read_u32_arg(term: CompatTermRef<'_>) -> Option<u32> {
    if let Some(u) = term.as_u64() {
        return u32::try_from(u).ok();
    }
    let (neg, limbs) = term.as_integer_sign_magnitude()?;
    if neg {
        return None;
    }
    match limbs.as_slice() {
        [] => Some(0),
        [w] => u32::try_from(*w).ok(),
        _ => None,
    }
}

fn read_c_int_arg(term: CompatTermRef<'_>) -> Option<c_int> {
    term.as_i64().and_then(|v| c_int::try_from(v).ok())
}

// ============================================================================
// 1. Time, Unique Integer, & Calendar (`erlang:*`, `erts_internal:*`, `os:*`)
// ============================================================================

const NS_PER_SEC: i128 = 1_000_000_000;

/// A positive time unit in parts per second: a small integer or the
/// magnitude limbs of a bignum unit, which OTP accepts like any other integer.
enum TimeUnitHz {
    Small(i128),
    Big(Vec<u64>),
}

fn parse_time_unit(term: CompatTermRef<'_>) -> Option<TimeUnitHz> {
    if let Some(name) = term.as_atom_str() {
        return match name.as_str() {
            "second" | "seconds" => Some(TimeUnitHz::Small(1)),
            "millisecond" | "milli_seconds" => Some(TimeUnitHz::Small(1_000)),
            "microsecond" | "micro_seconds" => Some(TimeUnitHz::Small(1_000_000)),
            "nanosecond" | "nano_seconds" | "native" | "perf_counter" => {
                Some(TimeUnitHz::Small(NS_PER_SEC))
            }
            _ => None,
        };
    }
    if let Some(hz) = term.as_i64() {
        return (hz > 0).then_some(TimeUnitHz::Small(i128::from(hz)));
    }
    match term.as_integer_sign_magnitude()? {
        (false, limbs) if !limbs.is_empty() => Some(TimeUnitHz::Big(limbs)),
        _ => None,
    }
}

/// `floor(ns * unit / 10^9)`, the conversion OTP applies from native
/// nanoseconds, as sign and magnitude limbs.
fn scale_ns_to_unit(ns: i64, unit: &TimeUnitHz) -> (bool, Vec<u64>) {
    let mut product = match unit {
        TimeUnitHz::Small(hz) => {
            let hz = *hz as u128;
            vec![hz as u64, (hz >> 64) as u64]
        }
        TimeUnitHz::Big(limbs) => limbs.clone(),
    };
    limbs_mul_small(&mut product, ns.unsigned_abs());
    let rem = limbs_div_small(&mut product, NS_PER_SEC as u64);
    let negative = ns < 0;
    if negative && rem != 0 {
        limbs_add_small(&mut product, 1);
    }
    while product.last() == Some(&0) {
        product.pop();
    }
    (negative && !product.is_empty(), product)
}

fn limbs_mul_small(limbs: &mut Vec<u64>, factor: u64) {
    let mut carry = 0_u128;
    for limb in limbs.iter_mut() {
        let wide = u128::from(*limb) * u128::from(factor) + carry;
        *limb = wide as u64;
        carry = wide >> 64;
    }
    if carry != 0 {
        limbs.push(carry as u64);
    }
}

fn limbs_div_small(limbs: &mut [u64], divisor: u64) -> u64 {
    let mut rem = 0_u128;
    for limb in limbs.iter_mut().rev() {
        let wide = (rem << 64) | u128::from(*limb);
        *limb = (wide / u128::from(divisor)) as u64;
        rem = wide % u128::from(divisor);
    }
    rem as u64
}

fn limbs_add_small(limbs: &mut Vec<u64>, addend: u64) {
    let mut carry = addend;
    for limb in limbs.iter_mut() {
        let (sum, overflow) = limb.overflowing_add(carry);
        *limb = sum;
        if !overflow {
            return;
        }
        carry = 1;
    }
    limbs.push(carry);
}

/// Return `ns` converted to `unit`, as a small integer when it fits.
fn return_scaled_time<'call>(
    call: &mut CompatNativeCall<'call>,
    ns: i64,
    unit: &TimeUnitHz,
) -> CompatOutcome<'call> {
    let (negative, limbs) = scale_ns_to_unit(ns, unit);
    match limbs.as_slice() {
        [] => call.return_i64(0),
        [magnitude] if *magnitude <= i64::MAX as u64 => {
            let value = *magnitude as i64;
            call.return_i64(if negative { -value } else { value })
        }
        _ => call.return_built(|b| b.bigint_from_limbs(negative, &limbs)),
    }
}

fn monotonic_ns() -> i128 {
    dreamvm_core_heap::clock::core_monotonic_epoch()
        .elapsed()
        .as_nanos() as i128
}

fn system_ns() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

fn impl_erlang_monotonic_time_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64(monotonic_ns() as i64)
}

fn impl_erlang_monotonic_time_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(unit) = args.get(0).and_then(parse_time_unit) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_scaled_time(call, monotonic_ns() as i64, &unit)
}

fn impl_erlang_system_time_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64(system_ns() as i64)
}

fn impl_erlang_system_time_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(unit) = args.get(0).and_then(parse_time_unit) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_scaled_time(call, system_ns() as i64, &unit)
}

fn impl_erlang_time_offset_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64((system_ns() - monotonic_ns()) as i64)
}

fn impl_erlang_time_offset_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(unit) = args.get(0).and_then(parse_time_unit) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_scaled_time(call, (system_ns() - monotonic_ns()) as i64, &unit)
}

fn impl_erts_internal_time_unit_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64(1_000_000_000)
}

fn impl_erlang_unique_integer_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let v = NEXT_UNIQUE_INT.fetch_add(1, Ordering::Relaxed) - (1_i64 << 46);
    call.return_i64(v)
}

fn impl_erlang_unique_integer_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(opts) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut positive = false;
    let mut monotonic = false;
    let ok = opts
        .try_fold_list((), |(), elem| match elem.as_atom_str().as_deref() {
            Some("positive") => {
                positive = true;
                Ok(())
            }
            Some("monotonic") => {
                monotonic = true;
                Ok(())
            }
            _ => Err(()),
        })
        .ok()
        .flatten()
        .is_some();
    if !ok {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let seq = if monotonic {
        NEXT_MONO_UNIQUE.fetch_add(1, Ordering::SeqCst)
    } else {
        NEXT_UNIQUE_INT.fetch_add(1, Ordering::Relaxed)
    };
    let v = if positive { seq } else { seq - (1_i64 << 46) };
    call.return_i64(v)
}

fn impl_erlang_timestamp_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (mega, secs, micro) = us_to_triple(os_system_time_us());
    call.return_built(|b| {
        let m = b.i64(mega)?;
        let s = b.i64(secs)?;
        let u = b.i64(micro)?;
        b.tuple(&[m, s, u])
    })
}

fn impl_erlang_now_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let sample = os_system_time_us();
    let mut prev = LAST_NOW_US.load(Ordering::Relaxed);
    let chosen = loop {
        let next = sample.max(prev + 1);
        match LAST_NOW_US.compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => break next,
            Err(actual) => prev = actual,
        }
    };
    let (mega, secs, micro) = us_to_triple(chosen);
    call.return_built(|b| {
        let m = b.i64(mega)?;
        let s = b.i64(secs)?;
        let u = b.i64(micro)?;
        b.tuple(&[m, s, u])
    })
}

fn build_datetime<'call>(
    call: &mut CompatNativeCall<'call>,
    y: i64,
    mo: u32,
    d: u32,
    h: u32,
    mi: u32,
    s: u32,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        let yw = b.i64(y)?;
        let mow = b.i64(i64::from(mo))?;
        let dw = b.i64(i64::from(d))?;
        let date = b.tuple(&[yw, mow, dw])?;
        let hw = b.i64(i64::from(h))?;
        let miw = b.i64(i64::from(mi))?;
        let sw = b.i64(i64::from(s))?;
        let time = b.tuple(&[hw, miw, sw])?;
        b.tuple(&[date, time])
    })
}

fn parse_datetime_arg(term: CompatTermRef<'_>) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if term.tuple_len() != Some(2) {
        return None;
    }
    let dt = term.tuple_element(0)?;
    let tm = term.tuple_element(1)?;
    if dt.tuple_len() != Some(3) || tm.tuple_len() != Some(3) {
        return None;
    }
    let y = dt.tuple_element(0)?.as_i64()?;
    let mo = u32::try_from(dt.tuple_element(1)?.as_i64()?).ok()?;
    let d = u32::try_from(dt.tuple_element(2)?.as_i64()?).ok()?;
    let h = u32::try_from(tm.tuple_element(0)?.as_i64()?).ok()?;
    let mi = u32::try_from(tm.tuple_element(1)?.as_i64()?).ok()?;
    let s = u32::try_from(tm.tuple_element(2)?.as_i64()?).ok()?;
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some((y, mo, d, h, mi, s))
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Years ERTS's `local_to_univ` and `univ_to_local` accept: from the earliest
/// year every platform's `mktime` handles up to `INT_MAX - 1`.
const LOCAL_YEARS: std::ops::RangeInclusive<i64> = 1902..=(i32::MAX as i64 - 1);

/// Map a year onto the same day of the Gregorian 400-year cycle within the
/// range the time-zone database covers. Weekdays and leap years repeat every
/// 400 years and far-future dates follow the zone's recurring rule, as with
/// the C library's 64-bit `mktime` and `localtime_r`.
fn cycle_shift(year: i64) -> (i32, i64) {
    if year < 2400 {
        return (year as i32, 0);
    }
    let shift = (year - 2000).div_euclid(400) * 400;
    ((year - shift) as i32, shift)
}

fn naive_datetime(
    year: i32,
    mo: u32,
    d: u32,
    h: u32,
    mi: u32,
    s: u32,
) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDate::from_ymd_opt(year, mo, d)?.and_hms_opt(h, mi, s)
}

fn local_offset_at(utc: chrono::NaiveDateTime) -> i64 {
    i64::from(Local.offset_from_utc_datetime(&utc).local_minus_utc())
}

/// The zone's standard and daylight offsets during `year`, in seconds east of
/// UTC: the two offsets in force in January and in July.
fn standard_and_daylight_offsets(year: i32) -> Option<(i64, i64)> {
    let january = local_offset_at(naive_datetime(year, 1, 1, 0, 0, 0)?);
    let july = local_offset_at(naive_datetime(year, 7, 1, 0, 0, 0)?);
    Some((january.min(july), january.max(july)))
}

/// Whether the zone observes daylight time this year, the C library's
/// `daylight` flag that makes `mktime` honour a DST hint.
fn zone_has_daylight_time() -> bool {
    standard_and_daylight_offsets(Utc::now().year()).is_some_and(|(std, dst)| std != dst)
}

fn split_datetime(dt: chrono::NaiveDateTime, shift: i64) -> (i64, u32, u32, u32, u32, u32) {
    (
        i64::from(dt.year()) + shift,
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
}

/// ERTS `local_to_univ`: `mktime` with `tm_isdst` set from the hint. A hint
/// selects the zone's daylight or standard offset; without one, a skipped
/// local time takes the standard offset in force before the change and a
/// repeated local time takes its first occurrence.
fn local_to_universal(
    (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32),
    isdst: Option<bool>,
) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if !LOCAL_YEARS.contains(&y) {
        return None;
    }
    let (year, shift) = cycle_shift(y);
    let local = naive_datetime(year, mo, d, h, mi, s)?;
    let isdst = isdst.filter(|_| zone_has_daylight_time());
    let (standard, daylight) = standard_and_daylight_offsets(year)?;
    let offset = match isdst {
        Some(true) => daylight,
        Some(false) => standard,
        None => match Local.from_local_datetime(&local) {
            chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
                i64::from(t.offset().local_minus_utc())
            }
            chrono::LocalResult::None => standard,
        },
    };
    let utc = local.checked_sub_signed(chrono::TimeDelta::seconds(offset))?;
    Some(split_datetime(utc, shift))
}

/// ERTS `univ_to_local`: `localtime_r` of the universal time.
fn universal_to_local(
    (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32),
) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if !LOCAL_YEARS.contains(&y) {
        return None;
    }
    let (year, shift) = cycle_shift(y);
    let utc = naive_datetime(year, mo, d, h, mi, s)?;
    let local = utc.checked_add_signed(chrono::TimeDelta::seconds(local_offset_at(utc)))?;
    Some(split_datetime(local, shift))
}

fn impl_erlang_date_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let now = Local::now();
    call.return_built(|b| {
        let y = b.i64(i64::from(now.year()))?;
        let m = b.i64(i64::from(now.month()))?;
        let d = b.i64(i64::from(now.day()))?;
        b.tuple(&[y, m, d])
    })
}

fn impl_erlang_time_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let now = Local::now();
    call.return_built(|b| {
        let h = b.i64(i64::from(now.hour()))?;
        let m = b.i64(i64::from(now.minute()))?;
        let s = b.i64(i64::from(now.second()))?;
        b.tuple(&[h, m, s])
    })
}

fn impl_erlang_localtime_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let now = Local::now();
    build_datetime(
        call,
        i64::from(now.year()),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

fn impl_erlang_universaltime_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let now = Utc::now();
    build_datetime(
        call,
        i64::from(now.year()),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

fn impl_erlang_posixtime_to_universaltime_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(secs) = args.get(0).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(dt) = Utc.timestamp_opt(secs, 0).single() else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    build_datetime(
        call,
        i64::from(dt.year()),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
}

fn impl_erlang_universaltime_to_posixtime_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some((y, mo, d, h, mi, s)) = args.get(0).and_then(parse_datetime_arg) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_i64(calendar_to_posix(y, mo, d, h, mi, s))
}

fn impl_erlang_universaltime_to_localtime_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some((y, mo, d, h, mi, s)) = args
        .get(0)
        .and_then(parse_datetime_arg)
        .and_then(universal_to_local)
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    build_datetime(call, y, mo, d, h, mi, s)
}

fn impl_erlang_localtime_to_universaltime_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    local_to_universaltime(call, args, None)
}

fn impl_erlang_localtime_to_universaltime_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let isdst = match args.get(1).and_then(|t| t.as_atom_str()).as_deref() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some("undefined") => None,
        _ => return call.raise(CompatExceptionSpec::Badarg),
    };
    local_to_universaltime(call, args, isdst)
}

fn local_to_universaltime<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
    isdst: Option<bool>,
) -> CompatOutcome<'call> {
    let Some((y, mo, d, h, mi, s)) = args
        .get(0)
        .and_then(parse_datetime_arg)
        .and_then(|local| local_to_universal(local, isdst))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    build_datetime(call, y, mo, d, h, mi, s)
}

// ============================================================================
// 2. `os:*` BIFs
// ============================================================================

/// ERTS's native-filename form of an `os:*` environment key or value
/// (`erts_native_filename_need`, UTF-8 or Latin-1 per the VM's filename
/// encoding): a possibly deep list of non-zero code points. A top-level atom,
/// a binary, a NUL, an out-of-range code point, or an improper list is
/// `badarg`.
fn env_native_bytes(term: CompatTermRef<'_>) -> Option<Vec<u8>> {
    use dreamvm_resources::vm_settings::{NativeNameEncoding, with_current_or_fallback};
    if term.as_atom_str().is_some() {
        return None;
    }
    let latin1 = with_current_or_fallback(|settings| {
        settings.native_name_encoding() == Some(NativeNameEncoding::Latin1)
    });
    let mut out = Vec::new();
    let mut pending = vec![term];
    while let Some(list) = pending.pop() {
        // Walk one flat level; nested lists are processed after the rest of
        // this level is queued, so the output keeps the term's order.
        let mut level = Vec::new();
        list.try_fold_list((), |(), item| {
            level.push(item);
            Ok::<_, ()>(())
        })
        .ok()??;
        for item in level.into_iter().rev() {
            pending.push(item);
        }
        while let Some(item) = pending.last().copied() {
            let Some(code) = item.as_i64() else {
                break;
            };
            pending.pop();
            let code = u32::try_from(code).ok().filter(|&c| c != 0)?;
            if latin1 {
                out.push(u8::try_from(code).ok()?);
            } else {
                let ch = char::from_u32(code)?;
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    Some(out)
}

/// An environment key: a native value with no `=` in it.
fn env_key_bytes(term: CompatTermRef<'_>) -> Option<Vec<u8>> {
    env_native_bytes(term).filter(|key| !key.contains(&b'='))
}

#[cfg(unix)]
fn os_string_from_bytes(bytes: Vec<u8>) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt as _;
    std::ffi::OsString::from_vec(bytes)
}

#[cfg(not(unix))]
fn os_string_from_bytes(bytes: Vec<u8>) -> std::ffi::OsString {
    String::from_utf8_lossy(&bytes).into_owned().into()
}

/// `erts_convert_native_to_filename`: valid UTF-8 becomes its code points,
/// anything else one code point per byte.
fn env_term_chars(value: &std::ffi::OsStr) -> Vec<u32> {
    let bytes = value.as_encoded_bytes();
    match std::str::from_utf8(bytes) {
        Ok(text) => text.chars().map(u32::from).collect(),
        Err(_) => bytes.iter().map(|&b| u32::from(b)).collect(),
    }
}

fn impl_os_env_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let vars = dreamvm_resources::env_store::with_current(|env| env.snapshot());
    call.return_built(|b| {
        // ERTS conses each pair onto the result in key order, so the list
        // comes back in descending key order.
        let mut items = Vec::with_capacity(vars.len());
        for (k, v) in vars.iter().rev() {
            let kl = char_list(b, &env_term_chars(k))?;
            let vl = char_list(b, &env_term_chars(v))?;
            items.push(b.tuple(&[kl, vl])?);
        }
        b.proper_list(&items)
    })
}

fn char_list<'call>(
    b: &mut dreamvm_core_bif::compat_v1_shim::CompatNativeBuild<'_, 'call>,
    chars: &[u32],
) -> Result<CompatBuilt<'call>, dreamvm_core_bif::compat_v1_shim::CompatBuildErr> {
    let items = chars
        .iter()
        .map(|&c| b.i64(i64::from(c)))
        .collect::<Result<Vec<_>, _>>()?;
    b.proper_list(&items)
}

fn impl_os_getenv_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(key) = args.get(0).and_then(env_key_bytes) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let key = os_string_from_bytes(key);
    match dreamvm_resources::env_store::with_current(|env| env.get(&key)) {
        Some(value) => {
            let chars = env_term_chars(&value);
            call.return_built(|b| char_list(b, &chars))
        }
        None => call.return_atom_str("false"),
    }
}

fn impl_os_putenv_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(key), Some(value)) = (
        args.get(0).and_then(env_key_bytes),
        args.get(1).and_then(env_native_bytes),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let (key, value) = (os_string_from_bytes(key), os_string_from_bytes(value));
    dreamvm_resources::env_store::with_current(|env| env.put(key, value));
    call.return_atom_str("true")
}

fn impl_os_unsetenv_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(key) = args.get(0).and_then(env_key_bytes) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let key = os_string_from_bytes(key);
    dreamvm_resources::env_store::with_current(|env| env.unset(&key));
    call.return_atom_str("true")
}

fn impl_os_type_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (family, osname) = if cfg!(target_os = "macos") {
        ("unix", "darwin")
    } else if cfg!(target_os = "freebsd") {
        ("unix", "freebsd")
    } else if cfg!(windows) {
        ("win32", "nt")
    } else {
        ("unix", "linux")
    };
    call.return_built(|b| {
        let f = b.atom_str(family)?;
        let n = b.atom_str(osname)?;
        b.tuple(&[f, n])
    })
}

fn impl_os_version_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (maj, min, rel) = crate::os_info::os_version_triple();
    call.return_built(|b| {
        let a = b.i64(maj)?;
        let c = b.i64(min)?;
        let d = b.i64(rel)?;
        b.tuple(&[a, c, d])
    })
}

fn impl_os_getpid_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let pid_str = std::process::id().to_string();
    call.return_built(|b| b.string_charlist(&pid_str))
}

/// `os:set_signal/2` (`erts/emulator/beam/erl_bif_os.c::os_set_signal_2`).
///
/// OTP checks the option first and raises `badarg` with `cause => badopt`,
/// then raises plain `badarg` for a name `signalterm_to_signum`
/// (`erts/emulator/sys/unix/sys.c`) does not know.
///
/// A VM that does not own the process's OS signals answers `ok` and changes
/// nothing: OTP never raises for a valid signal on Unix, and OTP's own
/// `prim_tty_sighandler` relies on that. Such a VM receives no signals.
fn impl_os_set_signal_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    use dreamvm_os_signal::{Disposition, OsSignal};

    let disposition = match args.get(1).and_then(|t| t.as_atom_str()).as_deref() {
        Some("default") => Disposition::Default,
        Some("ignore") => Disposition::Ignore,
        Some("handle") => Disposition::Handle,
        _ => return call.raise(CompatExceptionSpec::BadOption),
    };
    let Some(signal) = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .and_then(|name| OsSignal::from_set_signal_name(&name))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match dreamvm_os_signal::set_signal(signal, disposition) {
        Ok(()) | Err(dreamvm_os_signal::SetError::NotOwner) => call.return_atom_str("ok"),
        Err(_) => call.raise(CompatExceptionSpec::Badarg),
    }
}

// ============================================================================
// 3. Checksums, Display, Memory, System Flag, & `code:*` Coverage
// ============================================================================

fn impl_erlang_md5_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(bytes) = args.get(0).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut ctx = Md5Context::new();
    ctx.feed(&bytes);
    call.return_bytes(&ctx.finalize())
}

fn impl_erlang_md5_init_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_bytes(&Md5Context::new().to_bytes())
}

fn impl_erlang_md5_update_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(mut ctx) = args
        .get(0)
        .and_then(|t| t.as_aligned_bytes())
        .and_then(|b| Md5Context::from_bytes(&b))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    ctx.feed(&data);
    call.return_bytes(&ctx.to_bytes())
}

fn impl_erlang_md5_final_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ctx) = args
        .get(0)
        .and_then(|t| t.as_aligned_bytes())
        .and_then(|b| Md5Context::from_bytes(&b))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_bytes(&ctx.finalize())
}

fn impl_erlang_crc32_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(data) = args.get(0).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(u64::from(crc32_bytes(0, &data)))
}

fn impl_erlang_crc32_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(old_crc) = args.get(0).and_then(read_u32_arg) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(u64::from(crc32_bytes(old_crc, &data)))
}

fn impl_erlang_crc32_combine_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(c1), Some(c2), Some(l2)) = (
        args.get(0).and_then(read_u32_arg),
        args.get(1).and_then(read_u32_arg),
        args.get(2).and_then(read_u32_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(u64::from(crc32_combine(c1, c2, u64::from(l2))))
}

fn impl_erlang_adler32_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(data) = args.get(0).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(u64::from(adler32_update(1, &data)))
}

fn impl_erlang_adler32_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(old_adler) = args.get(0).and_then(read_u32_arg) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(u64::from(adler32_update(old_adler, &data)))
}

fn impl_erlang_adler32_combine_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(a1), Some(a2), Some(l2)) = (
        args.get(0).and_then(read_u32_arg),
        args.get(1).and_then(read_u32_arg),
        args.get(2).and_then(read_u32_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let res = if l2 == 0 {
        a1
    } else {
        adler32_combine(a1, a2, u64::from(l2))
    };
    call.return_u64(u64::from(res))
}

fn impl_erlang_iolist_to_iovec_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(root) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if root.is_nil() {
        return call.return_built(|b| b.proper_list(&[]));
    }
    if root.as_aligned_bytes().is_some() {
        return call.return_built(|b| {
            let item = b.rehome(root)?;
            b.proper_list(&[item])
        });
    }
    let Some(bytes) = flatten_iodata_ref(root) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if bytes.is_empty() {
        call.return_built(|b| b.proper_list(&[]))
    } else {
        call.return_built(|b| {
            let bin = b.bytes(&bytes)?;
            b.proper_list(&[bin])
        })
    }
}

fn impl_erlang_is_builtin_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(m), Some(f), Some(a)) = (
        args.get(0).and_then(|t| t.as_atom_str()),
        args.get(1).and_then(|t| t.as_atom_str()),
        args.get(2).and_then(|t| t.as_i64()),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if a < 0 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let yes = u32::try_from(a)
        .ok()
        .is_some_and(|arity| crate::canonical_bifs::is_canonical_bif(&m, &f, arity));
    call.return_atom_str(if yes { "true" } else { "false" })
}

fn format_term_simple(term: CompatTermRef<'_>, depth: usize) -> String {
    if depth > 16 {
        return "...".to_owned();
    }
    if term.is_nil() {
        return "[]".to_owned();
    }
    if let Some(a) = term.as_atom_str() {
        return a;
    }
    if let Some(i) = term.as_i64() {
        return i.to_string();
    }
    if let Some(f) = term.as_f64() {
        return format!("{f:?}");
    }
    if let Some(bytes) = term.as_aligned_bytes() {
        return match std::str::from_utf8(&bytes) {
            Ok(s) => format!("<<\"{s}\">>"),
            Err(_) => format!("<<{} bytes>>", bytes.len()),
        };
    }
    if let Some(arity) = term.tuple_len() {
        let mut parts = Vec::with_capacity(arity);
        for i in 0..arity {
            if let Some(e) = term.tuple_element(i) {
                parts.push(format_term_simple(e, depth + 1));
            }
        }
        return format!("{{{}}}", parts.join(","));
    }
    if let Some(elems) = term
        .try_fold_list(Vec::new(), |mut acc, item| {
            acc.push(item);
            Ok::<_, ()>(acc)
        })
        .ok()
        .flatten()
    {
        if !elems.is_empty()
            && elems
                .iter()
                .all(|e| e.as_i64().is_some_and(|c| (32..=126).contains(&c)))
        {
            let s: String = elems
                .iter()
                .filter_map(|e| e.as_i64().map(|c| (c as u8) as char))
                .collect();
            return format!("\"{s}\"");
        }
        let parts: Vec<String> = elems
            .into_iter()
            .map(|e| format_term_simple(e, depth + 1))
            .collect();
        return format!("[{}]", parts.join(","));
    }
    "#Term".to_owned()
}

fn impl_erlang_display_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    if let Some(t) = args.get(0) {
        let line = format_term_simple(t, 0);
        let _ = writeln!(std::io::stdout(), "{line}");
    }
    call.return_atom_str("true")
}

fn impl_erlang_display_string_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(t) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(bytes) = read_re_bytes(t, true) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let _ = std::io::stdout().write_all(&bytes);
    let _ = std::io::stdout().flush();
    call.return_atom_str("true")
}

fn impl_erlang_display_string_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(dev) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if !matches!(dev.as_str(), "stdout" | "stderr") {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(t) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(bytes) = read_re_bytes(t, true) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if dev == "stderr" {
        let _ = std::io::stderr().write_all(&bytes);
        let _ = std::io::stderr().flush();
    } else {
        let _ = std::io::stdout().write_all(&bytes);
        let _ = std::io::stdout().flush();
    }
    call.return_atom_str("true")
}

fn compute_memory_pairs() -> [(&'static str, u64); 10] {
    let procs = Processes::live_bytes() as u64;
    let bin = Binary::live_bytes() as u64;
    let code = Code::live_bytes() as u64;
    let ets = Ets::live_bytes() as u64;
    let sys = code.saturating_add(ets).saturating_add(bin);
    let total = procs.saturating_add(sys);
    let maximum = (Processes::peak_bytes() as u64)
        .saturating_add(Binary::peak_bytes() as u64)
        .saturating_add(Code::peak_bytes() as u64)
        .saturating_add(Ets::peak_bytes() as u64);
    [
        ("total", total),
        ("processes", procs),
        ("processes_used", procs),
        ("system", sys),
        ("atom", 65_536),
        ("atom_used", 65_536),
        ("binary", bin),
        ("code", code),
        ("ets", ets),
        ("maximum", maximum),
    ]
}

fn impl_erlang_memory_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let pairs = compute_memory_pairs();
    call.return_built(|b| {
        let mut list = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            let ka = b.atom_str(k)?;
            let vw = b.u64(v)?;
            list.push(b.tuple(&[ka, vw])?);
        }
        b.proper_list(&list)
    })
}

fn impl_erlang_memory_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let pairs = compute_memory_pairs();
    let lookup = |name: &str| pairs.iter().find(|&&(k, _)| k == name).map(|&(_, v)| v);
    let Some(arg0) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if let Some(name) = arg0.as_atom_str() {
        let Some(val) = lookup(&name) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        return call.return_u64(val);
    }
    let Some(req_keys) = arg0
        .try_fold_list(Vec::new(), |mut acc, elem| {
            let name = elem.as_atom_str().ok_or(())?;
            let val = lookup(&name).ok_or(())?;
            acc.push((name, val));
            Ok::<_, ()>(acc)
        })
        .ok()
        .flatten()
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let mut out = Vec::with_capacity(req_keys.len());
        for (k, v) in &req_keys {
            let ka = b.atom_str(k)?;
            let vw = b.u64(*v)?;
            out.push(b.tuple(&[ka, vw])?);
        }
        b.proper_list(&out)
    })
}

fn impl_erlang_system_flag_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(flag) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match flag.as_str() {
        "backtrace_depth" => {
            let Some(d) = args.get(1).and_then(|t| t.as_i64()) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if d < 0 {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_i64(8)
        }
        "schedulers_online" => {
            let Some(n) = args.get(1).and_then(|t| t.as_i64()) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if n < 1 {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_i64(2)
        }
        "fullsweep_after" | "min_heap_size" | "min_bin_vheap_size" => {
            let Some(n) = args.get(1).and_then(|t| t.as_i64()) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if n < 0 {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_i64(233)
        }
        "system_logger" => {
            let Some(arg1) = args.get(1) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            let valid = arg1.is_pid()
                || matches!(arg1.as_atom_str().as_deref(), Some("logger" | "undefined"));
            if !valid {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("logger")
        }
        "scheduler_wall_time" => {
            let Some(b) = args.get(1).and_then(|t| t.as_atom_str()) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if !matches!(b.as_str(), "true" | "false") {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("false")
        }
        "microstate_accounting" => {
            let Some(b) = args.get(1).and_then(|t| t.as_atom_str()) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if !matches!(b.as_str(), "true" | "false" | "reset") {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("false")
        }
        "multi_scheduling" => match args.get(1).and_then(|t| t.as_atom_str()).as_deref() {
            Some("block") => call.return_atom_str("blocked"),
            Some("block_normal") => call.return_atom_str("blocked_normal"),
            Some("unblock" | "unblock_normal") => call.return_atom_str("enabled"),
            _ => call.raise(CompatExceptionSpec::Badarg),
        },
        "dirty_cpu_schedulers_online" => {
            let Some(n) = args.get(1).and_then(|t| t.as_i64()).filter(|&n| n >= 1) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            let _ = n;
            call.return_i64(2)
        }
        "outstanding_system_requests_limit" => {
            let Some(n) = args
                .get(1)
                .and_then(|t| t.as_i64())
                .filter(|&n| (1..=((1 << 27) - 1)).contains(&n))
            else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            let _ = n;
            call.return_i64(16_384)
        }
        "sequential_tracer" => {
            let Some(arg1) = args.get(1) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if !arg1.is_pid() && arg1.as_atom_str().as_deref() != Some("false") {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("false")
        }
        "reset_seq_trace" => {
            if args.get(1).and_then(|t| t.as_atom_str()).as_deref() != Some("true") {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("true")
        }
        "trace_control_word" => {
            let Some(n) = args
                .get(1)
                .and_then(|t| t.as_i64())
                .filter(|&n| (0..=i64::from(u32::MAX)).contains(&n))
            else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            let _ = n;
            call.return_i64(0)
        }
        "scheduler_bind_type" => {
            if args.get(1).and_then(|t| t.as_atom_str()).is_none() {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            call.return_atom_str("unbound")
        }
        "cpu_topology" => call.return_atom_str("undefined"),
        "time_offset" => call.return_atom_str("final"),
        _ => call.raise(CompatExceptionSpec::Badarg),
    }
}

// Native code coverage. DREAM has no native coverage substrate, so it answers as a
// pinned OTP built without `BEAMASM`: `coverage_support/0` is `false` and every other
// coverage BIF raises `badarg` (`erts/emulator/beam/erl_bif_coverage.c`:
// `code_coverage_support_0`, `code_set_coverage_mode_1`, `code_get_coverage_mode_0,1`,
// `code_get_coverage_2`, `code_reset_coverage_1`; documented in `kernel/src/code.erl`
// as "badarg if the runtime system does not support coverage"). OTP's `cover`
// module then falls back to its own instrumentation.
fn impl_code_coverage_support_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_atom_str("false")
}

fn impl_code_coverage_unsupported<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.raise(CompatExceptionSpec::Badarg)
}

/// `erl_debugger:supported/0` is `ERTS_DEBUGGER_IS_ENABLED(0)`
/// (`erts/emulator/beam/erl_debugger.c`): `true` only under `+D`. DREAM has no
/// debugger support, so it answers `false`, and every other `erl_debugger` BIF
/// raises `undef` through OTP's `nif_error(undef)` stub (`BIF_UNDEF_IF_NO_DEBUGGER_SUPPORT`).
fn impl_erl_debugger_supported_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_atom_str("false")
}

// ============================================================================
// 4. `atomics`, `counters`, & `prim_buffer` Resources
// ============================================================================

struct CoreAtomicsRes {
    signed: bool,
    cells: Box<[AtomicU64]>,
}

fn impl_erts_internal_atomics_new_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(size) = args.get(0).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(opts) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if size <= 0 || opts < 0 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Ok(len) = usize::try_from(size) else {
        return call.raise(CompatExceptionSpec::SystemLimit);
    };
    let cells: Vec<AtomicU64> = (0..len).map(|_| AtomicU64::new(0)).collect();
    let res = CoreAtomicsRes {
        signed: (opts & 1) != 0,
        cells: cells.into_boxed_slice(),
    };
    call.return_built(|b| b.resource(res))
}

fn read_atomics_val(term: CompatTermRef<'_>, signed: bool) -> Option<u64> {
    if signed {
        term.as_i64().map(|v| v as u64)
    } else {
        if let Some(u) = term.as_u64() {
            return Some(u);
        }
        let (neg, limbs) = term.as_integer_sign_magnitude()?;
        if neg {
            return None;
        }
        match limbs.as_slice() {
            [] => Some(0),
            [w] => Some(*w),
            _ => None,
        }
    }
}

fn return_atomics_val<'call>(
    call: &mut CompatNativeCall<'call>,
    raw: u64,
    signed: bool,
) -> CompatOutcome<'call> {
    if signed {
        call.return_i64(raw as i64)
    } else {
        call.return_u64(raw)
    }
}

fn impl_atomics_get_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let Some(Some((val, signed))) = args.get(0).and_then(|t| {
        t.with_resource::<CoreAtomicsRes, _>(|r| {
            r.cells
                .get(idx)
                .map(|c| (c.load(Ordering::SeqCst), r.signed))
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_atomics_val(call, val, signed)
}

fn impl_atomics_put_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let Some(val_t) = args.get(2) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let ok = args
        .get(0)
        .and_then(|t| {
            t.with_resource::<CoreAtomicsRes, _>(|r| {
                let cell = r.cells.get(idx)?;
                let v = read_atomics_val(val_t, r.signed)?;
                cell.store(v, Ordering::SeqCst);
                Some(())
            })
        })
        .flatten()
        .is_some();
    if ok {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

fn impl_atomics_add_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(incr) = args.get(2).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let ok = args
        .get(0)
        .and_then(|t| {
            t.with_resource::<CoreAtomicsRes, _>(|r| {
                let cell = r.cells.get(idx)?;
                cell.fetch_add(incr as u64, Ordering::SeqCst);
                Some(())
            })
        })
        .flatten()
        .is_some();
    if ok {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

fn impl_atomics_add_get_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(incr) = args.get(2).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let Some(Some((res, signed))) = args.get(0).and_then(|t| {
        t.with_resource::<CoreAtomicsRes, _>(|r| {
            let cell = r.cells.get(idx)?;
            let prev = cell.fetch_add(incr as u64, Ordering::SeqCst);
            Some((prev.wrapping_add(incr as u64), r.signed))
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_atomics_val(call, res, signed)
}

fn impl_atomics_exchange_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let Some(desired_t) = args.get(2) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(Some((prev, signed))) = args.get(0).and_then(|t| {
        t.with_resource::<CoreAtomicsRes, _>(|r| {
            let cell = r.cells.get(idx)?;
            let d = read_atomics_val(desired_t, r.signed)?;
            Some((cell.swap(d, Ordering::SeqCst), r.signed))
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    return_atomics_val(call, prev, signed)
}

fn impl_atomics_compare_exchange_4<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(ix) = args.get(1).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ix < 1 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let idx = (ix as usize) - 1;
    let (Some(exp_t), Some(des_t)) = (args.get(2), args.get(3)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(Some((res, signed))) = args.get(0).and_then(|t| {
        t.with_resource::<CoreAtomicsRes, _>(|r| {
            let cell = r.cells.get(idx)?;
            let exp = read_atomics_val(exp_t, r.signed)?;
            let des = read_atomics_val(des_t, r.signed)?;
            Some((
                cell.compare_exchange(exp, des, Ordering::SeqCst, Ordering::SeqCst),
                r.signed,
            ))
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(_) => call.return_atom_str("ok"),
        Err(actual) => return_atomics_val(call, actual, signed),
    }
}

fn impl_atomics_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some((len, signed)) = args
        .get(0)
        .and_then(|t| t.with_resource::<CoreAtomicsRes, _>(|r| (r.cells.len(), r.signed)))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let k_max = b.atom_str("max")?;
        let v_max = if signed {
            b.i64(i64::MAX)?
        } else {
            b.u64(u64::MAX)?
        };
        let k_mem = b.atom_str("memory")?;
        let v_mem = b.u64((len * 8 + 24) as u64)?;
        let k_min = b.atom_str("min")?;
        let v_min = if signed { b.i64(i64::MIN)? } else { b.i64(0)? };
        let k_sz = b.atom_str("size")?;
        let v_sz = b.u64(len as u64)?;
        b.map_from_pairs(&[(k_max, v_max), (k_mem, v_mem), (k_min, v_min), (k_sz, v_sz)])
    })
}

const COUNTER_WC_STRIPES: usize = 16;

#[repr(C, align(64))]
struct CounterCacheBlock([AtomicI64; 8]);

impl Default for CounterCacheBlock {
    fn default() -> Self {
        Self(core::array::from_fn(|_| AtomicI64::new(0)))
    }
}

struct CoreCountersRes {
    len: usize,
    blocks_per_stripe: usize,
    write_concurrency: bool,
    expected_tag_atom: AtomicU32,
    retired: AtomicBool,
    blocks: Box<[CounterCacheBlock]>,
}

impl CoreCountersRes {
    fn try_new(len: usize, write_concurrency: bool) -> Option<Arc<Self>> {
        let blocks_per_stripe = len.div_ceil(8);
        let num_stripes = if write_concurrency {
            COUNTER_WC_STRIPES
        } else {
            1
        };
        let total_blocks = blocks_per_stripe.checked_mul(num_stripes)?;
        let blocks: Vec<CounterCacheBlock> = (0..total_blocks)
            .map(|_| CounterCacheBlock::default())
            .collect();
        Some(Arc::new(Self {
            len,
            blocks_per_stripe,
            write_concurrency,
            expected_tag_atom: AtomicU32::new(u32::MAX),
            retired: AtomicBool::new(false),
            blocks: blocks.into_boxed_slice(),
        }))
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> Option<i64> {
        if idx >= self.len {
            return None;
        }
        let blk = idx >> 3;
        let lane = idx & 7;
        if self.write_concurrency {
            let mut sum = 0i64;
            for s in 0..COUNTER_WC_STRIPES {
                sum = sum.wrapping_add(
                    self.blocks[s * self.blocks_per_stripe + blk].0[lane].load(Ordering::Relaxed),
                );
            }
            Some(sum)
        } else {
            Some(self.blocks[blk].0[lane].load(Ordering::SeqCst))
        }
    }

    #[inline(always)]
    fn add(&self, stripe: usize, idx: usize, delta: i64) -> Option<()> {
        if idx >= self.len {
            return None;
        }
        let blk = idx >> 3;
        let lane = idx & 7;
        if self.write_concurrency {
            let s = stripe & (COUNTER_WC_STRIPES - 1);
            self.blocks[s * self.blocks_per_stripe + blk].0[lane]
                .fetch_add(delta, Ordering::Relaxed);
        } else {
            self.blocks[blk].0[lane].fetch_add(delta, Ordering::SeqCst);
        }
        Some(())
    }

    #[inline(always)]
    fn put(&self, stripe: usize, idx: usize, val: i64) -> Option<()> {
        if idx >= self.len {
            return None;
        }
        let blk = idx >> 3;
        let lane = idx & 7;
        if self.write_concurrency {
            let my_s = stripe & (COUNTER_WC_STRIPES - 1);
            let mut others = 0i64;
            for s in 0..COUNTER_WC_STRIPES {
                if s != my_s {
                    others = others.wrapping_add(
                        self.blocks[s * self.blocks_per_stripe + blk].0[lane]
                            .load(Ordering::Relaxed),
                    );
                }
            }
            self.blocks[my_s * self.blocks_per_stripe + blk].0[lane]
                .store(val.wrapping_sub(others), Ordering::Relaxed);
        } else {
            self.blocks[blk].0[lane].store(val, Ordering::SeqCst);
        }
        Some(())
    }
}

struct CountersSlot(Arc<CoreCountersRes>);

static NEXT_COUNTER_TLS_STRIPE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct CountersTlsEntry {
    table_id: usize,
    slot_idx: u32,
    generation: u32,
    tag_atom: u32,
    res: Arc<CoreCountersRes>,
}

struct CountersTlsCache {
    stripe: usize,
    entries: [Option<CountersTlsEntry>; 4],
}

impl CountersTlsCache {
    fn new() -> Self {
        Self {
            stripe: NEXT_COUNTER_TLS_STRIPE.fetch_add(1, Ordering::Relaxed)
                & (COUNTER_WC_STRIPES - 1),
            entries: [const { None }; 4],
        }
    }
}

thread_local! {
    static COUNTERS_TLS: RefCell<CountersTlsCache> = RefCell::new(CountersTlsCache::new());
}

#[inline(always)]
fn counters_arg_i64(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<i64> {
    let raw = v.raw();
    if let Some(s) = raw.as_small() {
        Some(s)
    } else {
        dreamvm_core_heap::bigint::to_i64_in_heap(&env.ctx.heap, raw)
    }
}

#[inline]
fn with_counters_fast<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_v: BifVal<'_>,
    f: impl FnOnce(&CoreCountersRes, usize) -> Option<R>,
) -> Option<R> {
    use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle};

    let (tag_atom, id) = {
        let read = env.turn_read();
        let bw = read.brand(ref_v.raw());
        if read.tuple_arity(bw) != Some(2) {
            return None;
        }
        let tag_atom = read.tuple_element_1based(bw, 1)?.raw().as_atom()?;
        let res_bw = read.tuple_element_1based(bw, 2)?;
        let id = read_cold_handle(&read, res_bw)?;
        if id.kind != ColdKind::Resource {
            return None;
        }
        (tag_atom, id)
    };

    let table_id = env.resources.table_id();
    let cache_slot = (id.slot_idx as usize ^ (id.slot_idx as usize >> 5)) & 3;

    COUNTERS_TLS.with(|cell| {
        let mut tls = cell.borrow_mut();
        let stripe = tls.stripe;
        if let Some(entry) = tls.entries[cache_slot].as_ref()
            && entry.table_id == table_id
            && entry.slot_idx == id.slot_idx
            && entry.generation == id.generation
        {
            if !entry.res.retired.load(Ordering::Relaxed) {
                if entry.tag_atom == tag_atom {
                    return f(&entry.res, stripe);
                }
                return None;
            }
            tls.entries[cache_slot] = None;
        }

        let arc =
            env.resources
                .with_resource::<CountersSlot, _>(id.slot_idx, id.generation, |s| {
                    Arc::clone(&s.0)
                })?;
        if arc.retired.load(Ordering::Acquire) {
            return None;
        }
        let cached_tag = arc.expected_tag_atom.load(Ordering::Relaxed);
        let tag_ok = if cached_tag == tag_atom {
            true
        } else {
            let expected_str = if arc.write_concurrency {
                "write_concurrency"
            } else {
                "atomics"
            };
            let matches = env.atoms.with_str(tag_atom, |s| s == expected_str) == Some(true);
            if matches {
                arc.expected_tag_atom.store(tag_atom, Ordering::Relaxed);
            }
            matches
        };
        if !tag_ok {
            return None;
        }
        let out = f(&arc, stripe);
        tls.entries[cache_slot] = Some(CountersTlsEntry {
            table_id,
            slot_idx: id.slot_idx,
            generation: id.generation,
            tag_atom,
            res: arc,
        });
        out
    })
}

fn extract_counters_ref<'call>(term: CompatTermRef<'call>) -> Option<(bool, CompatTermRef<'call>)> {
    if term.tuple_len() != Some(2) {
        return None;
    }
    let tag = term.tuple_element(0)?.as_atom_str()?;
    let wc = match tag.as_str() {
        "atomics" => false,
        "write_concurrency" => true,
        _ => return None,
    };
    Some((wc, term.tuple_element(1)?))
}

fn impl_counters_new_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(opts_t) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut write_concurrency = false;
    let opts_ok = opts_t
        .try_fold_list((), |(), elem| match elem.as_atom_str().as_deref() {
            Some("atomics") => {
                write_concurrency = false;
                Ok(())
            }
            Some("write_concurrency") => {
                write_concurrency = true;
                Ok(())
            }
            _ => Err(()),
        })
        .ok()
        .flatten()
        .is_some();
    if !opts_ok {
        return call.raise(CompatExceptionSpec::BadOption);
    }
    let Some(size) = args.get(0).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if size <= 0 {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Ok(len) = usize::try_from(size) else {
        return call.raise(CompatExceptionSpec::SystemLimit);
    };
    let Some(arc) = CoreCountersRes::try_new(len, write_concurrency) else {
        return call.raise(CompatExceptionSpec::SystemLimit);
    };
    let tag = if write_concurrency {
        "write_concurrency"
    } else {
        "atomics"
    };
    call.return_built(|b| {
        let tag_w = b.atom_str(tag)?;
        let res_w = b.resource_with_dtor(CountersSlot(arc), |any| {
            if let Some(slot) = any.downcast_ref::<CountersSlot>() {
                slot.0.retired.store(true, Ordering::Release);
            }
        })?;
        b.tuple(&[tag_w, res_w])
    })
}

fn cbif_counters_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::from_i64;

    let [ref_v, ix_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(ix) = counters_arg_i64(env, *ix_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    if ix < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let Ok(idx) = usize::try_from(ix - 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(val) = with_counters_fast(env, *ref_v, |c, _| c.get(idx)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let raw = from_i64(&mut env.ctx.heap, val);
    BifRet::ok(env.ctx.brand_raw(raw))
}

fn cbif_counters_add_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, incr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(ix), Some(incr)) = (counters_arg_i64(env, *ix_v), counters_arg_i64(env, *incr_v))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if ix < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let Ok(idx) = usize::try_from(ix - 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if with_counters_fast(env, *ref_v, |c, stripe| c.add(stripe, idx, incr)).is_some() {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_counters_sub_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, decr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(ix), Some(decr)) = (counters_arg_i64(env, *ix_v), counters_arg_i64(env, *decr_v))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if ix < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let Ok(idx) = usize::try_from(ix - 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let delta = 0i64.wrapping_sub(decr);
    if with_counters_fast(env, *ref_v, |c, stripe| c.add(stripe, idx, delta)).is_some() {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_counters_put_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(ix), Some(val)) = (counters_arg_i64(env, *ix_v), counters_arg_i64(env, *val_v))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if ix < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let Ok(idx) = usize::try_from(ix - 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if with_counters_fast(env, *ref_v, |c, stripe| c.put(stripe, idx, val)).is_some() {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn impl_counters_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some((wc, r)) = args.get(0).and_then(extract_counters_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(Some((len, mem_bytes))) = r.with_resource::<CountersSlot, _>(|s| {
        if s.0.write_concurrency != wc {
            return None;
        }
        let bytes = if wc {
            s.0.blocks.len() * 64 + 24
        } else {
            s.0.len * 8 + 24
        };
        Some((s.0.len, bytes))
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let km = b.atom_str("memory")?;
        let vm = b.u64(mem_bytes as u64)?;
        let ks = b.atom_str("size")?;
        let vs = b.u64(len as u64)?;
        if wc {
            b.map_from_pairs(&[(km, vm), (ks, vs)])
        } else {
            let kmax = b.atom_str("max")?;
            let vmax = b.i64(i64::MAX)?;
            let kmin = b.atom_str("min")?;
            let vmin = b.i64(i64::MIN)?;
            b.map_from_pairs(&[(kmax, vmax), (km, vm), (kmin, vmin), (ks, vs)])
        }
    })
}

struct CorePrimBufferRes {
    locked: AtomicBool,
    bytes: Mutex<VecDeque<u8>>,
}

fn impl_prim_buffer_new_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        b.resource(CorePrimBufferRes {
            locked: AtomicBool::new(false),
            bytes: Mutex::new(VecDeque::new()),
        })
    })
}

fn impl_prim_buffer_size_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(sz) = args.get(0).and_then(|t| {
        t.with_resource::<CorePrimBufferRes, _>(|r| {
            r.bytes.lock().unwrap_or_else(|e| e.into_inner()).len()
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_u64(sz as u64)
}

fn impl_prim_buffer_peek_head_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(head) = args.get(0).and_then(|t| {
        t.with_resource::<CorePrimBufferRes, _>(|r| {
            let mut g = r.bytes.lock().unwrap_or_else(|e| e.into_inner());
            let slice = g.make_contiguous();
            slice.to_vec()
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if head.is_empty() {
        call.raise(CompatExceptionSpec::Badarg)
    } else {
        call.return_bytes(&head)
    }
}

fn impl_prim_buffer_copying_read_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(count) = args
        .get(1)
        .and_then(|t| t.as_u64())
        .and_then(|v| usize::try_from(v).ok())
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(Some(out)) = args.get(0).and_then(|t| {
        t.with_resource::<CorePrimBufferRes, _>(|r| {
            let mut g = r.bytes.lock().unwrap_or_else(|e| e.into_inner());
            if count > g.len() {
                return None;
            }
            Some(g.drain(..count).collect::<Vec<u8>>())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_bytes(&out)
}

fn impl_prim_buffer_write_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(iovec) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let ok = args
        .get(0)
        .and_then(|t| {
            t.with_resource::<CorePrimBufferRes, _>(|r| {
                r.bytes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(&iovec);
            })
        })
        .is_some();
    if ok {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

fn impl_prim_buffer_skip_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(count) = args
        .get(1)
        .and_then(|t| t.as_u64())
        .and_then(|v| usize::try_from(v).ok())
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let ok = args
        .get(0)
        .and_then(|t| {
            t.with_resource::<CorePrimBufferRes, _>(|r| {
                let mut g = r.bytes.lock().unwrap_or_else(|e| e.into_inner());
                if count > g.len() {
                    return None;
                }
                g.drain(..count);
                Some(())
            })
        })
        .flatten()
        .is_some();
    if ok {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

fn impl_prim_buffer_find_byte_index_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(needle) = args
        .get(1)
        .and_then(|t| t.as_u64())
        .and_then(|v| u8::try_from(v).ok())
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(found) = args.get(0).and_then(|t| {
        t.with_resource::<CorePrimBufferRes, _>(|r| {
            let g = r.bytes.lock().unwrap_or_else(|e| e.into_inner());
            g.iter().position(|&b| b == needle)
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match found {
        Some(idx) => call.return_built(|b| {
            let ok = b.atom_str("ok")?;
            let pos = b.u64(idx as u64)?;
            b.tuple(&[ok, pos])
        }),
        None => call.return_atom_str("not_found"),
    }
}

fn impl_prim_buffer_try_lock_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(prev) = args.get(0).and_then(|t| {
        t.with_resource::<CorePrimBufferRes, _>(|r| r.locked.swap(true, Ordering::AcqRel))
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_atom_str(if prev { "busy" } else { "acquired" })
}

fn impl_prim_buffer_unlock_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let ok = args
        .get(0)
        .and_then(|t| {
            t.with_resource::<CorePrimBufferRes, _>(|r| r.locked.store(false, Ordering::Release))
        })
        .is_some();
    if ok {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

// ============================================================================
// 5. `re:*` Regular Expression BIFs
// ============================================================================

struct CoreRegexRes {
    program: Arc<CompiledRegex>,
}

fn parse_re_compile_opt(elem: CompatTermRef<'_>, flags: &mut CompileFlags) -> Result<bool, ()> {
    if let Some(atom) = elem.as_atom_str() {
        match atom.as_str() {
            "unicode" => flags.unicode = true,
            "anchored" => flags.anchored = true,
            "caseless" => flags.case_insensitive = true,
            "dollar_endonly" => flags.dollar_endonly = true,
            "dotall" => flags.dot_matches_new_line = true,
            "extended" => flags.ignore_whitespace = true,
            "firstline" => flags.firstline = true,
            "multiline" => flags.multi_line = true,
            "no_auto_capture" => flags.no_auto_capture = true,
            "dupnames" => flags.dupnames = true,
            "ungreedy" => flags.swap_greed = true,
            "bsr_anycrlf" => flags.bsr = BsrMode::AnyCrLf,
            "bsr_unicode" => flags.bsr = BsrMode::Unicode,
            "ucp" => flags.ucp = true,
            "never_utf" => flags.unicode = false,
            "export" => flags.export = true,
            _ => return Ok(false),
        }
        return Ok(true);
    }
    if elem.tuple_len() == Some(2)
        && elem
            .tuple_element(0)
            .is_some_and(|t| t.is_atom_str("newline"))
    {
        let nl = elem
            .tuple_element(1)
            .and_then(|t| t.as_atom_str())
            .and_then(|s| NewlineConvention::from_atom(&s))
            .ok_or(())?;
        flags.newline = nl;
        return Ok(true);
    }
    Ok(false)
}

fn parse_capture_spec(val: CompatTermRef<'_>) -> Option<CaptureSpec> {
    if let Some(a) = val.as_atom_str() {
        return match a.as_str() {
            "all" => Some(CaptureSpec::All),
            "first" => Some(CaptureSpec::First),
            "none" => Some(CaptureSpec::None),
            "all_but_first" => Some(CaptureSpec::AllButFirst),
            "all_names" => Some(CaptureSpec::AllNames),
            _ => None,
        };
    }
    let keys = val
        .try_fold_list(Vec::new(), |mut acc, item| {
            if let Some(idx) = item.as_i64() {
                if idx >= 0 {
                    acc.push(CaptureKey::Index(idx as usize));
                    return Ok(acc);
                }
                return Err(());
            }
            if let Some(a) = item.as_atom_str() {
                acc.push(CaptureKey::Name(a));
                return Ok(acc);
            }
            if let Some(s) = read_os_string(item) {
                acc.push(CaptureKey::Name(s));
                return Ok(acc);
            }
            Err(())
        })
        .ok()??;
    Some(CaptureSpec::Named(keys))
}

fn parse_re_run_options(
    opts_term: CompatTermRef<'_>,
) -> Result<(CompileFlags, RunOptions), WorkerFailure> {
    let mut cflags = CompileFlags::default();
    let mut ropts = RunOptions::default();
    let Some(elems) = opts_term
        .try_fold_list(Vec::new(), |mut acc, elem| {
            acc.push(elem);
            Ok::<_, ()>(acc)
        })
        .ok()
        .flatten()
    else {
        return Err(WorkerFailure::Badarg);
    };
    for elem in elems {
        match parse_re_compile_opt(elem, &mut cflags) {
            Ok(true) => {
                let is_anchored = elem.is_atom_str("anchored");
                let is_nl_or_bsr = elem.is_atom_str("bsr_anycrlf")
                    || elem.is_atom_str("bsr_unicode")
                    || (elem.tuple_len() == Some(2)
                        && elem
                            .tuple_element(0)
                            .is_some_and(|t| t.is_atom_str("newline")));
                if is_anchored {
                    ropts.anchored = true;
                } else if is_nl_or_bsr {
                    if elem.is_atom_str("bsr_anycrlf") {
                        ropts.bsr = Some(BsrMode::AnyCrLf);
                    } else if elem.is_atom_str("bsr_unicode") {
                        ropts.bsr = Some(BsrMode::Unicode);
                    } else {
                        ropts.newline = Some(cflags.newline);
                    }
                } else if elem.is_atom_str("export") {
                    return Err(WorkerFailure::Badopt);
                } else {
                    ropts.compile_only_opt = true;
                }
                continue;
            }
            Ok(false) => {}
            Err(()) => return Err(WorkerFailure::Badopt),
        }
        if let Some(a) = elem.as_atom_str() {
            match a.as_str() {
                "global" => ropts.global = true,
                "notbol" => ropts.notbol = true,
                "noteol" => ropts.noteol = true,
                "notempty" => ropts.notempty = true,
                "notempty_atstart" => ropts.notempty_atstart = true,
                "report_errors" => ropts.report_errors = true,
                _ => return Err(WorkerFailure::Badopt),
            }
            continue;
        }
        if elem.tuple_len() == Some(2) {
            let Some(k) = elem.tuple_element(0).and_then(|t| t.as_atom_str()) else {
                return Err(WorkerFailure::Badopt);
            };
            let v = elem.tuple_element(1).ok_or(WorkerFailure::Badopt)?;
            match k.as_str() {
                "offset" => {
                    let off = v
                        .as_i64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or(WorkerFailure::Badopt)?;
                    ropts.offset = off;
                }
                "capture" => {
                    ropts.capture_spec = parse_capture_spec(v).ok_or(WorkerFailure::Badopt)?;
                }
                "match_limit" | "match_limit_recursion" => {
                    let n = v.as_i64().ok_or(WorkerFailure::Badopt)?;
                    if n < 0 {
                        return Err(WorkerFailure::Badopt);
                    }
                }
                _ => return Err(WorkerFailure::Badopt),
            }
            continue;
        }
        if elem.tuple_len() == Some(3)
            && elem
                .tuple_element(0)
                .is_some_and(|t| t.is_atom_str("capture"))
        {
            let v1 = elem.tuple_element(1).ok_or(WorkerFailure::Badopt)?;
            let v2 = elem
                .tuple_element(2)
                .and_then(|t| t.as_atom_str())
                .ok_or(WorkerFailure::Badopt)?;
            ropts.capture_spec = parse_capture_spec(v1).ok_or(WorkerFailure::Badopt)?;
            ropts.capture_type = match v2.as_str() {
                "index" => CaptureType::Index,
                "binary" => CaptureType::Binary,
                "list" => CaptureType::List,
                _ => return Err(WorkerFailure::Badopt),
            };
            continue;
        }
        return Err(WorkerFailure::Badopt);
    }
    Ok((cflags, ropts))
}

type InspectedMp = (Arc<CompiledRegex>, i64, bool);

fn inspect_compiled_mp(pat_term: CompatTermRef<'_>) -> Option<Result<InspectedMp, ()>> {
    let arity = pat_term.tuple_len()?;
    if arity != 5 {
        return Some(Err(()));
    }
    if !pat_term
        .tuple_element(0)
        .is_some_and(|t| t.is_atom_str("re_pattern"))
    {
        return Some(Err(()));
    }
    let Some(nsub) = pat_term.tuple_element(1).and_then(|t| t.as_i64()) else {
        return Some(Err(()));
    };
    let Some(uni) = pat_term.tuple_element(2).and_then(|t| t.as_i64()) else {
        return Some(Err(()));
    };
    let Some(_crlf) = pat_term.tuple_element(3).and_then(|t| t.as_i64()) else {
        return Some(Err(()));
    };
    let Some(prog) = pat_term
        .tuple_element(4)
        .and_then(|t| t.with_resource::<CoreRegexRes, _>(|r| r.program.clone()))
    else {
        return Some(Err(()));
    };
    Some(Ok((prog, nsub, uni != 0)))
}

fn build_mp_tuple<'call>(
    call: &mut CompatNativeCall<'call>,
    program: Arc<CompiledRegex>,
    wrap_ok: bool,
) -> CompatOutcome<'call> {
    let nsub = program.engine.nsub();
    let uni = i64::from(program.flags.unicode);
    let crlf = i64::from(program.engine.crlf(program.flags.newline));
    call.return_built(|b| {
        let tag = b.atom_str("re_pattern")?;
        let ns = b.i64(nsub)?;
        let uw = b.i64(uni)?;
        let cw = b.i64(crlf)?;
        let res = b.resource(CoreRegexRes { program })?;
        let mp = b.tuple(&[tag, ns, uw, cw, res])?;
        if wrap_ok {
            let ok = b.atom_str("ok")?;
            b.tuple(&[ok, mp])
        } else {
            Ok(mp)
        }
    })
}

fn impl_re_version_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_bytes(b"fancy-regex-0.18.0 (PCRE-subset/Rust)")
}

fn impl_re_compile_common<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
    has_opts: bool,
) -> CompatOutcome<'call> {
    let mut flags = CompileFlags::default();
    if has_opts {
        let Some(opts_t) = args.get(1) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        let Some(elems) = opts_t
            .try_fold_list(Vec::new(), |mut acc, e| {
                acc.push(e);
                Ok::<_, ()>(acc)
            })
            .ok()
            .flatten()
        else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        for elem in elems {
            if !matches!(parse_re_compile_opt(elem, &mut flags), Ok(true)) {
                return call.raise(CompatExceptionSpec::BadOption);
            }
        }
    }
    let Some(pat_t) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(src_bytes) = read_re_bytes(pat_t, flags.unicode) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if flags.unicode && std::str::from_utf8(&src_bytes).is_err() {
        return call.return_built(|b| {
            let err = b.atom_str("error")?;
            let msg = b.string_charlist("UTF-8 error in pattern")?;
            let pos = b.i64(0)?;
            let inner = b.tuple(&[msg, pos])?;
            b.tuple(&[err, inner])
        });
    }
    let Ok(text) = decode_pattern(&src_bytes, flags.unicode) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match compile_engine(&text, &flags) {
        Ok(engine) => {
            if flags.export {
                let mut header = *b"re-PCRE2\0\0\0\0\0\0";
                header[13] = u8::from(flags.unicode);
                let opts_ref = args.get(1);
                return call.return_built(|b| {
                    let ok = b.atom_str("ok")?;
                    let tag = b.atom_str("re_exported_pattern")?;
                    let hdr = b.bytes(&header)?;
                    let src = b.bytes(&src_bytes)?;
                    let opts_w = match opts_ref {
                        Some(r) => b.rehome(r)?,
                        None => b.proper_list(&[])?,
                    };
                    let empty = b.bytes(&[])?;
                    let exp = b.tuple(&[tag, hdr, src, opts_w, empty])?;
                    b.tuple(&[ok, exp])
                });
            }
            build_mp_tuple(call, CompiledRegex::new(engine, text, flags), true)
        }
        Err(err) => {
            let (msg_s, pos_i) = error_message(&err);
            call.return_built(|b| {
                let err_a = b.atom_str("error")?;
                let msg = b.string_charlist(&msg_s)?;
                let pos = b.i64(pos_i)?;
                let inner = b.tuple(&[msg, pos])?;
                b.tuple(&[err_a, inner])
            })
        }
    }
}

fn impl_re_compile_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    impl_re_compile_common(call, args, false)
}

fn impl_re_compile_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    impl_re_compile_common(call, args, true)
}

fn impl_re_import_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(exp) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if exp.tuple_len() != Some(5)
        || !exp
            .tuple_element(0)
            .is_some_and(|t| t.is_atom_str("re_exported_pattern"))
    {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(src_bytes) = exp.tuple_element(2).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(opts_t) = exp.tuple_element(3) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut flags = CompileFlags::default();
    let Some(elems) = opts_t
        .try_fold_list(Vec::new(), |mut acc, e| {
            acc.push(e);
            Ok::<_, ()>(acc)
        })
        .ok()
        .flatten()
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    for elem in elems {
        if !matches!(parse_re_compile_opt(elem, &mut flags), Ok(true)) {
            return call.raise(CompatExceptionSpec::Badarg);
        }
    }
    flags.export = false;
    let Ok(text) = decode_pattern(&src_bytes, flags.unicode) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Ok(engine) = compile_engine(&text, &flags) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    build_mp_tuple(call, CompiledRegex::new(engine, text, flags), false)
}

fn impl_re_inspect_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    if !args.get(1).is_some_and(|t| t.is_atom_str("namelist")) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(Some(Ok((program, _, _)))) = args.get(0).map(inspect_compiled_mp) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let names = program.engine.sorted_names();
    call.return_built(|b| {
        let tag = b.atom_str("namelist")?;
        let mut bins = Vec::with_capacity(names.len());
        for n in &names {
            bins.push(b.bytes(n.as_bytes())?);
        }
        let list = b.proper_list(&bins)?;
        b.tuple(&[tag, list])
    })
}

fn build_capture_val<'call>(
    b: &mut CompatNativeCall<'call>,
    subject: &[u8],
    unicode: bool,
    cap: &crate::re::selected::Capture,
) -> Result<CompatBuilt<'call>, dreamvm_core_bif::compat_v1_shim::CompatBuildErr> {
    let mut builder = b.builder();
    match (cap.span, cap.ty) {
        (None, CaptureType::Index) => {
            let neg1 = builder.i64(-1)?;
            let zero = builder.i64(0)?;
            builder.tuple(&[neg1, zero])
        }
        (None, CaptureType::Binary) => builder.bytes(&[]),
        (None, CaptureType::List) => builder.proper_list(&[]),
        (Some((start, end)), CaptureType::Index) => {
            let st = builder.i64(start as i64)?;
            let ln = builder.i64((end - start) as i64)?;
            builder.tuple(&[st, ln])
        }
        (Some((start, end)), CaptureType::Binary) => builder.bytes(&subject[start..end]),
        (Some((start, end)), CaptureType::List) => {
            if let Some(fail) = cap.list_failure {
                let tag = builder.atom_str(if fail.incomplete {
                    "incomplete"
                } else {
                    "error"
                })?;
                let prefix_str = std::str::from_utf8(&subject[start..fail.valid_end]).unwrap_or("");
                let prefix = builder.string_charlist(prefix_str)?;
                let rem = builder.bytes(&subject[fail.valid_end..end])?;
                builder.tuple(&[tag, prefix, rem])
            } else if unicode {
                let s = std::str::from_utf8(&subject[start..end]).unwrap_or("");
                builder.string_charlist(s)
            } else {
                let mut cps = Vec::with_capacity(end - start);
                for &byte in &subject[start..end] {
                    cps.push(builder.i64(i64::from(byte))?);
                }
                builder.proper_list(&cps)
            }
        }
    }
}

fn run_single_or_global<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
    has_opts: bool,
    is_internal: bool,
) -> CompatOutcome<'call> {
    if is_internal {
        let valid_bool = args
            .get(3)
            .and_then(|t| t.as_atom_str())
            .is_some_and(|s| matches!(s.as_str(), "true" | "false"));
        if !valid_bool {
            return call.raise(CompatExceptionSpec::Badarg);
        }
    }
    let (mut cflags, ropts) = if has_opts {
        let Some(opts_t) = args.get(2) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        match parse_re_run_options(opts_t) {
            Ok(pair) => pair,
            Err(WorkerFailure::Badopt) => return call.raise(CompatExceptionSpec::BadOption),
            Err(_) => return call.raise(CompatExceptionSpec::Badarg),
        }
    } else {
        (CompileFlags::default(), RunOptions::default())
    };

    let Some(subj_t) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(pat_t) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };

    let compiled_program: Arc<CompiledRegex>;
    let count_cap: Option<i64>;
    let unicode_mode: bool;

    match inspect_compiled_mp(pat_t) {
        Some(Err(())) => return call.raise(CompatExceptionSpec::Badarg),
        Some(Ok((prog, nsub, uni))) => {
            if ropts.compile_only_opt
                || ropts
                    .newline
                    .is_some_and(|nl| Some(nl) != prog.engine.newline(prog.flags.newline))
                || ropts.bsr.is_some_and(|b| b != prog.flags.bsr)
            {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            compiled_program = prog;
            count_cap = Some(nsub);
            unicode_mode = uni;
        }
        None => {
            unicode_mode = cflags.unicode;
            let Some(pat_bytes) = read_re_bytes(pat_t, unicode_mode) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if unicode_mode && std::str::from_utf8(&pat_bytes).is_err() {
                return call.raise(CompatExceptionSpec::Badarg);
            }
            let Ok(text) = decode_pattern(&pat_bytes, unicode_mode) else {
                return call.raise(CompatExceptionSpec::Badarg);
            };
            if !ropts.global {
                cflags.notbol = ropts.notbol;
                cflags.noteol = ropts.noteol;
            }
            match compile_engine(&text, &cflags) {
                Ok(engine) => {
                    count_cap = None;
                    compiled_program = CompiledRegex::new(engine, text, cflags);
                }
                Err(err) if ropts.report_errors => {
                    let (msg, pos) = error_message(&err);
                    return call.return_built(|b| {
                        let e_a = b.atom_str("error")?;
                        let c_a = b.atom_str("compile")?;
                        let m_w = b.string_charlist(&msg)?;
                        let p_w = b.i64(pos)?;
                        let inner = b.tuple(&[m_w, p_w])?;
                        let comp = b.tuple(&[c_a, inner])?;
                        b.tuple(&[e_a, comp])
                    });
                }
                Err(_) => return call.raise(CompatExceptionSpec::Badarg),
            }
        }
    }

    let Some(subject) = read_re_bytes(subj_t, unicode_mode) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ropts.offset > subject.len() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let subject_str = if unicode_mode {
        let Ok(s) = std::str::from_utf8(&subject) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        Some(s)
    } else {
        None
    };

    if ropts.global && !is_internal {
        let mut all_matches: Vec<Vec<crate::re::selected::Capture>> = Vec::new();
        let mut any_match = false;
        let mut cur_offset = ropts.offset;
        let mut first_iter = true;
        loop {
            if cur_offset > subject.len() {
                break;
            }
            let mut step_opts = ropts.clone();
            step_opts.global = false;
            step_opts.offset = cur_offset;
            if !first_iter {
                step_opts.notbol = true;
            }
            // Capture group 0 span too by running a probe with First when user asked for custom spec,
            // OR extract full span via First first so we always advance exact OTP global offset!
            let mut probe_opts = step_opts.clone();
            probe_opts.capture_spec = CaptureSpec::First;
            probe_opts.capture_type = CaptureType::Index;
            let probe_res = compiled_program.with_variant(
                probe_opts.notbol,
                probe_opts.noteol,
                false,
                probe_opts.anchored,
                |eng| {
                    let Some(engine) = eng else {
                        return Ok(RunResult::Nomatch);
                    };
                    if probe_opts.notempty || probe_opts.notempty_atstart {
                        compiled_program.with_variant(
                            probe_opts.notbol,
                            probe_opts.noteol,
                            true,
                            probe_opts.anchored
                                || (probe_opts.notempty_atstart && !probe_opts.notempty),
                            |ne| {
                                run_engine(
                                    engine,
                                    ne,
                                    &subject,
                                    subject_str,
                                    unicode_mode,
                                    &probe_opts,
                                    count_cap,
                                )
                            },
                        )?
                    } else {
                        run_engine(
                            engine,
                            None,
                            &subject,
                            subject_str,
                            unicode_mode,
                            &probe_opts,
                            count_cap,
                        )
                    }
                },
            );
            let full_span = match probe_res {
                Ok(Ok(RunResult::Captures { matches, .. })) => {
                    matches.first().and_then(|v| v.first()).and_then(|c| c.span)
                }
                Ok(Ok(RunResult::Nomatch)) => break,
                _ => return call.raise(CompatExceptionSpec::Badarg),
            };
            let Some((m_start, m_end)) = full_span else {
                break;
            };
            any_match = true;
            let step_res = compiled_program.with_variant(
                step_opts.notbol,
                step_opts.noteol,
                false,
                step_opts.anchored,
                |eng| {
                    let Some(engine) = eng else {
                        return Ok(RunResult::Nomatch);
                    };
                    if step_opts.notempty || step_opts.notempty_atstart {
                        compiled_program.with_variant(
                            step_opts.notbol,
                            step_opts.noteol,
                            true,
                            step_opts.anchored
                                || (step_opts.notempty_atstart && !step_opts.notempty),
                            |ne| {
                                run_engine(
                                    engine,
                                    ne,
                                    &subject,
                                    subject_str,
                                    unicode_mode,
                                    &step_opts,
                                    count_cap,
                                )
                            },
                        )?
                    } else {
                        run_engine(
                            engine,
                            None,
                            &subject,
                            subject_str,
                            unicode_mode,
                            &step_opts,
                            count_cap,
                        )
                    }
                },
            );
            match step_res {
                Ok(Ok(mut run_res)) => {
                    annotate_list_conversion(&mut run_res, &subject, unicode_mode);
                    if let RunResult::Captures { mut matches, .. } = run_res
                        && let Some(row) = matches.pop()
                    {
                        all_matches.push(row);
                    }
                }
                _ => return call.raise(CompatExceptionSpec::Badarg),
            }
            first_iter = false;
            if m_start == m_end {
                if ropts.anchored {
                    break;
                }
                // OTP PCRE2 empty-match global step: retry nonempty+anchored at m_end, else advance 1 char!
                let mut retry_opts = step_opts;
                retry_opts.offset = m_end;
                retry_opts.notempty_atstart = true;
                let step_len = if let Some(s) = subject_str {
                    s.get(m_end..)
                        .and_then(|tail| tail.chars().next())
                        .map_or(1, char::len_utf8)
                } else {
                    1
                };
                if m_end == subject.len() {
                    break;
                }
                cur_offset = m_end + step_len;
            } else {
                cur_offset = m_end;
            }
        }
        if !any_match {
            return call.return_atom_str("nomatch");
        }
        if matches!(ropts.capture_spec, CaptureSpec::None) || all_matches.is_empty() {
            return call.return_atom_str("match");
        }
        let mut built_rows = Vec::with_capacity(all_matches.len());
        for row in &all_matches {
            let mut built_caps = Vec::with_capacity(row.len());
            for cap in row {
                let Ok(c_w) = build_capture_val(call, &subject, unicode_mode, cap) else {
                    return call.raise(CompatExceptionSpec::SystemLimit);
                };
                built_caps.push(c_w);
            }
            let Ok(row_w) = call.builder().proper_list(&built_caps) else {
                return call.raise(CompatExceptionSpec::SystemLimit);
            };
            built_rows.push(row_w);
        }
        return call.return_built(|b| {
            let m_a = b.atom_str("match")?;
            let outer = b.proper_list(&built_rows)?;
            b.tuple(&[m_a, outer])
        });
    }

    let single_res =
        compiled_program.with_variant(ropts.notbol, ropts.noteol, false, ropts.anchored, |eng| {
            let Some(engine) = eng else {
                return Ok(RunResult::Nomatch);
            };
            if ropts.notempty || ropts.notempty_atstart {
                compiled_program.with_variant(
                    ropts.notbol,
                    ropts.noteol,
                    true,
                    ropts.anchored || (ropts.notempty_atstart && !ropts.notempty),
                    |ne| {
                        run_engine(
                            engine,
                            ne,
                            &subject,
                            subject_str,
                            unicode_mode,
                            &ropts,
                            count_cap,
                        )
                    },
                )?
            } else {
                run_engine(
                    engine,
                    None,
                    &subject,
                    subject_str,
                    unicode_mode,
                    &ropts,
                    count_cap,
                )
            }
        });

    match single_res {
        Ok(Ok(RunResult::Nomatch)) => call.return_atom_str("nomatch"),
        Ok(Ok(RunResult::Match)) => call.return_atom_str("match"),
        Ok(Ok(mut run_res)) => {
            annotate_list_conversion(&mut run_res, &subject, unicode_mode);
            let RunResult::Captures { matches, .. } = run_res else {
                return call.return_atom_str("match");
            };
            let Some(row) = matches.first() else {
                return call.return_atom_str("match");
            };
            let mut built_caps = Vec::with_capacity(row.len());
            for cap in row {
                let Ok(c_w) = build_capture_val(call, &subject, unicode_mode, cap) else {
                    return call.raise(CompatExceptionSpec::SystemLimit);
                };
                built_caps.push(c_w);
            }
            call.return_built(|b| {
                let m_a = b.atom_str("match")?;
                let list = b.proper_list(&built_caps)?;
                b.tuple(&[m_a, list])
            })
        }
        _ => call.raise(CompatExceptionSpec::Badarg),
    }
}

fn impl_re_run_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    run_single_or_global(call, args, false, false)
}

fn impl_re_run_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    run_single_or_global(call, args, true, false)
}

fn impl_re_internal_run_4<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    run_single_or_global(call, args, true, true)
}

// ============================================================================
// 6. `zlib:*` Private NIFs
// ============================================================================

enum CoreZlibMode {
    Uninit,
    Deflate {
        mode: ZlibMode,
        enc: RawDeflate,
    },
    Inflate {
        dec: RawInflate,
        eos: bool,
        eos_behavior: EosBehavior,
    },
    Closed,
}

struct CoreZlibChunk {
    bytes: Vec<u8>,
    offset: usize,
}

struct CoreZlibRes {
    owner: Mutex<Option<RawWord>>,
    state: Mutex<CoreZlibMode>,
    queue: Mutex<VecDeque<CoreZlibChunk>>,
    stash: Mutex<Option<Arc<DetachedTermSlab>>>,
}

fn check_zlib_owner(res: &CoreZlibRes, caller: Option<RawWord>) -> Result<(), CompatExceptionSpec> {
    let g = res.owner.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(owner), Some(c)) = (*g, caller)
        && !owner.is_nil()
        && !c.is_nil()
        && owner != c
    {
        return Err(CompatExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    Ok(())
}

fn impl_zlib_open_nif_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let owner = call.self_pid();
    call.return_built(|b| {
        b.resource(CoreZlibRes {
            owner: Mutex::new(owner),
            state: Mutex::new(CoreZlibMode::Uninit),
            queue: Mutex::new(VecDeque::new()),
            stash: Mutex::new(None),
        })
    })
}

fn impl_zlib_close_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            *st = CoreZlibMode::Closed;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *r.stash.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_set_controller_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(new_pid) = args
        .get(1)
        .filter(|t| t.is_pid())
        .map(|t| t.bif_val().raw())
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            *r.owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(new_pid);
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_set_stash_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [z_v, term_v] = args else {
        return BifRet::err(dreamvm_core_bif::BifErr::BadArity);
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, term_v.raw()) else {
        return BifRet::err(dreamvm_core_bif::BifErr::SystemLimit);
    };
    let slab = Arc::new(slab);
    let mut out_spec = None;
    let ok = {
        let Some(id) =
            dreamvm_core_heap::cold_resources::read_cold_handle_in_heap(&env.ctx.heap, z_v.raw())
        else {
            return BifRet::err(dreamvm_core_bif::BifErr::BadArg);
        };
        let caller = (!env.self_pid.is_nil()).then_some(env.self_pid);
        env.resources
            .with_resource::<CoreZlibRes, bool>(id.slot_idx, id.generation, |r| {
                let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(&*st, CoreZlibMode::Closed) {
                    return false;
                }
                if let Err(spec) = check_zlib_owner(r, caller) {
                    out_spec = Some(spec);
                    return false;
                }
                *r.stash.lock().unwrap_or_else(|e| e.into_inner()) = Some(slab);
                true
            })
            .unwrap_or(false)
    };
    if let Some(_spec) = out_spec {
        let reason = RawWord::atom(env.atoms.intern("not_on_controlling_process"));
        return dreamvm_core_bif::compat_v1_shim::raise_cold_raw(
            dreamvm_core_bif::compat_v1_shim::ExcClass::Error,
            reason,
        );
    }
    if ok {
        BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(
            dreamvm_core_word::ATOM_OK,
        )))
    } else {
        BifRet::err(dreamvm_core_bif::BifErr::BadArg)
    }
}

fn impl_zlib_clear_stash_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            *r.stash.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_get_stash_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            Ok(r.stash.lock().unwrap_or_else(|e| e.into_inner()).clone())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(Some(slab)) => call.return_built(|b| {
            let ok = b.atom_str("ok")?;
            let v = b.rehome_slab(&slab)?;
            b.tuple(&[ok, v])
        }),
        Ok(None) => call.return_atom_str("empty"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_init_nif_6<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let (Some(level), Some(method), Some(wbits), Some(mem_lvl), Some(strategy)) = (
        args.get(1).and_then(read_c_int_arg),
        args.get(2).and_then(read_c_int_arg),
        args.get(3).and_then(read_c_int_arg),
        args.get(4).and_then(read_c_int_arg),
        args.get(5).and_then(read_c_int_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            if !matches!(&*st, CoreZlibMode::Uninit) {
                return Err(CompatExceptionSpec::ErrorName("already_initialized"));
            }
            if method != 8 {
                return Err(CompatExceptionSpec::ErrorName("stream_error"));
            }
            let mode = if wbits < 0 {
                ZlibMode::Raw
            } else if (16..32).contains(&wbits) {
                ZlibMode::Gzip
            } else {
                ZlibMode::Zlib
            };
            match RawDeflate::new(level, wbits, mem_lvl, strategy) {
                Ok(enc) => {
                    *st = CoreZlibMode::Deflate { mode, enc };
                    Ok("ok")
                }
                Err(DeflateInitError::Stream) => {
                    Err(CompatExceptionSpec::ErrorName("stream_error"))
                }
                Err(DeflateInitError::Memory) => Ok("mem_error"),
                Err(DeflateInitError::Version) => Ok("version_error"),
                Err(DeflateInitError::Other) => Ok("unknown_error"),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(atom) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_init_nif_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let (Some(wbits), Some(eos_i)) = (
        args.get(1).and_then(read_c_int_arg),
        args.get(2).and_then(read_c_int_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let eos_behavior = match eos_i {
        0 => EosBehavior::Error,
        1 => EosBehavior::Reset,
        2 => EosBehavior::Cut,
        _ => return call.raise(CompatExceptionSpec::Badarg),
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            if !matches!(&*st, CoreZlibMode::Uninit) {
                return Err(CompatExceptionSpec::ErrorName("already_initialized"));
            }
            match RawInflate::new(wbits) {
                Ok(dec) => {
                    *st = CoreZlibMode::Inflate {
                        dec,
                        eos: false,
                        eos_behavior,
                    };
                    Ok("ok")
                }
                Err(InflateInitError::Stream) => {
                    Err(CompatExceptionSpec::ErrorName("stream_error"))
                }
                Err(InflateInitError::Memory) => Ok("mem_error"),
                Err(InflateInitError::Version) => Ok("version_error"),
                Err(InflateInitError::Other) => Ok("unknown_error"),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(atom) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_enqueue_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(bytes) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            if matches!(&*st, CoreZlibMode::Uninit) {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            }
            if !bytes.is_empty() {
                r.queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(CoreZlibChunk { bytes, offset: 0 });
            }
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_nif_4<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    const CHUNK: usize = 8 * 1024;
    let caller = call.self_pid();
    let (Some(in_c), Some(out_c), Some(flush_i)) = (
        args.get(1).and_then(read_c_int_arg),
        args.get(2).and_then(read_c_int_arg),
        args.get(3).and_then(read_c_int_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if in_c != CHUNK as c_int || out_c != CHUNK as c_int {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let flush = match flush_i {
        0 => DeflateFlush::None,
        2 => DeflateFlush::Sync,
        3 => DeflateFlush::Full,
        4 => DeflateFlush::Finish,
        _ => return call.raise(CompatExceptionSpec::ErrorName("stream_error")),
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Deflate { enc, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            let mut queue = r.queue.lock().unwrap_or_else(|e| e.into_inner());
            let mut output = vec![0u8; CHUNK];
            let mut consumed = 0usize;
            let mut produced = 0usize;
            let mut status = DeflateStepStatus::Ok;
            while status == DeflateStepStatus::Ok
                && !queue.is_empty()
                && consumed < CHUNK
                && produced < CHUNK
            {
                let front = queue.front().unwrap();
                let avail = &front.bytes[front.offset..];
                let take = avail.len().min(CHUNK - consumed);
                let step = enc
                    .step(&avail[..take], &mut output[produced..], DeflateFlush::None)
                    .map_err(|_| CompatExceptionSpec::ErrorName("stream_error"))?;
                consumed += step.consumed;
                produced += step.produced;
                status = step.status;
                let fm = queue.front_mut().unwrap();
                fm.offset += step.consumed;
                if fm.offset == fm.bytes.len() {
                    queue.pop_front();
                }
                if step.consumed == 0 && step.produced == 0 {
                    break;
                }
            }
            if status == DeflateStepStatus::Ok && queue.is_empty() && produced < CHUNK {
                let step = enc
                    .step(&[], &mut output[produced..], flush)
                    .map_err(|_| CompatExceptionSpec::ErrorName("stream_error"))?;
                produced += step.produced;
                status = step.status;
            }
            let queue_rem = !queue.is_empty();
            output.truncate(produced);
            match status {
                DeflateStepStatus::StreamError => {
                    Err(CompatExceptionSpec::ErrorName("stream_error"))
                }
                DeflateStepStatus::DataError => Err(CompatExceptionSpec::ErrorName("data_error")),
                DeflateStepStatus::MemoryError => Ok(Err("mem_error")),
                DeflateStepStatus::VersionError => Ok(Err("version_error")),
                DeflateStepStatus::Errno | DeflateStepStatus::Other => Ok(Err("unknown_error")),
                _ if consumed == 0 && produced == 0 && queue_rem => {
                    Err(CompatExceptionSpec::ErrorName("data_error"))
                }
                _ => Ok(Ok((!queue_rem && produced < CHUNK, output))),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(Ok((finished, bytes))) => call.return_built(|b| {
            let tag = b.atom_str(if finished { "finished" } else { "continue" })?;
            let chunks = if bytes.is_empty() {
                b.proper_list(&[])?
            } else {
                let bin = b.bytes(&bytes)?;
                b.proper_list(&[bin])?
            };
            b.tuple(&[tag, chunks])
        }),
        Ok(Err(atom)) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_nif_4<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    const IN_CHUNK: usize = 8 * 1024;
    const OUT_CHUNK: usize = 16 * 1024;
    let caller = call.self_pid();
    let (Some(in_c), Some(out_c), Some(flush_i)) = (
        args.get(1).and_then(read_c_int_arg),
        args.get(2).and_then(read_c_int_arg),
        args.get(3).and_then(read_c_int_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if in_c != IN_CHUNK as c_int || out_c != OUT_CHUNK as c_int {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    if flush_i != 0 {
        return call.raise(CompatExceptionSpec::ErrorName("stream_error"));
    }
    enum InfOut {
        Chunk(bool, Vec<u8>),
        NeedDict(u32, Vec<u8>),
        Atom(&'static str),
    }
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Inflate {
                dec,
                eos,
                eos_behavior,
                ..
            } = &mut *st
            else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            let mut queue = r.queue.lock().unwrap_or_else(|e| e.into_inner());
            if *eos && !queue.is_empty() {
                match eos_behavior {
                    EosBehavior::Error => {
                        return Err(CompatExceptionSpec::ErrorName("data_error"));
                    }
                    EosBehavior::Reset => {
                        if dec.reset() != InflateStatus::Ok {
                            return Err(CompatExceptionSpec::ErrorName("stream_error"));
                        }
                        *eos = false;
                    }
                    EosBehavior::Cut => queue.clear(),
                }
            }
            let mut output = vec![0u8; OUT_CHUNK];
            let mut consumed = 0usize;
            let mut produced = 0usize;
            let mut status = InflateStatus::Ok;
            let mut adler = 0u32;
            while status == InflateStatus::Ok
                && !queue.is_empty()
                && consumed < IN_CHUNK
                && produced < OUT_CHUNK
            {
                let front = queue.front().unwrap();
                let avail = &front.bytes[front.offset..];
                let take = avail.len().min(IN_CHUNK - consumed);
                let step = dec
                    .step(&avail[..take], &mut output[produced..])
                    .map_err(|_| CompatExceptionSpec::ErrorName("stream_error"))?;
                consumed += step.consumed;
                produced += step.produced;
                status = step.status;
                adler = step.adler;
                let fm = queue.front_mut().unwrap();
                fm.offset += step.consumed;
                if fm.offset == fm.bytes.len() {
                    queue.pop_front();
                }
                if step.consumed == 0 && step.produced == 0 {
                    break;
                }
            }
            if status == InflateStatus::Ok && queue.is_empty() && produced < OUT_CHUNK {
                let step = dec
                    .step(&[], &mut output[produced..])
                    .map_err(|_| CompatExceptionSpec::ErrorName("stream_error"))?;
                produced += step.produced;
                status = step.status;
                adler = step.adler;
            }
            if status == InflateStatus::StreamEnd {
                *eos = true;
            }
            let queue_rem = !queue.is_empty();
            output.truncate(produced);
            match status {
                InflateStatus::StreamError => Err(CompatExceptionSpec::ErrorName("stream_error")),
                InflateStatus::DataError => Err(CompatExceptionSpec::ErrorName("data_error")),
                InflateStatus::MemoryError => Ok(InfOut::Atom("mem_error")),
                InflateStatus::VersionError => Ok(InfOut::Atom("version_error")),
                InflateStatus::Errno | InflateStatus::Other => Ok(InfOut::Atom("unknown_error")),
                _ if consumed == 0 && produced == 0 && queue_rem => {
                    Err(CompatExceptionSpec::ErrorName("data_error"))
                }
                InflateStatus::NeedDictionary => Ok(InfOut::NeedDict(adler, output)),
                _ => Ok(InfOut::Chunk(!queue_rem && produced < OUT_CHUNK, output)),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(InfOut::Chunk(finished, bytes)) => call.return_built(|b| {
            let tag = b.atom_str(if finished { "finished" } else { "continue" })?;
            let chunks = if bytes.is_empty() {
                b.proper_list(&[])?
            } else {
                let bin = b.bytes(&bytes)?;
                b.proper_list(&[bin])?
            };
            b.tuple(&[tag, chunks])
        }),
        Ok(InfOut::NeedDict(adler, bytes)) => call.return_built(|b| {
            let tag = b.atom_str("need_dictionary")?;
            let ad = b.u64(u64::from(adler))?;
            let chunks = if bytes.is_empty() {
                b.proper_list(&[])?
            } else {
                let bin = b.bytes(&bytes)?;
                b.proper_list(&[bin])?
            };
            b.tuple(&[tag, ad, chunks])
        }),
        Ok(InfOut::Atom(a)) => call.return_atom_str(a),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_end_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            if !matches!(&*st, CoreZlibMode::Deflate { .. }) {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            }
            *st = CoreZlibMode::Uninit;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_end_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Inflate { eos, .. } = &*st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            let was_eos = *eos;
            *st = CoreZlibMode::Uninit;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            if !was_eos {
                return Err(CompatExceptionSpec::ErrorName("data_error"));
            }
            Ok(())
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_reset_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Deflate { enc, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            enc.reset()
                .map_err(|_| CompatExceptionSpec::ErrorName("stream_error"))
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_reset_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Inflate { dec, eos, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *eos = false;
            if dec.reset() == InflateStatus::Ok {
                Ok(())
            } else {
                Err(CompatExceptionSpec::ErrorName("stream_error"))
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(()) => call.return_atom_str("ok"),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_set_dict_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(dict) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Deflate { mode, enc } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            match enc.set_dictionary(&dict) {
                DeflateStepStatus::Ok => {
                    let out_adler = if *mode == ZlibMode::Raw {
                        let mut a = Adler32::from_checksum(0);
                        a.write_slice(&dict);
                        a.checksum()
                    } else {
                        adler32_slice(&dict)
                    };
                    Ok(Ok(out_adler))
                }
                DeflateStepStatus::MemoryError => Ok(Err("mem_error")),
                _ => Err(CompatExceptionSpec::ErrorName("stream_error")),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(Ok(adler)) => call.return_u64(u64::from(adler)),
        Ok(Err(atom)) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_set_dict_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(dict) = args.get(1).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Inflate { dec, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            match dec.set_dictionary(&dict) {
                InflateStatus::Ok => Ok("ok"),
                InflateStatus::MemoryError => Ok("mem_error"),
                InflateStatus::DataError => Err(CompatExceptionSpec::ErrorName("data_error")),
                _ => Err(CompatExceptionSpec::ErrorName("stream_error")),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(atom) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_inflate_get_dict_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Inflate { dec, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            let mut bytes = vec![0u8; 32 * 1024];
            let window: &mut [u8; 32 * 1024] = bytes
                .as_mut_slice()
                .try_into()
                .expect("32 KiB inflate dictionary window");
            match dec.get_dictionary(window) {
                Ok(len) => {
                    bytes.truncate(len);
                    Ok(Ok(bytes))
                }
                Err(InflateStatus::MemoryError) => Ok(Err("mem_error")),
                Err(InflateStatus::DataError) => Err(CompatExceptionSpec::ErrorName("data_error")),
                Err(InflateStatus::StreamError) => {
                    Err(CompatExceptionSpec::ErrorName("stream_error"))
                }
                Err(_) => Ok(Err("unknown_error")),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(Ok(bytes)) => call.return_bytes(&bytes),
        Ok(Err(atom)) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

fn impl_zlib_deflate_params_nif_3<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let (Some(level), Some(strategy)) = (
        args.get(1).and_then(read_c_int_arg),
        args.get(2).and_then(read_c_int_arg),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::Badarg);
            }
            check_zlib_owner(r, caller)?;
            let CoreZlibMode::Deflate { enc, .. } = &mut *st else {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            };
            match enc.params(level, strategy) {
                DeflateStepStatus::Ok => Ok("ok"),
                DeflateStepStatus::Buffer => Ok("buf_error"),
                DeflateStepStatus::MemoryError => Ok("mem_error"),
                _ => Err(CompatExceptionSpec::ErrorName("stream_error")),
            }
        })
    }) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match res {
        Ok(atom) => call.return_atom_str(atom),
        Err(spec) => call.raise(spec),
    }
}

// ============================================================================
// 7. BEAM File Introspection & Preloaded Module Identity (`erts_internal`, `erlang`)
// ============================================================================

fn impl_erts_beamfile_chunk_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(beam_val) = args.raw_arg(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let chunk_range = {
        let Some(bytes) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        let Some(id_elems) = args
            .get(1)
            .and_then(|t| {
                t.try_fold_list(Vec::with_capacity(4), |mut acc, item| {
                    if acc.len() >= 4 {
                        return Err(());
                    }
                    let b = item.as_i64().and_then(|v| u8::try_from(v).ok()).ok_or(())?;
                    acc.push(b);
                    Ok(acc)
                })
                .ok()
                .flatten()
            })
            .filter(|v| v.len() == 4)
        else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        let chunk_id: [u8; 4] = [id_elems[0], id_elems[1], id_elems[2], id_elems[3]];
        let Ok(beam) = erly_beam_format::ParsedBeam::parse(&bytes) else {
            drop(bytes);
            return call.return_atom_str("undefined");
        };
        match beam.chunk(&chunk_id) {
            Some(raw) if !raw.data.is_empty() => {
                let Some(range) = bytes.subslice_range(raw.data) else {
                    let copied = raw.data.to_vec();
                    drop(bytes);
                    return call.return_bytes(&copied);
                };
                range
            }
            _ => {
                drop(bytes);
                return call.return_atom_str("undefined");
            }
        }
    };
    call.return_built(|b| {
        b.extract_otp_sub_binary(
            dreamvm_core_bif::compat_v1_shim::CompatBuilt::from_bif_val(beam_val),
            chunk_range.start,
            chunk_range.end.saturating_sub(chunk_range.start),
        )
    })
}

fn impl_erts_beamfile_module_md5_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(bytes) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match dreamvm_core_code::beam_loader::beamfile_module_md5(&bytes) {
        Ok(md5) => call.return_bytes(&md5),
        Err(_) => call.return_atom_str("undefined"),
    }
}

fn impl_erts_get_creation_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64(0)
}

fn impl_erlang_pre_loaded_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        let mut items = Vec::with_capacity(dreamvm_core_code::OTP_PRELOADED_MODULES.len());
        for &name in dreamvm_core_code::OTP_PRELOADED_MODULES {
            items.push(b.atom_str(name)?);
        }
        b.proper_list(&items)
    })
}

fn build_core_packet_value<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: crate::decode_packet::PacketValue,
    bin_raw: RawWord,
) -> Result<RawWord, dreamvm_core_bif::BifErr> {
    use crate::decode_packet::PacketValue;
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::from_i64;
    use dreamvm_core_heap::binary::{alloc_binary_raw, binary_part_signed_raw};

    match val {
        PacketValue::Atom(atom) => Ok(RawWord::atom(env.atoms.intern(atom.as_str()))),
        PacketValue::Integer(integer) => Ok(from_i64(&mut env.ctx.heap, integer)),
        PacketValue::Binary(bytes) => Ok(alloc_binary_raw(&mut env.ctx.heap, &bytes)),
        PacketValue::InputRange { start, len } => {
            let s = i64::try_from(start).map_err(|_| BifErr::BadArg)?;
            let l = i64::try_from(len).map_err(|_| BifErr::BadArg)?;
            binary_part_signed_raw(&mut env.ctx.heap, bin_raw, s, l).map_err(|_| BifErr::BadArg)
        }
        PacketValue::ByteList(bytes) => {
            let mut tail = env.ctx.brand_raw(RawWord::nil());
            for byte in bytes.into_iter().rev() {
                let head = env.ctx.brand_raw(RawWord::small(i64::from(byte)));
                tail = env.ctx.cons(head, tail);
            }
            Ok(tail.raw())
        }
        PacketValue::Tuple(fields) => {
            let mut built = Vec::with_capacity(fields.len());
            for field in fields {
                let w = build_core_packet_value(env, field, bin_raw)?;
                built.push(env.ctx.brand_raw(w));
            }
            Ok(env.ctx.tuple(&built).raw())
        }
        PacketValue::Nil => Ok(RawWord::nil()),
    }
}

fn impl_erlang_decode_packet_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use crate::decode_packet::{Options, PacketType, parse_packet};
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::to_i64_in_heap;
    use dreamvm_core_heap::binary::read_binary;

    let [type_v, bin_v, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let ptype = if let Some(a_idx) = type_v.raw().as_atom() {
        env.atoms.with_str(a_idx, PacketType::from_atom).flatten()
    } else {
        to_i64_in_heap(&env.ctx.heap, type_v.raw()).and_then(PacketType::from_int)
    };
    let Some(ptype) = ptype else {
        return BifRet::err(BifErr::BadArg);
    };

    let bin_raw = bin_v.raw();
    let parsed_opt = {
        let read = env.turn_read();
        let mut opts = Options {
            packet_size: None,
            line_length: None,
            delimiter: b'\n',
        };
        let mut cur = opts_v.raw();
        while !cur.is_nil() {
            let Some((hd, tl)) = read.as_cons(read.brand(cur)) else {
                return BifRet::err(BifErr::BadArg);
            };
            cur = tl.raw();
            if read.tuple_arity(hd) != Some(2) {
                return BifRet::err(BifErr::BadArg);
            }
            let (Some(k_w), Some(v_w)) = (
                read.tuple_element_1based(hd, 1),
                read.tuple_element_1based(hd, 2),
            ) else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(k_atom) = k_w.raw().as_atom() else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(iv) = to_i64_in_heap(&env.ctx.heap, v_w.raw()) else {
                return BifRet::err(BifErr::BadArg);
            };
            let Ok(uv) = u32::try_from(iv) else {
                return BifRet::err(BifErr::BadArg);
            };
            let ok_opt = env
                .atoms
                .with_str(k_atom, |k| match k {
                    "packet_size" => {
                        opts.packet_size = (uv != 0).then_some(uv as usize);
                        true
                    }
                    "line_length" => {
                        opts.line_length = (uv != 0).then_some(uv as usize);
                        true
                    }
                    "line_delimiter" if ptype == PacketType::Line && uv <= 255 => {
                        opts.delimiter = uv as u8;
                        true
                    }
                    _ => false,
                })
                .unwrap_or(false);
            if !ok_opt {
                return BifRet::err(BifErr::BadArg);
            }
        }
        let bview = read_binary(&read, read.brand(bin_raw));
        bview.map(|bv| parse_packet(ptype, bv.as_slice(), &opts))
    };
    let Some(pval) = parsed_opt else {
        return BifRet::err(BifErr::BadArg);
    };
    match build_core_packet_value(env, pval, bin_raw) {
        Ok(w) => BifRet::ok(env.ctx.brand_raw(w)),
        Err(e) => BifRet::err(e),
    }
}

// ============================================================================
// Inventory Registration & Link Anchor
// ============================================================================

macro_rules! register_erl_cbif {
    ($fn_ident:ident, $impl_fn:ident, $mod_name:literal, $name:literal, $arity:literal, $cost:literal, $is_pub:literal) => {
        fn $fn_ident<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Stateless($impl_fn), None)
        }

        inventory::submit! {
            CoreBifRegistration {
                module: $mod_name,
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: $is_pub,
                wants_process: false,
                func: $fn_ident,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($fn_ident)),
            }
        }
    };
}

/// [`register_erl_cbif`] for a BIF that needs the calling process's pid.
macro_rules! register_erl_process_cbif {
    ($fn_ident:ident, $impl_fn:ident, $mod_name:literal, $name:literal, $arity:literal, $cost:literal, $is_pub:literal) => {
        fn $fn_ident<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Process($impl_fn), None)
        }

        inventory::submit! {
            CoreBifRegistration {
                module: $mod_name,
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: $is_pub,
                wants_process: true,
                func: $fn_ident,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($fn_ident)),
            }
        }
    };
}

// Time & Calendar (`erlang`, `erts_internal`, `os`)
register_erl_cbif!(
    cbif_monotonic_time_0,
    impl_erlang_monotonic_time_0,
    "erlang",
    "monotonic_time",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_monotonic_time_1,
    impl_erlang_monotonic_time_1,
    "erlang",
    "monotonic_time",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_system_time_0,
    impl_erlang_system_time_0,
    "erlang",
    "system_time",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_system_time_1,
    impl_erlang_system_time_1,
    "erlang",
    "system_time",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_time_offset_0,
    impl_erlang_time_offset_0,
    "erlang",
    "time_offset",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_time_offset_1,
    impl_erlang_time_offset_1,
    "erlang",
    "time_offset",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_erts_time_unit_0,
    impl_erts_internal_time_unit_0,
    "erts_internal",
    "time_unit",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_erts_perf_unit_0,
    impl_erts_internal_time_unit_0,
    "erts_internal",
    "perf_counter_unit",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_unique_integer_0,
    impl_erlang_unique_integer_0,
    "erlang",
    "unique_integer",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_unique_integer_1,
    impl_erlang_unique_integer_1,
    "erlang",
    "unique_integer",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_timestamp_0,
    impl_erlang_timestamp_0,
    "erlang",
    "timestamp",
    0,
    1,
    true
);
register_erl_cbif!(cbif_now_0, impl_erlang_now_0, "erlang", "now", 0, 1, true);
register_erl_cbif!(
    cbif_date_0,
    impl_erlang_date_0,
    "erlang",
    "date",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_time_0,
    impl_erlang_time_0,
    "erlang",
    "time",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_localtime_0,
    impl_erlang_localtime_0,
    "erlang",
    "localtime",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_universaltime_0,
    impl_erlang_universaltime_0,
    "erlang",
    "universaltime",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_posix_to_univ_1,
    impl_erlang_posixtime_to_universaltime_1,
    "erlang",
    "posixtime_to_universaltime",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_univ_to_posix_1,
    impl_erlang_universaltime_to_posixtime_1,
    "erlang",
    "universaltime_to_posixtime",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_univ_to_local_1,
    impl_erlang_universaltime_to_localtime_1,
    "erlang",
    "universaltime_to_localtime",
    1,
    2,
    true
);
register_erl_cbif!(
    cbif_local_to_univ_1,
    impl_erlang_localtime_to_universaltime_1,
    "erlang",
    "localtime_to_universaltime",
    1,
    2,
    true
);
register_erl_cbif!(
    cbif_local_to_univ_2,
    impl_erlang_localtime_to_universaltime_2,
    "erlang",
    "localtime_to_universaltime",
    2,
    2,
    true
);

// `os`
register_erl_cbif!(
    cbif_os_system_time_0,
    impl_erlang_system_time_0,
    "os",
    "system_time",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_os_system_time_1,
    impl_erlang_system_time_1,
    "os",
    "system_time",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_os_perf_counter_0,
    impl_erlang_monotonic_time_0,
    "os",
    "perf_counter",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_os_timestamp_0,
    impl_erlang_timestamp_0,
    "os",
    "timestamp",
    0,
    1,
    true
);
register_erl_cbif!(cbif_os_env_0, impl_os_env_0, "os", "env", 0, 10, true);
register_erl_cbif!(
    cbif_os_getenv_1,
    impl_os_getenv_1,
    "os",
    "getenv",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_os_putenv_2,
    impl_os_putenv_2,
    "os",
    "putenv",
    2,
    10,
    true
);
register_erl_cbif!(
    cbif_os_unsetenv_1,
    impl_os_unsetenv_1,
    "os",
    "unsetenv",
    1,
    10,
    true
);
register_erl_cbif!(cbif_os_type_0, impl_os_type_0, "os", "type", 0, 1, true);
register_erl_cbif!(
    cbif_os_version_0,
    impl_os_version_0,
    "os",
    "version",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_os_getpid_0,
    impl_os_getpid_0,
    "os",
    "getpid",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_os_set_signal_2,
    impl_os_set_signal_2,
    "os",
    "set_signal",
    2,
    5,
    true
);

// `prim_tty` NIFs (`prim_tty_nif.rs`)
register_erl_cbif!(
    cbif_prim_tty_isatty_1,
    impl_isatty_1,
    "prim_tty",
    "isatty",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tty_create_1,
    impl_tty_create_1,
    "prim_tty",
    "tty_create",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tty_init_2,
    impl_tty_init_2,
    "prim_tty",
    "tty_init",
    2,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_setlocale_1,
    impl_setlocale_1,
    "prim_tty",
    "setlocale",
    1,
    1,
    false
);
register_erl_process_cbif!(
    cbif_prim_tty_tty_select_2,
    impl_tty_select_2,
    "prim_tty",
    "tty_select",
    2,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tty_window_size_1,
    impl_tty_window_size_1,
    "prim_tty",
    "tty_window_size",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tty_encoding_1,
    impl_tty_encoding_1,
    "prim_tty",
    "tty_encoding",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tty_is_open_2,
    impl_tty_is_open_2,
    "prim_tty",
    "tty_is_open",
    2,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_write_nif_2,
    impl_write_nif_2,
    "prim_tty",
    "write_nif",
    2,
    1,
    false
);
register_erl_process_cbif!(
    cbif_prim_tty_read_nif_3,
    impl_read_nif_3,
    "prim_tty",
    "read_nif",
    3,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_isprint_1,
    impl_isprint_1,
    "prim_tty",
    "isprint",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_wcwidth_1,
    impl_wcwidth_1,
    "prim_tty",
    "wcwidth",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_wcswidth_1,
    impl_wcswidth_1,
    "prim_tty",
    "wcswidth",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_sizeof_wchar_0,
    impl_sizeof_wchar_0,
    "prim_tty",
    "sizeof_wchar",
    0,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_setupterm_nif_0,
    impl_setupterm_nif_0,
    "prim_tty",
    "setupterm_nif",
    0,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tigetnum_nif_1,
    impl_tigetnum_nif_1,
    "prim_tty",
    "tigetnum_nif",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tigetflag_nif_1,
    impl_tigetflag_nif_1,
    "prim_tty",
    "tigetflag_nif",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tigetstr_nif_1,
    impl_tigetstr_nif_1,
    "prim_tty",
    "tigetstr_nif",
    1,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tinfo_nif_0,
    impl_tinfo_nif_0,
    "prim_tty",
    "tinfo_nif",
    0,
    1,
    false
);
register_erl_cbif!(
    cbif_prim_tty_tputs_nif_2,
    impl_tputs_nif_2,
    "prim_tty",
    "tputs_nif",
    2,
    1,
    false
);

// Checksums, IO, Memory, System Flag, `code`
register_erl_cbif!(cbif_md5_1, impl_erlang_md5_1, "erlang", "md5", 1, 10, true);
register_erl_cbif!(
    cbif_md5_init_0,
    impl_erlang_md5_init_0,
    "erlang",
    "md5_init",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_md5_update_2,
    impl_erlang_md5_update_2,
    "erlang",
    "md5_update",
    2,
    10,
    true
);
register_erl_cbif!(
    cbif_md5_final_1,
    impl_erlang_md5_final_1,
    "erlang",
    "md5_final",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_crc32_1,
    impl_erlang_crc32_1,
    "erlang",
    "crc32",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_crc32_2,
    impl_erlang_crc32_2,
    "erlang",
    "crc32",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_crc32_combine_3,
    impl_erlang_crc32_combine_3,
    "erlang",
    "crc32_combine",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_adler32_1,
    impl_erlang_adler32_1,
    "erlang",
    "adler32",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_adler32_2,
    impl_erlang_adler32_2,
    "erlang",
    "adler32",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_adler32_combine_3,
    impl_erlang_adler32_combine_3,
    "erlang",
    "adler32_combine",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_iolist_to_iovec_1,
    impl_erlang_iolist_to_iovec_1,
    "erlang",
    "iolist_to_iovec",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_is_builtin_3,
    impl_erlang_is_builtin_3,
    "erlang",
    "is_builtin",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_display_1,
    impl_erlang_display_1,
    "erlang",
    "display",
    1,
    10,
    true
);
register_erl_cbif!(
    cbif_display_string_1,
    impl_erlang_display_string_1,
    "erlang",
    "display_string",
    1,
    10,
    true
);
register_erl_cbif!(
    cbif_display_string_2,
    impl_erlang_display_string_2,
    "erlang",
    "display_string",
    2,
    10,
    true
);
register_erl_cbif!(
    cbif_memory_0,
    impl_erlang_memory_0,
    "erlang",
    "memory",
    0,
    5,
    true
);
register_erl_cbif!(
    cbif_memory_1,
    impl_erlang_memory_1,
    "erlang",
    "memory",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_system_flag_2,
    impl_erlang_system_flag_2,
    "erlang",
    "system_flag",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_code_cov_sup_0,
    impl_code_coverage_support_0,
    "code",
    "coverage_support",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_code_get_cov_0,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage_mode",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_code_get_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage_mode",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_code_set_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "set_coverage_mode",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_code_get_cov_2,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage",
    2,
    1,
    true
);
register_erl_cbif!(
    cbif_code_reset_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "reset_coverage",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_erl_debugger_supported_0,
    impl_erl_debugger_supported_0,
    "erl_debugger",
    "supported",
    0,
    1,
    true
);

// `atomics`, `counters`, `prim_buffer`
register_erl_cbif!(
    cbif_atomics_new_2,
    impl_erts_internal_atomics_new_2,
    "erts_internal",
    "atomics_new",
    2,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_get_2,
    impl_atomics_get_2,
    "atomics",
    "get",
    2,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_put_3,
    impl_atomics_put_3,
    "atomics",
    "put",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_add_3,
    impl_atomics_add_3,
    "atomics",
    "add",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_add_get_3,
    impl_atomics_add_get_3,
    "atomics",
    "add_get",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_exchange_3,
    impl_atomics_exchange_3,
    "atomics",
    "exchange",
    3,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_cmpxchg_4,
    impl_atomics_compare_exchange_4,
    "atomics",
    "compare_exchange",
    4,
    1,
    true
);
register_erl_cbif!(
    cbif_atomics_info_1,
    impl_atomics_info_1,
    "atomics",
    "info",
    1,
    1,
    true
);

register_erl_cbif!(
    cbif_counters_new_2,
    impl_counters_new_2,
    "counters",
    "new",
    2,
    1,
    true
);
inventory::submit! {
    CoreBifRegistration {
        module: "counters",
        function: "get",
        arity: 2,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_counters_get_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_counters_get_2"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "counters",
        function: "add",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_counters_add_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_counters_add_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "counters",
        function: "sub",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_counters_sub_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_counters_sub_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "counters",
        function: "put",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_counters_put_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_counters_put_3"),
    }
}
register_erl_cbif!(
    cbif_counters_info_1,
    impl_counters_info_1,
    "counters",
    "info",
    1,
    1,
    true
);

register_erl_cbif!(
    cbif_pbuf_new_0,
    impl_prim_buffer_new_0,
    "prim_buffer",
    "new",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_pbuf_size_1,
    impl_prim_buffer_size_1,
    "prim_buffer",
    "size",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_pbuf_peek_1,
    impl_prim_buffer_peek_head_1,
    "prim_buffer",
    "peek_head",
    1,
    2,
    true
);
register_erl_cbif!(
    cbif_pbuf_read_2,
    impl_prim_buffer_copying_read_2,
    "prim_buffer",
    "copying_read",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_pbuf_write_2,
    impl_prim_buffer_write_2,
    "prim_buffer",
    "write",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_pbuf_skip_2,
    impl_prim_buffer_skip_2,
    "prim_buffer",
    "skip",
    2,
    2,
    true
);
register_erl_cbif!(
    cbif_pbuf_find_2,
    impl_prim_buffer_find_byte_index_2,
    "prim_buffer",
    "find_byte_index",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_pbuf_trylock_1,
    impl_prim_buffer_try_lock_1,
    "prim_buffer",
    "try_lock",
    1,
    1,
    true
);
register_erl_cbif!(
    cbif_pbuf_unlock_1,
    impl_prim_buffer_unlock_1,
    "prim_buffer",
    "unlock",
    1,
    1,
    true
);

// `re`
register_erl_cbif!(
    cbif_re_version_0,
    impl_re_version_0,
    "re",
    "version",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_re_compile_1,
    impl_re_compile_1,
    "re",
    "compile",
    1,
    10,
    true
);
register_erl_cbif!(
    cbif_re_compile_2,
    impl_re_compile_2,
    "re",
    "compile",
    2,
    10,
    true
);
register_erl_cbif!(
    cbif_re_import_1,
    impl_re_import_1,
    "re",
    "import",
    1,
    10,
    true
);
register_erl_cbif!(cbif_re_run_2, impl_re_run_2, "re", "run", 2, 5, true);
register_erl_cbif!(cbif_re_run_3, impl_re_run_3, "re", "run", 3, 5, true);
register_erl_cbif!(
    cbif_re_internal_run_4,
    impl_re_internal_run_4,
    "re",
    "internal_run",
    4,
    5,
    true
);
register_erl_cbif!(
    cbif_re_inspect_2,
    impl_re_inspect_2,
    "re",
    "inspect",
    2,
    1,
    true
);

// `zlib` private NIFs (`setStash_nif/2` registered directly on `CoreBifEnv`)
register_erl_cbif!(
    cbif_zlib_open_0,
    impl_zlib_open_nif_0,
    "zlib",
    "open_nif",
    0,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_close_1,
    impl_zlib_close_nif_1,
    "zlib",
    "close_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_set_ctrl_2,
    impl_zlib_set_controller_nif_2,
    "zlib",
    "set_controller_nif",
    2,
    2,
    false
);
register_erl_cbif!(
    cbif_zlib_clear_stash_1,
    impl_zlib_clear_stash_nif_1,
    "zlib",
    "clearStash_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_get_stash_1,
    impl_zlib_get_stash_nif_1,
    "zlib",
    "getStash_nif",
    1,
    8,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_init_6,
    impl_zlib_deflate_init_nif_6,
    "zlib",
    "deflateInit_nif",
    6,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_init_3,
    impl_zlib_inflate_init_nif_3,
    "zlib",
    "inflateInit_nif",
    3,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_enqueue_2,
    impl_zlib_enqueue_nif_2,
    "zlib",
    "enqueue_nif",
    2,
    2,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_4,
    impl_zlib_deflate_nif_4,
    "zlib",
    "deflate_nif",
    4,
    50,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_4,
    impl_zlib_inflate_nif_4,
    "zlib",
    "inflate_nif",
    4,
    50,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_end_1,
    impl_zlib_deflate_end_nif_1,
    "zlib",
    "deflateEnd_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_end_1,
    impl_zlib_inflate_end_nif_1,
    "zlib",
    "inflateEnd_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_reset_1,
    impl_zlib_deflate_reset_nif_1,
    "zlib",
    "deflateReset_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_reset_1,
    impl_zlib_inflate_reset_nif_1,
    "zlib",
    "inflateReset_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_sdict_2,
    impl_zlib_deflate_set_dict_nif_2,
    "zlib",
    "deflateSetDictionary_nif",
    2,
    10,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_sdict_2,
    impl_zlib_inflate_set_dict_nif_2,
    "zlib",
    "inflateSetDictionary_nif",
    2,
    10,
    false
);
register_erl_cbif!(
    cbif_zlib_inflate_gdict_1,
    impl_zlib_inflate_get_dict_nif_1,
    "zlib",
    "inflateGetDictionary_nif",
    1,
    5,
    false
);
register_erl_cbif!(
    cbif_zlib_deflate_params_3,
    impl_zlib_deflate_params_nif_3,
    "zlib",
    "deflateParams_nif",
    3,
    5,
    false
);

inventory::submit! {
    CoreBifRegistration {
        module: "zlib",
        function: "setStash_nif",
        arity: 2,
        base_cost: 8,
        capability: None,
        is_public: false,
        wants_process: false,
        func: impl_zlib_set_stash_nif_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::impl_zlib_set_stash_nif_2"),
    }
}

register_erl_cbif!(
    cbif_erts_beamfile_chunk_2,
    impl_erts_beamfile_chunk_2,
    "erts_internal",
    "beamfile_chunk",
    2,
    5,
    true
);
register_erl_cbif!(
    cbif_erts_beamfile_md5_1,
    impl_erts_beamfile_module_md5_1,
    "erts_internal",
    "beamfile_module_md5",
    1,
    5,
    true
);
register_erl_cbif!(
    cbif_erts_get_creation_0,
    impl_erts_get_creation_0,
    "erts_internal",
    "get_creation",
    0,
    1,
    true
);
register_erl_cbif!(
    cbif_erlang_pre_loaded_0,
    impl_erlang_pre_loaded_0,
    "erlang",
    "pre_loaded",
    0,
    1,
    true
);

fn impl_erlang_bitstring_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::binary::{
        extract_otp_bitstring_raw, read_bits_be_u64, unwrap_bit_window_in_heap,
    };
    use dreamvm_core_word::{HDR_MATCH_CTX, HDR_SUBTAG_MASK, TAG_BOXED};

    let [bs_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let raw = bs_v.raw();
    if env
        .ctx
        .heap
        .object_tail(raw, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_MATCH_CTX)
    {
        return BifRet::err(BifErr::BadArg);
    }
    let Some((_, _, avail_bits)) = unwrap_bit_window_in_heap(&env.ctx.heap, raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let whole_len = avail_bits / 8;
    let rem_bits = avail_bits % 8;
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(whole_len).is_err() {
        return BifRet::err(BifErr::SystemLimit);
    }
    {
        let read = env.turn_read();
        let bw = read.brand(raw);
        for i in 0..whole_len {
            let Some(b) = read_bits_be_u64(&read, bw, i * 8, 8) else {
                return BifRet::err(BifErr::BadArg);
            };
            bytes.push(b as u8);
        }
    }
    let mut acc = env.ctx.brand_raw(RawWord::nil());
    if rem_bits != 0 {
        let Ok(tail_bs) =
            extract_otp_bitstring_raw(&mut env.ctx.heap, raw, whole_len * 8, rem_bits)
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let tail_val = env.ctx.brand_raw(tail_bs);
        acc = env.ctx.cons(tail_val, acc);
    }
    for &b in bytes.iter().rev() {
        let head = env.ctx.brand_raw(RawWord::small(i64::from(b)));
        acc = env.ctx.cons(head, acc);
    }
    BifRet::ok(acc)
}

fn impl_erlang_list_to_bitstring_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::binary::{
        alloc_binary_raw, alloc_sub_bin_raw, read_bits_be_u64, unwrap_bit_window_in_heap,
    };
    use dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES;
    use dreamvm_core_word::{HDR_MATCH_CTX, HDR_SUBTAG_MASK, TAG_BOXED};

    let [list_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let root = list_v.raw();
    if root.is_nil() {
        let empty = alloc_binary_raw(&mut env.ctx.heap, &[]);
        return BifRet::ok(env.ctx.brand_raw(empty));
    }

    enum Work {
        Elem(RawWord),
        Tail(RawWord),
    }

    let mut out_bytes: Vec<u8> = Vec::new();
    let mut cur_byte: u8 = 0;
    let mut cur_bits: u8 = 0;

    let mut push_bits = |val: u8, n: u8| -> Result<(), BifErr> {
        if n == 0 {
            return Ok(());
        }
        if cur_bits == 0 && n == 8 {
            if out_bytes.len() >= MAX_BS_CREATE_BYTES {
                return Err(BifErr::SystemLimit);
            }
            out_bytes.push(val);
            return Ok(());
        }
        let shifted = u16::from(val) & ((1u16 << n) - 1);
        let combined = (u16::from(cur_byte) << n) | shifted;
        let total = cur_bits + n;
        if total >= 8 {
            if out_bytes.len() >= MAX_BS_CREATE_BYTES {
                return Err(BifErr::SystemLimit);
            }
            let rem = total - 8;
            out_bytes.push((combined >> rem) as u8);
            cur_byte = if rem == 0 {
                0
            } else {
                (combined & ((1u16 << rem) - 1)) as u8
            };
            cur_bits = rem;
        } else {
            cur_byte = combined as u8;
            cur_bits = total;
        }
        Ok(())
    };

    {
        let read = env.turn_read();
        let Some((hd0, tl0)) = read.as_cons(read.brand(root)) else {
            return BifRet::err(BifErr::BadArg);
        };
        let mut stack = Vec::with_capacity(16);
        stack.push(Work::Tail(tl0.raw()));
        stack.push(Work::Elem(hd0.raw()));

        while let Some(item) = stack.pop() {
            let (w, allow_byte) = match item {
                Work::Elem(w) => (w, true),
                Work::Tail(w) => (w, false),
            };
            if w.is_nil() {
                continue;
            }
            if allow_byte && let Some(sm) = w.as_small() {
                if !(0..=255).contains(&sm) {
                    return BifRet::err(BifErr::BadArg);
                }
                if let Err(e) = push_bits(sm as u8, 8) {
                    return BifRet::err(e);
                }
                continue;
            }
            if let Some((hd, tl)) = read.as_cons(read.brand(w)) {
                stack.push(Work::Tail(tl.raw()));
                stack.push(Work::Elem(hd.raw()));
                continue;
            }
            if env
                .ctx
                .heap
                .object_tail(w, TAG_BOXED)
                .and_then(|t| t.first())
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_MATCH_CTX)
            {
                return BifRet::err(BifErr::BadArg);
            }
            let Some((_, _, avail_bits)) = unwrap_bit_window_in_heap(&env.ctx.heap, w) else {
                return BifRet::err(BifErr::BadArg);
            };
            let bw = read.brand(w);
            let whole = avail_bits / 8;
            let rem = avail_bits % 8;
            for i in 0..whole {
                let Some(b) = read_bits_be_u64(&read, bw, i * 8, 8) else {
                    return BifRet::err(BifErr::BadArg);
                };
                if let Err(e) = push_bits(b as u8, 8) {
                    return BifRet::err(e);
                }
            }
            if rem != 0 {
                let Some(bits) = read_bits_be_u64(&read, bw, whole * 8, rem) else {
                    return BifRet::err(BifErr::BadArg);
                };
                if let Err(e) = push_bits(bits as u8, rem as u8) {
                    return BifRet::err(e);
                }
            }
        }
    }

    if cur_bits == 0 {
        let bin_w = alloc_binary_raw(&mut env.ctx.heap, &out_bytes);
        BifRet::ok(env.ctx.brand_raw(bin_w))
    } else {
        if out_bytes.len() >= MAX_BS_CREATE_BYTES {
            return BifRet::err(BifErr::SystemLimit);
        }
        let whole_bytes = out_bytes.len();
        out_bytes.push(cur_byte << (8 - cur_bits));
        let orig = alloc_binary_raw(&mut env.ctx.heap, &out_bytes);
        let Ok(sub) = alloc_sub_bin_raw(&mut env.ctx.heap, cur_bits, 0, orig, 0, whole_bytes)
        else {
            return BifRet::err(BifErr::SystemLimit);
        };
        BifRet::ok(env.ctx.brand_raw(sub))
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "erlang",
        function: "bitstring_to_list",
        arity: 1,
        base_cost: 4,
        capability: None,
        is_public: true,
        wants_process: false,
        func: impl_erlang_bitstring_to_list_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::impl_erlang_bitstring_to_list_1"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "erlang",
        function: "list_to_bitstring",
        arity: 1,
        base_cost: 4,
        capability: None,
        is_public: true,
        wants_process: false,
        func: impl_erlang_list_to_bitstring_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::impl_erlang_list_to_bitstring_1"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "erlang",
        function: "decode_packet",
        arity: 3,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: false,
        func: impl_erlang_decode_packet_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::impl_erlang_decode_packet_3"),
    }
}

/// Link anchor retaining all `dreamvm-bif-erlang` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_monotonic_time_0 as *const (),
        cbif_monotonic_time_1 as *const (),
        cbif_system_time_0 as *const (),
        cbif_system_time_1 as *const (),
        cbif_time_offset_0 as *const (),
        cbif_time_offset_1 as *const (),
        cbif_erts_time_unit_0 as *const (),
        cbif_erts_perf_unit_0 as *const (),
        cbif_unique_integer_0 as *const (),
        cbif_unique_integer_1 as *const (),
        cbif_timestamp_0 as *const (),
        cbif_now_0 as *const (),
        cbif_date_0 as *const (),
        cbif_time_0 as *const (),
        cbif_localtime_0 as *const (),
        cbif_universaltime_0 as *const (),
        cbif_posix_to_univ_1 as *const (),
        cbif_univ_to_posix_1 as *const (),
        cbif_univ_to_local_1 as *const (),
        cbif_local_to_univ_1 as *const (),
        cbif_local_to_univ_2 as *const (),
        cbif_os_system_time_0 as *const (),
        cbif_os_system_time_1 as *const (),
        cbif_os_perf_counter_0 as *const (),
        cbif_os_timestamp_0 as *const (),
        cbif_os_env_0 as *const (),
        cbif_os_getenv_1 as *const (),
        cbif_os_putenv_2 as *const (),
        cbif_os_unsetenv_1 as *const (),
        cbif_os_type_0 as *const (),
        cbif_os_version_0 as *const (),
        cbif_os_getpid_0 as *const (),
        cbif_os_set_signal_2 as *const (),
        cbif_prim_tty_isatty_1 as *const (),
        cbif_prim_tty_tty_create_1 as *const (),
        cbif_prim_tty_tty_init_2 as *const (),
        cbif_prim_tty_setlocale_1 as *const (),
        cbif_prim_tty_tty_select_2 as *const (),
        cbif_prim_tty_tty_window_size_1 as *const (),
        cbif_prim_tty_tty_encoding_1 as *const (),
        cbif_prim_tty_tty_is_open_2 as *const (),
        cbif_prim_tty_write_nif_2 as *const (),
        cbif_prim_tty_read_nif_3 as *const (),
        cbif_prim_tty_isprint_1 as *const (),
        cbif_prim_tty_wcwidth_1 as *const (),
        cbif_prim_tty_wcswidth_1 as *const (),
        cbif_prim_tty_sizeof_wchar_0 as *const (),
        cbif_prim_tty_setupterm_nif_0 as *const (),
        cbif_prim_tty_tigetnum_nif_1 as *const (),
        cbif_prim_tty_tigetflag_nif_1 as *const (),
        cbif_prim_tty_tigetstr_nif_1 as *const (),
        cbif_prim_tty_tinfo_nif_0 as *const (),
        cbif_prim_tty_tputs_nif_2 as *const (),
        cbif_md5_1 as *const (),
        cbif_md5_init_0 as *const (),
        cbif_md5_update_2 as *const (),
        cbif_md5_final_1 as *const (),
        cbif_crc32_1 as *const (),
        cbif_crc32_2 as *const (),
        cbif_crc32_combine_3 as *const (),
        cbif_adler32_1 as *const (),
        cbif_adler32_2 as *const (),
        cbif_adler32_combine_3 as *const (),
        cbif_iolist_to_iovec_1 as *const (),
        cbif_is_builtin_3 as *const (),
        cbif_display_1 as *const (),
        cbif_display_string_1 as *const (),
        cbif_display_string_2 as *const (),
        cbif_memory_0 as *const (),
        cbif_memory_1 as *const (),
        cbif_system_flag_2 as *const (),
        cbif_code_cov_sup_0 as *const (),
        cbif_code_get_cov_0 as *const (),
        cbif_code_set_cov_1 as *const (),
        cbif_code_get_cov_1 as *const (),
        cbif_code_get_cov_2 as *const (),
        cbif_code_reset_cov_1 as *const (),
        cbif_erl_debugger_supported_0 as *const (),
        cbif_atomics_new_2 as *const (),
        cbif_atomics_get_2 as *const (),
        cbif_atomics_put_3 as *const (),
        cbif_atomics_add_3 as *const (),
        cbif_atomics_add_get_3 as *const (),
        cbif_atomics_exchange_3 as *const (),
        cbif_atomics_cmpxchg_4 as *const (),
        cbif_atomics_info_1 as *const (),
        cbif_counters_new_2 as *const (),
        cbif_counters_get_2 as *const (),
        cbif_counters_add_3 as *const (),
        cbif_counters_sub_3 as *const (),
        cbif_counters_put_3 as *const (),
        cbif_counters_info_1 as *const (),
        cbif_pbuf_new_0 as *const (),
        cbif_pbuf_size_1 as *const (),
        cbif_pbuf_peek_1 as *const (),
        cbif_pbuf_read_2 as *const (),
        cbif_pbuf_write_2 as *const (),
        cbif_pbuf_skip_2 as *const (),
        cbif_pbuf_find_2 as *const (),
        cbif_pbuf_trylock_1 as *const (),
        cbif_pbuf_unlock_1 as *const (),
        cbif_re_version_0 as *const (),
        cbif_re_compile_1 as *const (),
        cbif_re_compile_2 as *const (),
        cbif_re_import_1 as *const (),
        cbif_re_run_2 as *const (),
        cbif_re_run_3 as *const (),
        cbif_re_internal_run_4 as *const (),
        cbif_re_inspect_2 as *const (),
        cbif_zlib_open_0 as *const (),
        cbif_zlib_close_1 as *const (),
        cbif_zlib_set_ctrl_2 as *const (),
        cbif_zlib_clear_stash_1 as *const (),
        cbif_zlib_get_stash_1 as *const (),
        cbif_zlib_deflate_init_6 as *const (),
        cbif_zlib_inflate_init_3 as *const (),
        cbif_zlib_enqueue_2 as *const (),
        cbif_zlib_deflate_4 as *const (),
        cbif_zlib_inflate_4 as *const (),
        cbif_zlib_deflate_end_1 as *const (),
        cbif_zlib_inflate_end_1 as *const (),
        cbif_zlib_deflate_reset_1 as *const (),
        cbif_zlib_inflate_reset_1 as *const (),
        cbif_zlib_deflate_sdict_2 as *const (),
        cbif_zlib_inflate_sdict_2 as *const (),
        cbif_zlib_inflate_gdict_1 as *const (),
        cbif_zlib_deflate_params_3 as *const (),
        impl_zlib_set_stash_nif_2 as *const (),
        cbif_erts_beamfile_chunk_2 as *const (),
        cbif_erts_beamfile_md5_1 as *const (),
        cbif_erts_get_creation_0 as *const (),
        cbif_erlang_pre_loaded_0 as *const (),
        impl_erlang_bitstring_to_list_1 as *const (),
        impl_erlang_list_to_bitstring_1 as *const (),
        impl_erlang_decode_packet_3 as *const (),
    ];
    core::hint::black_box(fns).len()
        + crate::call_on_load::link_anchor()
        + crate::dist_ctrl::link_anchor()
        + crate::dreamvm_info::link_anchor()
        + crate::term_conversions::link_anchor()
}
