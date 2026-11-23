//! Direct Micro-Core `CoreBifRegistration` entries for OTP kernel-boot, runtime, and stdlib BIFs
//! across `os`, `re`, `zlib`, `atomics`, `prim_buffer`, `erlang`, `erts_internal` (including the
//! `write_concurrency` backend of `counters.erl`), and `code`, backed by `CompatNativeCall` (`compat_v1_shim`) and `SharedColdResourceTable`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write as _;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adler::{Adler32, adler32_slice};
use chrono::{Datelike as _, Local, TimeZone as _, Timelike as _, Utc};
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome, CompatTermRef, CompatV1BifKind, dispatch_v1_as_core_bif,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_word::RawWord;

use crate::checksum::{Md5Context, adler32_combine, adler32_update, crc32_bytes, crc32_combine};
use crate::prim_buffer::{
    impl_prim_buffer_copying_read_2, impl_prim_buffer_find_byte_index_2, impl_prim_buffer_new_0,
    impl_prim_buffer_peek_head_1, impl_prim_buffer_size_1, impl_prim_buffer_skip_2,
    impl_prim_buffer_try_lock_1, impl_prim_buffer_unlock_1, impl_prim_buffer_write_2,
};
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

/// Streams contiguous byte slices of Erlang `iodata` into `sink` without
/// allocating a flattened `Vec<u8>`, batching list bytes into a 4 KiB stack
/// buffer. Returns `false` if `root` is not valid iodata.
fn stream_iodata_ref(root: CompatTermRef<'_>, mut sink: impl FnMut(&[u8])) -> bool {
    if let Some(bytes) = root.as_aligned_bytes() {
        sink(&bytes);
        return true;
    }
    if root.is_nil() {
        return true;
    }
    if root.list_head_tail().is_none() {
        return false;
    }
    let mut buf = [0u8; 4096];
    let mut buf_len = 0usize;
    let mut stack = Vec::new();
    let mut cur = root;
    loop {
        if cur.is_nil() {
            let Some(next) = stack.pop() else {
                break;
            };
            cur = next;
            continue;
        }
        if let Some(bytes) = cur.as_aligned_bytes() {
            if buf_len > 0 {
                sink(&buf[..buf_len]);
                buf_len = 0;
            }
            sink(&bytes);
            let Some(next) = stack.pop() else {
                break;
            };
            cur = next;
            continue;
        }
        let mut iter = cur;
        while let Some((head, tail)) = iter.list_head_tail() {
            if let Some(byte) = head.as_u64().and_then(|v| u8::try_from(v).ok()) {
                buf[buf_len] = byte;
                buf_len += 1;
                if buf_len == buf.len() {
                    sink(&buf[..buf_len]);
                    buf_len = 0;
                }
                iter = tail;
            } else if let Some(bytes) = head.as_aligned_bytes() {
                if buf_len > 0 {
                    sink(&buf[..buf_len]);
                    buf_len = 0;
                }
                sink(&bytes);
                iter = tail;
            } else if head.is_nil() {
                iter = tail;
            } else if head.list_head_tail().is_some() {
                if !tail.is_nil() {
                    stack.push(tail);
                }
                iter = head;
            } else {
                return false;
            }
        }
        if !iter.is_nil() {
            if let Some(bytes) = iter.as_aligned_bytes() {
                if buf_len > 0 {
                    sink(&buf[..buf_len]);
                    buf_len = 0;
                }
                sink(&bytes);
            } else {
                return false;
            }
        }
        let Some(next) = stack.pop() else {
            break;
        };
        cur = next;
    }
    if buf_len > 0 {
        sink(&buf[..buf_len]);
    }
    true
}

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
    i128::from(dreamvm_core_heap::clock::monotonic_time_ns())
}

fn system_ns() -> i128 {
    i128::from(dreamvm_core_heap::clock::system_time_ns())
}

fn impl_erlang_monotonic_time_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_i64(monotonic_ns() as i64)
}

/// `os:perf_counter/0`: the OS performance counter in nanoseconds
/// (`erts_sys_perf_counter`, `CLOCK_MONOTONIC` on Linux), not Erlang monotonic time.
fn impl_os_perf_counter_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    call.return_i64(
        now.tv_sec
            .saturating_mul(1_000_000_000)
            .saturating_add(now.tv_nsec),
    )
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
        dreamvm_core_heap::clock::next_monotonic_unique()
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
    let chosen = dreamvm_core_heap::clock::erlang_now_us();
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

/// ERTS `local_to_univ`: `mktime` with `tm_isdst` taken from the hint,
/// resolved against the zone the C library would read for this process.
fn local_to_universal(
    (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32),
    isdst: Option<bool>,
) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if !LOCAL_YEARS.contains(&y) {
        return None;
    }
    let local = calendar_to_posix(y, mo, d, h, mi, s);
    let utc = crate::local_zone::current_zone().local_to_utc(local, isdst);
    Some(crate::time_calendar::posix_to_calendar(utc))
}

/// ERTS `univ_to_local`: `localtime_r` of the universal time.
fn universal_to_local(
    (y, mo, d, h, mi, s): (i64, u32, u32, u32, u32, u32),
) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if !LOCAL_YEARS.contains(&y) {
        return None;
    }
    let utc = calendar_to_posix(y, mo, d, h, mi, s);
    let local = crate::local_zone::current_zone().utc_to_local(utc);
    Some(crate::time_calendar::posix_to_calendar(local))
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
    let Some(data) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut crc = 0u32;
    if !stream_iodata_ref(data, |chunk| crc = crc32_bytes(crc, chunk)) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    call.return_u64(u64::from(crc))
}

fn impl_erlang_crc32_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(old_crc) = args.get(0).and_then(read_u32_arg) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut crc = old_crc;
    if !stream_iodata_ref(data, |chunk| crc = crc32_bytes(crc, chunk)) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    call.return_u64(u64::from(crc))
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
    let Some(data) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut adler = 1u32;
    if !stream_iodata_ref(data, |chunk| adler = adler32_update(adler, chunk)) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    call.return_u64(u64::from(adler))
}

fn impl_erlang_adler32_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(old_adler) = args.get(0).and_then(read_u32_arg) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut adler = old_adler;
    if !stream_iodata_ref(data, |chunk| adler = adler32_update(adler, chunk)) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    call.return_u64(u64::from(adler))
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

fn impl_erlang_display_string_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(t) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    // `display_string/1` is `display_string(stderr, String)` (erlang.erl).
    display_string(call, DisplayDevice::Stderr, None, t)
}

/// `erlang:display_string/2` (`display_string_2` in `bif.c`).
///
/// The device is checked first, and `stdin`, which injects the bytes as terminal
/// input with TIOCSTI, opens `/dev/tty` before the string is looked at. A
/// string is a binary of whole bytes, written as is, or a proper list of Unicode
/// scalars, written as UTF-8. Interrupted and blocked writes are retried; any
/// other host failure raises `badarg` with its POSIX name as the error cause.
fn impl_erlang_display_string_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let device = match args.get(0).and_then(|t| t.as_atom_str()).as_deref() {
        Some("stdout") => DisplayDevice::Stdout,
        Some("stderr") => DisplayDevice::Stderr,
        Some("stdin") if crate::display_string_ffi::SUPPORTED => DisplayDevice::Stdin,
        _ => return call.raise(CompatExceptionSpec::Badarg),
    };
    let terminal = if matches!(device, DisplayDevice::Stdin) {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
        {
            Ok(file) => Some(file),
            Err(error) => {
                let _ = write!(
                    std::io::stderr(),
                    "failed to open /dev/tty ({})\r\n",
                    display_error_text(&error)
                );
                return display_failure(call, &error);
            }
        }
    } else {
        None
    };
    let Some(t) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    display_string(call, device, terminal, t)
}

#[derive(Clone, Copy)]
enum DisplayDevice {
    Stdout,
    Stderr,
    Stdin,
}

fn display_string<'call>(
    call: &mut CompatNativeCall<'call>,
    device: DisplayDevice,
    terminal: Option<std::fs::File>,
    string: CompatTermRef<'_>,
) -> CompatOutcome<'call> {
    let Some(bytes) = display_string_bytes(string) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let written = match (device, terminal) {
        (DisplayDevice::Stdout, _) => write_display_string(std::io::stdout(), &bytes),
        (DisplayDevice::Stderr, _) => write_display_string(std::io::stderr(), &bytes),
        (DisplayDevice::Stdin, Some(terminal)) => {
            let result = crate::display_string_ffi::inject(&terminal, &bytes);
            if let Err(error) = &result {
                let _ = write!(
                    std::io::stderr(),
                    "failed to write to /proc/self/fd/0 ({})\r\n\
to solve this you may need to enable legacy tiocsti\r\n\
  sudo sysctl -w dev.tty.legacy_tiocsti=1\r\n",
                    display_error_text(error)
                );
            }
            result
        }
        (DisplayDevice::Stdin, None) => return call.raise(CompatExceptionSpec::Badarg),
    };
    match written {
        Ok(()) => call.return_atom_str("true"),
        Err(error) => display_failure(call, &error),
    }
}

/// The bytes `display_string` writes: a binary of whole bytes as is, or a proper
/// list of Unicode scalars as UTF-8. Nested lists and binaries in a list are not
/// strings.
fn display_string_bytes(string: CompatTermRef<'_>) -> Option<Vec<u8>> {
    if let Some(bytes) = string.as_aligned_bytes() {
        return Some(bytes.into_owned());
    }
    let mut out = String::new();
    let mut cur = string;
    while !cur.is_nil() {
        let (head, tail) = cur.list_head_tail()?;
        let scalar = head.as_u64().and_then(|v| u32::try_from(v).ok())?;
        out.push(char::from_u32(scalar)?);
        cur = tail;
    }
    Some(out.into_bytes())
}

/// `badarg` with the failure's POSIX name as the error cause.
fn display_failure<'call>(
    call: &mut CompatNativeCall<'call>,
    error: &std::io::Error,
) -> CompatOutcome<'call> {
    // `erl_errno_id`: an errno ERTS has no name for is `unknown`.
    let name = error
        .raw_os_error()
        .map(rustix::io::Errno::from_raw_os_error)
        .and_then(crate::prim_tty_nif::errno_atom)
        .unwrap_or("unknown");
    dreamvm_core_bif::registry::set_error_cause(name);
    call.raise(CompatExceptionSpec::Badarg)
}

fn display_error_text(error: &std::io::Error) -> String {
    let mut text = error.to_string();
    if let Some(errno) = error.raw_os_error() {
        let suffix = format!(" (os error {errno})");
        if text.ends_with(&suffix) {
            text.truncate(text.len() - suffix.len());
        }
    }
    text
}

/// Writes the whole string and flushes it, retrying what OTP's `display_string_2`
/// retries (`EINTR`, `EAGAIN`), so a buffered success cannot hide a write error.
fn write_display_string(
    mut output: impl std::io::Write,
    mut remaining: &[u8],
) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let transient =
        |e: &std::io::Error| matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock);
    while !remaining.is_empty() {
        match output.write(remaining) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => remaining = &remaining[n..],
            Err(e) if transient(&e) => {}
            Err(e) => return Err(e),
        }
    }
    loop {
        match output.flush() {
            Ok(()) => return Ok(()),
            Err(e) if transient(&e) => {}
            Err(e) => return Err(e),
        }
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

// ============================================================================
// 4. `atomics`, `counters`, & `prim_buffer` Resources
// ============================================================================

/// Physical memory reported by `atomics:info/1` for an array of `len` atomic cells.
const fn atomics_memory_bytes(len: usize) -> usize {
    core::mem::size_of::<CoreAtomicsRes>() + len * core::mem::size_of::<AtomicU64>()
}

struct CoreAtomicsRes {
    signed: bool,
    retired: AtomicBool,
    cells: Box<[AtomicU64]>,
}

struct AtomicsSlot(Arc<CoreAtomicsRes>);

#[inline(always)]
fn read_atomics_val_raw(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>, signed: bool) -> Option<u64> {
    if signed {
        counters_sint64(env, v).map(|x| x as u64)
    } else {
        counters_uword(env, v).ok()
    }
}

/// An increment as `get_incr` in `erl_bif_atomics.c` reads it: a `Sint64`, or a
/// `Uint64` that wraps onto the 64-bit cell.
#[inline(always)]
fn read_atomics_incr_raw(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<u64> {
    counters_incr(env, v).map(|x| x as u64)
}

#[inline(always)]
fn return_atomics_val_raw<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    raw: u64,
    signed: bool,
) -> BifRet<'call> {
    let word = if signed {
        dreamvm_core_heap::bigint::from_i64(&mut env.ctx.heap, raw as i64)
    } else {
        dreamvm_core_heap::bigint::from_u64(&mut env.ctx.heap, raw)
    };
    BifRet::ok(env.ctx.brand_raw(word))
}

fn cbif_atomics_new_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::cold_resources::{ResourceDtor, alloc_cold_handle_in_heap};

    let [size_v, opts_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // `term_to_UWord`: a positive integer too large for a word is `system_limit`,
    // anything else that is not a non-negative integer is `badarg`.
    let size = match counters_uword(env, *size_v) {
        Ok(0) => return BifRet::err(BifErr::BadArg),
        Ok(size) => size,
        Err(err) => return BifRet::err(err),
    };
    let opts = match counters_uword(env, *opts_v) {
        Ok(opts) => opts,
        Err(err) => return BifRet::err(err),
    };
    if size > u64::MAX / 8 {
        return BifRet::err(BifErr::SystemLimit);
    }
    // An array this host cannot allocate is refused rather than aborting the VM.
    let mut cells: Vec<AtomicU64> = Vec::new();
    let Ok(len) = usize::try_from(size) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    if cells.try_reserve_exact(len).is_err() {
        return BifRet::err(BifErr::SystemLimit);
    }
    cells.extend((0..len).map(|_| AtomicU64::new(0)));
    let backing_bytes = atomics_memory_bytes(len);
    let res = Arc::new(CoreAtomicsRes {
        signed: (opts & 1) != 0,
        retired: AtomicBool::new(false),
        cells: cells.into_boxed_slice(),
    });
    let dtor: ResourceDtor = Box::new(|any| {
        if let Some(slot) = any.downcast_ref::<AtomicsSlot>() {
            slot.0.retired.store(true, Ordering::Release);
        }
    });
    let (cold, _holder) = env.resources.alloc_resource_arc_sized(
        Arc::new(AtomicsSlot(res)),
        Some(dtor),
        backing_bytes,
    );
    let handle = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    BifRet::ok(env.ctx.brand_raw(handle))
}

fn cbif_atomics_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;

    let [ref_v, ix_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(idx) = counters_index(env, *ix_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((val, signed)) = with_atomics(env, ref_v.raw(), |r| {
        r.cells
            .get(idx)
            .map(|c| (c.load(Ordering::SeqCst), r.signed))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_atomics_val_raw(env, val, signed)
}

fn cbif_atomics_put_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(idx) = counters_index(env, *ix_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ok = with_atomics(env, ref_v.raw(), |r| {
        let cell = r.cells.get(idx)?;
        let v = read_atomics_val_raw(env, *val_v, r.signed)?;
        cell.store(v, Ordering::SeqCst);
        Some(())
    })
    .is_some();
    if ok {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_atomics_add_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, incr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(incr)) = (
        counters_index(env, *ix_v),
        read_atomics_incr_raw(env, *incr_v),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ok = with_atomics(env, ref_v.raw(), |r| {
        let cell = r.cells.get(idx)?;
        cell.fetch_add(incr, Ordering::SeqCst);
        Some(())
    })
    .is_some();
    if ok {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_atomics_add_get_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;

    let [ref_v, ix_v, incr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(incr)) = (
        counters_index(env, *ix_v),
        read_atomics_incr_raw(env, *incr_v),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((res, signed)) = with_atomics(env, ref_v.raw(), |r| {
        let cell = r.cells.get(idx)?;
        let prev = cell.fetch_add(incr, Ordering::SeqCst);
        Some((prev.wrapping_add(incr), r.signed))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_atomics_val_raw(env, res, signed)
}

fn cbif_atomics_exchange_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;

    let [ref_v, ix_v, desired_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(idx) = counters_index(env, *ix_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((prev, signed)) = with_atomics(env, ref_v.raw(), |r| {
        let cell = r.cells.get(idx)?;
        let d = read_atomics_val_raw(env, *desired_v, r.signed)?;
        Some((cell.swap(d, Ordering::SeqCst), r.signed))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_atomics_val_raw(env, prev, signed)
}

fn cbif_atomics_cmpxchg_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, exp_v, des_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(idx) = counters_index(env, *ix_v) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((res, signed)) = with_atomics(env, ref_v.raw(), |r| {
        let cell = r.cells.get(idx)?;
        let exp = read_atomics_val_raw(env, *exp_v, r.signed)?;
        let des = read_atomics_val_raw(env, *des_v, r.signed)?;
        Some((
            cell.compare_exchange(exp, des, Ordering::SeqCst, Ordering::SeqCst),
            r.signed,
        ))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(_) => BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK))),
        Err(actual) => return_atomics_val_raw(env, actual, signed),
    }
}

fn cbif_atomics_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::{from_i64, from_u64};
    use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;

    let [ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some((len, signed)) = with_atomics(env, ref_v.raw(), |r| Some((r.cells.len(), r.signed)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let k_max = RawWord::atom(env.atoms.intern("max"));
    let v_max = if signed {
        from_i64(&mut env.ctx.heap, i64::MAX)
    } else {
        from_u64(&mut env.ctx.heap, u64::MAX)
    };
    let k_mem = RawWord::atom(env.atoms.intern("memory"));
    let v_mem = from_u64(&mut env.ctx.heap, atomics_memory_bytes(len) as u64);
    let k_min = RawWord::atom(env.atoms.intern("min"));
    let v_min = if signed {
        from_i64(&mut env.ctx.heap, i64::MIN)
    } else {
        RawWord::small(0)
    };
    let k_sz = RawWord::atom(env.atoms.intern("size"));
    let v_sz = from_u64(&mut env.ctx.heap, len as u64);
    BifRet::from_heap_result(alloc_flatmap_pairs_raw(
        &mut env.ctx.heap,
        &[(k_max, v_max), (k_mem, v_mem), (k_min, v_min), (k_sz, v_sz)],
    ))
}

/// Maximum per-thread add stripes of a `write_concurrency` counter array.
/// Scales as `env.schedulers.clamp(1, 64).next_power_of_two()` (matching OTP
/// `erl_bif_counters.c`'s scheduler-scaled backing while giving multi-scheduler
/// VMs `128 B`-aligned stripes so adjacent-sector hardware prefetchers never
/// false-share across cores).
const COUNTER_WC_MAX_STRIPES: usize = 64;

#[repr(C, align(128))]
struct CounterCacheBlock([AtomicI64; 8]);

impl Default for CounterCacheBlock {
    fn default() -> Self {
        Self(core::array::from_fn(|_| AtomicI64::new(0)))
    }
}

/// The array behind `erts_internal:counters_new/1`, the `write_concurrency`
/// backend of OTP's `counters.erl`. Counters are signed 64-bit and wrap.
struct CoreCountersRes {
    len: usize,
    stripes: usize,
    blocks_per_stripe: usize,
    retired: AtomicBool,
    blocks: Box<[CounterCacheBlock]>,
}

impl CoreCountersRes {
    fn try_new(len: usize, stripes: usize) -> Option<Arc<Self>> {
        let stripes = stripes.clamp(1, COUNTER_WC_MAX_STRIPES).next_power_of_two();
        let blocks_per_stripe = len.div_ceil(8);
        let total_blocks = blocks_per_stripe.checked_mul(stripes)?;
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(total_blocks).ok()?;
        blocks.resize_with(total_blocks, CounterCacheBlock::default);
        Some(Arc::new(Self {
            len,
            stripes,
            blocks_per_stripe,
            retired: AtomicBool::new(false),
            blocks: blocks.into_boxed_slice(),
        }))
    }

    fn memory_bytes(&self) -> usize {
        core::mem::size_of::<Self>() + self.blocks.len() * core::mem::size_of::<CounterCacheBlock>()
    }

    #[inline(always)]
    fn cell(&self, stripe: usize, idx: usize) -> &AtomicI64 {
        &self.blocks[stripe * self.blocks_per_stripe + (idx >> 3)].0[idx & 7]
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> Option<i64> {
        if idx >= self.len {
            return None;
        }
        let mut sum = 0i64;
        let blk_off = idx >> 3;
        let lane = idx & 7;
        let stride = self.blocks_per_stripe;
        let mut base = blk_off;
        for _ in 0..self.stripes {
            if let Some(blk) = self.blocks.get(base) {
                sum = sum.wrapping_add(blk.0[lane].load(Ordering::Relaxed));
            }
            base += stride;
        }
        Some(sum)
    }

    #[inline(always)]
    fn add(&self, stripe: usize, idx: usize, delta: i64) -> Option<()> {
        if idx >= self.len {
            return None;
        }
        let s = stripe & (self.stripes - 1);
        if let Some(blk) = self.blocks.get(s * self.blocks_per_stripe + (idx >> 3)) {
            blk.0[idx & 7].fetch_add(delta, Ordering::Relaxed);
        }
        Some(())
    }

    #[inline(always)]
    fn put(&self, stripe: usize, idx: usize, val: i64) -> Option<()> {
        if idx >= self.len {
            return None;
        }
        let my_stripe = stripe & (self.stripes - 1);
        let others = (0..self.stripes)
            .filter(|&s| s != my_stripe)
            .fold(0i64, |sum, s| {
                sum.wrapping_add(self.cell(s, idx).load(Ordering::Relaxed))
            });
        self.cell(my_stripe, idx)
            .store(val.wrapping_sub(others), Ordering::Relaxed);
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
    res: Arc<CoreCountersRes>,
}

#[derive(Clone)]
struct AtomicsTlsEntry {
    table_id: usize,
    slot_idx: u32,
    generation: u32,
    res: Arc<CoreAtomicsRes>,
}

struct CountersTlsCache {
    stripe: usize,
    atoms_id: u64,
    wc_atom: u32,
    atomics_atom: u32,
    entries: [Option<CountersTlsEntry>; 4],
    atomics_entries: [Option<AtomicsTlsEntry>; 4],
}

impl CountersTlsCache {
    const fn const_new() -> Self {
        Self {
            stripe: usize::MAX,
            atoms_id: 0,
            wc_atom: u32::MAX,
            atomics_atom: u32::MAX,
            entries: [const { None }; 4],
            atomics_entries: [const { None }; 4],
        }
    }

    #[inline(always)]
    fn stripe_id(&mut self) -> usize {
        if self.stripe == usize::MAX {
            self.stripe = NEXT_COUNTER_TLS_STRIPE.fetch_add(1, Ordering::Relaxed)
                & (COUNTER_WC_MAX_STRIPES - 1);
        }
        self.stripe
    }

    #[inline(always)]
    fn resolve_backend(
        &mut self,
        atoms: &dreamvm_core_word::AtomTable,
        tag_atom: u32,
    ) -> Option<CounterBackend> {
        let id = atoms.table_id();
        if self.atoms_id != id {
            self.atoms_id = id;
            self.wc_atom = atoms.lookup("write_concurrency").unwrap_or(u32::MAX);
            self.atomics_atom = atoms.lookup("atomics").unwrap_or(u32::MAX);
        }
        if tag_atom == self.wc_atom {
            return Some(CounterBackend::WriteConcurrency);
        }
        if tag_atom == self.atomics_atom {
            return Some(CounterBackend::Atomics);
        }
        // Refresh lazily if `write_concurrency` or `atomics` was interned after first sight.
        if self.wc_atom == u32::MAX {
            self.wc_atom = atoms.lookup("write_concurrency").unwrap_or(u32::MAX);
            if tag_atom == self.wc_atom {
                return Some(CounterBackend::WriteConcurrency);
            }
        }
        if self.atomics_atom == u32::MAX {
            self.atomics_atom = atoms.lookup("atomics").unwrap_or(u32::MAX);
            if tag_atom == self.atomics_atom {
                return Some(CounterBackend::Atomics);
            }
        }
        None
    }
}

thread_local! {
    static COUNTERS_TLS: RefCell<CountersTlsCache> = const { RefCell::new(CountersTlsCache::const_new()) };
}

/// A counter index as `term_to_UWord` reads it, made zero-based; `None` for a
/// non-integer, zero, negative or oversized index (`get_ref_cnt`).
#[inline(always)]
fn counters_index(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<usize> {
    let raw = v.raw();
    let ix = match raw.as_small() {
        Some(s) => s,
        None => dreamvm_core_heap::bigint::to_i64_in_heap(&env.ctx.heap, raw)?,
    };
    usize::try_from(ix).ok()?.checked_sub(1)
}

/// A value as `term_to_Sint64` reads it.
#[inline(always)]
fn counters_sint64(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<i64> {
    let raw = v.raw();
    match raw.as_small() {
        Some(s) => Some(s),
        None => dreamvm_core_heap::bigint::to_i64_in_heap(&env.ctx.heap, raw),
    }
}

/// A counter increment as `get_incr` in `erl_bif_counters.c` reads it: a
/// `Sint64`, or a `Uint64` that wraps onto the 64-bit counter.
#[inline(always)]
fn counters_incr(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<i64> {
    let raw = v.raw();
    let incr = match raw.as_small() {
        Some(s) => i128::from(s),
        None => dreamvm_core_heap::bigint::to_i128_in_heap(&env.ctx.heap, raw)?,
    };
    (i128::from(i64::MIN)..=i128::from(u64::MAX))
        .contains(&incr)
        .then_some(incr as i64)
}

/// Runs `f` on the counter array `ref_v` names with the calling thread's add
/// stripe, or answers `None` when `ref_v` is not a live counters reference.
#[inline]
fn with_counters<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_v: BifVal<'_>,
    f: impl FnOnce(&CoreCountersRes, usize) -> Option<R>,
) -> Option<R> {
    with_counters_raw(env, ref_v.raw(), f)
}

#[inline(always)]
fn with_counters_raw<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_raw: RawWord,
    f: impl FnOnce(&CoreCountersRes, usize) -> Option<R>,
) -> Option<R> {
    use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle_in_heap};

    let id = read_cold_handle_in_heap(&env.ctx.heap, ref_raw)?;
    if id.kind != ColdKind::Resource {
        return None;
    }

    let table_id = env.resources.table_id();
    let cache_slot = (id.slot_idx as usize ^ (id.slot_idx as usize >> 5)) & 3;

    COUNTERS_TLS.with(|cell| {
        let mut tls = cell.borrow_mut();
        let stripe = tls.stripe_id();
        if let Some(entry) = tls.entries[cache_slot].as_ref()
            && entry.table_id == table_id
            && entry.slot_idx == id.slot_idx
            && entry.generation == id.generation
        {
            if !entry.res.retired.load(Ordering::Relaxed) {
                return f(&entry.res, stripe);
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
        let out = f(&arc, stripe);
        tls.entries[cache_slot] = Some(CountersTlsEntry {
            table_id,
            slot_idx: id.slot_idx,
            generation: id.generation,
            res: arc,
        });
        out
    })
}

/// A word as `term_to_UWord` reads it, or the error OTP's caller raises:
/// `system_limit` for a positive integer wider than a word, `badarg` for
/// anything that is not a non-negative integer.
fn counters_uword(
    env: &CoreBifEnv<'_, '_, '_>,
    v: BifVal<'_>,
) -> Result<u64, dreamvm_core_bif::BifErr> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::read_bigint_view;

    let raw = v.raw();
    if let Some(s) = raw.as_small() {
        return u64::try_from(s).map_err(|_| BifErr::BadArg);
    }
    let read = env.turn_read();
    match read_bigint_view(&read, read.brand(raw)) {
        Some(big) if !big.is_negative && big.limb_count() == 1 => Ok(big.limb(0)),
        Some(big) if !big.is_negative => Err(BifErr::SystemLimit),
        _ => Err(BifErr::BadArg),
    }
}

/// `erts_internal:counters_new/1`. A raw BIF because the array's `orig_size`,
/// which its reference charges and `counters_info/1` reports, depends on the
/// VM's scheduler count.
fn cbif_erts_internal_counters_new_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::cold_resources::{ResourceDtor, alloc_cold_handle_in_heap};

    let [size_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let size = match counters_uword(env, *size_v) {
        Ok(0) => return BifRet::err(BifErr::BadArg),
        Ok(size) => size,
        Err(err) => return BifRet::err(err),
    };
    let stripes = env
        .schedulers
        .clamp(1, COUNTER_WC_MAX_STRIPES)
        .next_power_of_two();
    if size > u64::MAX / (8 * stripes as u64) {
        return BifRet::err(BifErr::SystemLimit);
    }
    // An array this host cannot allocate is refused rather than aborting the VM.
    let Some(arc) = usize::try_from(size)
        .ok()
        .and_then(|len| CoreCountersRes::try_new(len, stripes))
    else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let backing_bytes = arc.memory_bytes();
    let dtor: ResourceDtor = Box::new(|any| {
        if let Some(slot) = any.downcast_ref::<CountersSlot>() {
            slot.0.retired.store(true, Ordering::Release);
        }
    });
    let (cold, _holder) = env.resources.alloc_resource_arc_sized(
        Arc::new(CountersSlot(arc)),
        Some(dtor),
        backing_bytes,
    );
    let handle = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    BifRet::ok(env.ctx.brand_raw(handle))
}

fn cbif_erts_internal_counters_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::from_i64;

    let [ref_v, ix_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(val) =
        counters_index(env, *ix_v).and_then(|idx| with_counters(env, *ref_v, |c, _| c.get(idx)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let raw = from_i64(&mut env.ctx.heap, val);
    BifRet::ok(env.ctx.brand_raw(raw))
}

fn cbif_erts_internal_counters_add_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, incr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(incr)) = (counters_index(env, *ix_v), counters_incr(env, *incr_v)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if with_counters(env, *ref_v, |c, stripe| c.add(stripe, idx, incr)).is_some() {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_erts_internal_counters_put_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(val)) = (counters_index(env, *ix_v), counters_sint64(env, *val_v)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if with_counters(env, *ref_v, |c, stripe| c.put(stripe, idx, val)).is_some() {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

/// Runs `f` on the `CoreAtomicsRes` named by `ref_raw`, using the 4-way TLS cache to
/// bypass `SharedColdResourceTable`'s `RwLock` on repeated operations.
#[inline(always)]
fn with_atomics<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_raw: RawWord,
    f: impl FnOnce(&CoreAtomicsRes) -> Option<R>,
) -> Option<R> {
    use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle_in_heap};

    let id = read_cold_handle_in_heap(&env.ctx.heap, ref_raw)?;
    if id.kind != ColdKind::Resource {
        return None;
    }
    let table_id = env.resources.table_id();
    let cache_slot = (id.slot_idx as usize ^ (id.slot_idx as usize >> 5)) & 3;

    COUNTERS_TLS.with(|cell| {
        let mut tls = cell.borrow_mut();
        if let Some(entry) = tls.atomics_entries[cache_slot].as_ref()
            && entry.table_id == table_id
            && entry.slot_idx == id.slot_idx
            && entry.generation == id.generation
        {
            if !entry.res.retired.load(Ordering::Relaxed) {
                return f(&entry.res);
            }
            tls.atomics_entries[cache_slot] = None;
        }
        let arc =
            env.resources
                .with_resource::<AtomicsSlot, _>(id.slot_idx, id.generation, |s| {
                    Arc::clone(&s.0)
                })?;
        if arc.retired.load(Ordering::Acquire) {
            return None;
        }
        let out = f(&arc);
        tls.atomics_entries[cache_slot] = Some(AtomicsTlsEntry {
            table_id,
            slot_idx: id.slot_idx,
            generation: id.generation,
            res: arc,
        });
        out
    })
}

#[derive(Clone, Copy)]
enum CounterBackend {
    WriteConcurrency,
    Atomics,
}

/// Unwraps a `{write_concurrency, Ref}` or `{atomics, Ref}` counter handle
/// using cached per-`AtomTable` atom IDs (`0` `AtomTable` `RwLock` acquisitions).
#[inline(always)]
fn unwrap_counter_ref(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_v: BifVal<'_>,
) -> Option<(CounterBackend, RawWord)> {
    use dreamvm_core_word::{HDR_SUBTAG_MASK, HDR_TUPLE, TAG_TUPLE};

    let tail = env.ctx.heap.object_tail(ref_v.raw(), TAG_TUPLE)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return None;
    }
    let tag_atom = tail.get(1)?.as_atom()?;
    let inner_ref = *tail.get(2)?;
    let backend =
        COUNTERS_TLS.with(|cell| cell.borrow_mut().resolve_backend(env.atoms, tag_atom))?;
    Some((backend, inner_ref))
}

/// Fused single-TLS-borrow `write_concurrency` / `atomics` add for `counters:add/3` & `sub/3`.
#[inline(always)]
fn counters_add_fast(
    env: &CoreBifEnv<'_, '_, '_>,
    ref_raw: RawWord,
    idx: usize,
    incr: i64,
) -> bool {
    use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle_in_heap};
    use dreamvm_core_word::{HDR_SUBTAG_MASK, HDR_TUPLE, TAG_TUPLE};

    let Some(tail) = env.ctx.heap.object_tail(ref_raw, TAG_TUPLE) else {
        return false;
    };
    let Some(tup) = tail.get(..3) else {
        return false;
    };
    if (tup[0].0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(tup[0].0) != 2 {
        return false;
    }
    let Some(tag_atom) = tup[1].as_atom() else {
        return false;
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, tup[2]) else {
        return false;
    };
    if id.kind != ColdKind::Resource {
        return false;
    }

    let table_id = env.resources.table_id();
    let cache_slot = (id.slot_idx as usize ^ (id.slot_idx as usize >> 5)) & 3;

    COUNTERS_TLS.with(|cell| {
        let mut tls = cell.borrow_mut();
        let Some(backend) = tls.resolve_backend(env.atoms, tag_atom) else {
            return false;
        };
        match backend {
            CounterBackend::WriteConcurrency => {
                let stripe = tls.stripe_id();
                if let Some(entry) = tls.entries[cache_slot].as_ref()
                    && entry.table_id == table_id
                    && entry.slot_idx == id.slot_idx
                    && entry.generation == id.generation
                {
                    if !entry.res.retired.load(Ordering::Relaxed) {
                        return entry.res.add(stripe, idx, incr).is_some();
                    }
                    tls.entries[cache_slot] = None;
                }
                let Some(arc) = env.resources.with_resource::<CountersSlot, _>(
                    id.slot_idx,
                    id.generation,
                    |s| Arc::clone(&s.0),
                ) else {
                    return false;
                };
                if arc.retired.load(Ordering::Acquire) {
                    return false;
                }
                let ok = arc.add(stripe, idx, incr).is_some();
                tls.entries[cache_slot] = Some(CountersTlsEntry {
                    table_id,
                    slot_idx: id.slot_idx,
                    generation: id.generation,
                    res: arc,
                });
                ok
            }
            CounterBackend::Atomics => {
                if let Some(entry) = tls.atomics_entries[cache_slot].as_ref()
                    && entry.table_id == table_id
                    && entry.slot_idx == id.slot_idx
                    && entry.generation == id.generation
                {
                    if !entry.res.retired.load(Ordering::Relaxed) {
                        return entry
                            .res
                            .cells
                            .get(idx)
                            .map(|c| c.fetch_add(incr as u64, Ordering::SeqCst))
                            .is_some();
                    }
                    tls.atomics_entries[cache_slot] = None;
                }
                let Some(arc) = env.resources.with_resource::<AtomicsSlot, _>(
                    id.slot_idx,
                    id.generation,
                    |s| Arc::clone(&s.0),
                ) else {
                    return false;
                };
                if arc.retired.load(Ordering::Acquire) {
                    return false;
                }
                let ok = arc
                    .cells
                    .get(idx)
                    .map(|c| c.fetch_add(incr as u64, Ordering::SeqCst))
                    .is_some();
                tls.atomics_entries[cache_slot] = Some(AtomicsTlsEntry {
                    table_id,
                    slot_idx: id.slot_idx,
                    generation: id.generation,
                    res: arc,
                });
                ok
            }
        }
    })
}

#[inline]
fn counters_decr_as_add(env: &CoreBifEnv<'_, '_, '_>, v: BifVal<'_>) -> Option<i64> {
    let raw = v.raw();
    let decr = match raw.as_small() {
        Some(s) => i128::from(s),
        None => dreamvm_core_heap::bigint::to_i128_in_heap(&env.ctx.heap, raw)?,
    };
    let incr = decr.checked_neg()?;
    (i128::from(i64::MIN)..=i128::from(u64::MAX))
        .contains(&incr)
        .then_some(incr as i64)
}

/// Direct fast path for `counters:add/3`, delegating to `counters.beam` via
/// `decline_call()` on any invalid argument so `erl_erts_errors` `error_info`
/// matches OTP.
fn cbif_counters_add_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_bif::compat_v1_shim::decline_call;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, incr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(incr)) = (counters_index(env, *ix_v), counters_incr(env, *incr_v)) else {
        return decline_call();
    };
    if counters_add_fast(env, ref_v.raw(), idx, incr) {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        decline_call()
    }
}

/// Direct fast path for `counters:sub/3`, delegating to `counters.beam` on error.
fn cbif_counters_sub_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_bif::compat_v1_shim::decline_call;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, decr_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(idx), Some(incr)) = (
        counters_index(env, *ix_v),
        counters_decr_as_add(env, *decr_v),
    ) else {
        return decline_call();
    };
    if counters_add_fast(env, ref_v.raw(), idx, incr) {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        decline_call()
    }
}

/// Direct fast path for `counters:get/2`, delegating to `counters.beam` on error.
fn cbif_counters_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_bif::compat_v1_shim::decline_call;
    use dreamvm_core_heap::bigint::{from_i64, from_u64};

    let [ref_v, ix_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some((backend, inner_ref)), Some(idx)) =
        (unwrap_counter_ref(env, *ref_v), counters_index(env, *ix_v))
    else {
        return decline_call();
    };
    let raw = match backend {
        CounterBackend::WriteConcurrency => {
            let Some(val) = with_counters(env, env.ctx.brand_raw(inner_ref), |c, _| c.get(idx))
            else {
                return decline_call();
            };
            from_i64(&mut env.ctx.heap, val)
        }
        CounterBackend::Atomics => {
            let Some((val, signed)) = with_atomics(env, inner_ref, |r| {
                r.cells
                    .get(idx)
                    .map(|c| (c.load(Ordering::SeqCst), r.signed))
            }) else {
                return decline_call();
            };
            if signed {
                from_i64(&mut env.ctx.heap, val as i64)
            } else {
                from_u64(&mut env.ctx.heap, val)
            }
        }
    };
    BifRet::ok(env.ctx.brand_raw(raw))
}

/// Direct fast path for `counters:put/3`, delegating to `counters.beam` on error.
fn cbif_counters_put_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_bif::compat_v1_shim::decline_call;
    use dreamvm_core_word::ATOM_OK;

    let [ref_v, ix_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some((backend, inner_ref)), Some(idx), Some(val)) = (
        unwrap_counter_ref(env, *ref_v),
        counters_index(env, *ix_v),
        counters_sint64(env, *val_v),
    ) else {
        return decline_call();
    };
    let ok = match backend {
        CounterBackend::WriteConcurrency => {
            with_counters(env, env.ctx.brand_raw(inner_ref), |c, stripe| {
                c.put(stripe, idx, val)
            })
            .is_some()
        }
        CounterBackend::Atomics => with_atomics(env, inner_ref, |r| {
            if !r.signed {
                return None;
            }
            r.cells.get(idx)?.store(val as u64, Ordering::SeqCst);
            Some(())
        })
        .is_some(),
    };
    if ok {
        BifRet::ok(env.ctx.brand_raw(RawWord::atom(ATOM_OK)))
    } else {
        decline_call()
    }
}

fn cbif_erts_internal_counters_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::bigint::from_u64;
    use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;

    let [ref_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some((len, memory)) = with_counters(env, *ref_v, |c, _| Some((c.len, c.memory_bytes())))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let km = RawWord::atom(env.atoms.intern("memory"));
    let vm = from_u64(&mut env.ctx.heap, memory as u64);
    let ks = RawWord::atom(env.atoms.intern("size"));
    let vs = from_u64(&mut env.ctx.heap, len as u64);
    BifRet::from_heap_result(alloc_flatmap_pairs_raw(
        &mut env.ctx.heap,
        &[(km, vm), (ks, vs)],
    ))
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
                // A group number is a C `int` (`term_to_int` in erl_bif_re.c).
                if idx >= 0 && idx <= i64::from(i32::MAX) {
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
                    // `term_to_int`: a C `int`, and not negative.
                    let n = v.as_i64().ok_or(WorkerFailure::Badopt)?;
                    if n < 0 || n > i64::from(i32::MAX) {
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

/// `{re_pattern, Captures, Unicode, CRLF, Program}`, as `re:compile/2` returns it.
fn build_mp<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    program: Arc<CompiledRegex>,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let nsub = program.engine.nsub();
    let uni = i64::from(program.flags.unicode);
    let crlf = i64::from(program.engine.crlf(program.flags.newline));
    let tag = b.atom_str("re_pattern")?;
    let ns = b.i64(nsub)?;
    let uw = b.i64(uni)?;
    let cw = b.i64(crlf)?;
    let res = b.resource(CoreRegexRes { program })?;
    b.tuple(&[tag, ns, uw, cw, res])
}

fn build_mp_tuple<'call>(
    call: &mut CompatNativeCall<'call>,
    program: Arc<CompiledRegex>,
    wrap_ok: bool,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        let mp = build_mp(b, program)?;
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
            // Options that are not a proper list are invalid options too.
            return call.raise(CompatExceptionSpec::BadOption);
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
    // `re_import_1`: a header of at least 14 bytes titled `re-PCRE2`. Encode version 1
    // carries PCRE2's serialized program, whose CRC32 the header holds; this engine
    // cannot load that, so it compiles the source, as OTP does for another version.
    let Some(header) = exp.tuple_element(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if header.len() < 14 || &header[..8] != b"re-PCRE2" {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    if header[12] == 1 {
        let Some(encoded) = exp.tuple_element(4).and_then(|t| t.as_aligned_bytes()) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        let checksum = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        if checksum != crate::checksum::crc32_bytes(0, &encoded) {
            return call.raise(CompatExceptionSpec::Badarg);
        }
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
            // Any options `re:run` cannot parse, a non-list included, are `badopt`.
            Err(_) => return call.raise(CompatExceptionSpec::BadOption),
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

    if ropts.global && !is_internal {
        // OTP's `re_run` hands a global run to `re:grun/3`, which drives
        // `re:internal_run/4` match by match (`loopexec` in re.erl): a
        // precompiled pattern with `{Options, false}`, an inline one compiled
        // first, with `{Options, NeedClean, Pattern}` for its exceptions.
        let Some(opts_t) = args.get(2) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        let precompiled = count_cap.is_some();
        let state = if precompiled {
            call.build(|b| {
                let need_clean = b.atom_str("false")?;
                b.tuple(&[CompatBuilt::from_bif_val(opts_t.bif_val()), need_clean])
            })
        } else {
            call.build(|b| {
                let need_clean = b.atom_str(if ropts.compile_only_opt {
                    "true"
                } else {
                    "false"
                })?;
                b.tuple(&[
                    CompatBuilt::from_bif_val(opts_t.bif_val()),
                    need_clean,
                    CompatBuilt::from_bif_val(pat_t.bif_val()),
                ])
            })
        };
        let mp = if precompiled {
            Ok(pat_t.raw())
        } else {
            call.build(|b| build_mp(b, compiled_program.clone()))
                .map(CompatBuilt::raw)
        };
        let (Ok(state), Ok(mp)) = (state, mp) else {
            return call.raise(CompatExceptionSpec::SystemLimit);
        };
        return call.trap_to("re", "grun", &[subj_t.raw(), mp, state.raw()]);
    }

    let Some(subject) = read_re_bytes(subj_t, unicode_mode) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if ropts.offset > subject.len() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    // The program matches as it was compiled; the `{re_pattern, _, Unicode, _, _}`
    // element only says how a list subject and list captures convert, so a byte
    // program whose tuple claims Unicode still matches bytes (`re_run` in
    // `erl_bif_re.c` reads `PCRE2_UTF` from the compiled pattern).
    let match_unicode = compiled_program.flags.unicode;
    let subject_str = if match_unicode {
        let Ok(s) = std::str::from_utf8(&subject) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        Some(s)
    } else {
        None
    };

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
                            match_unicode,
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
                    match_unicode,
                    &ropts,
                    count_cap,
                )
            }
        });

    if let Ok(Ok(run)) = &single_res {
        let scanned = re_scan_reductions(run, &subject, ropts.offset);
        if scanned > 0 {
            call.charge_extra_reductions(scanned);
        }
    }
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

/// Subject bytes a regex run scans per reduction.
///
/// OTP bills the PCRE loop iterations a run spends, sixteen a reduction
/// (`LOOP_FACTOR` in `erl_bif_re.c`); this engine counts none, so a run bills
/// the subject it scanned: from its offset to the end of its last capture, or
/// to the end of the subject when it finds nothing.
const RE_SCAN_BYTES_PER_REDUCTION: usize = 128;

/// The reductions a run that answered `run` from `offset` bills beyond the call.
fn re_scan_reductions(run: &RunResult, subject: &[u8], offset: usize) -> u32 {
    let scanned = match run {
        RunResult::Nomatch => subject.len().saturating_sub(offset),
        RunResult::Match => 0,
        RunResult::Captures { matches, .. } => matches
            .iter()
            .flatten()
            .filter_map(|capture| capture.span.map(|(_, end)| end))
            .max()
            .unwrap_or(offset)
            .saturating_sub(offset),
    };
    u32::try_from(scanned / RE_SCAN_BYTES_PER_REDUCTION).unwrap_or(u32::MAX)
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
            // `zlib_close`: the caller first, then `not_initialized` once closed.
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            }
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
        // `zlib_set_controller` checks only the stream and the caller: a
        // closed stream still changes hands.
        t.with_resource::<CoreZlibRes, _>(|r| {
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
                // `zlib_setStash`: the caller, then `error` over an existing stash.
                if check_zlib_owner(r, caller).is_err() {
                    out_spec = Some("not_on_controlling_process");
                    return false;
                }
                let mut stash = r.stash.lock().unwrap_or_else(|e| e.into_inner());
                if stash.is_some() {
                    out_spec = Some("error");
                    return false;
                }
                *stash = Some(slab);
                true
            })
            .unwrap_or(false)
    };
    if let Some(name) = out_spec {
        let reason = RawWord::atom(env.atoms.intern(name));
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
            check_zlib_owner(r, caller)?;
            // `zlib_clearStash` raises `error` when nothing is stashed.
            r.stash
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .map(drop)
                .ok_or(CompatExceptionSpec::ErrorName("error"))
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(
                &*st,
                CoreZlibMode::Deflate { .. } | CoreZlibMode::Inflate { .. }
            ) {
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(&*st, CoreZlibMode::Deflate { .. }) {
                return Err(CompatExceptionSpec::ErrorName("not_initialized"));
            }
            let CoreZlibMode::Deflate { enc, .. } =
                std::mem::replace(&mut *st, CoreZlibMode::Uninit)
            else {
                unreachable!("checked above");
            };
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            // zlib's `deflateEnd` reports a stream freed before it finished as
            // `Z_DATA_ERROR`, which `zlib_nif.c` raises as `data_error`.
            match enc.end() {
                DeflateStepStatus::DataError => Err(CompatExceptionSpec::ErrorName("data_error")),
                DeflateStepStatus::StreamError => {
                    Err(CompatExceptionSpec::ErrorName("stream_error"))
                }
                _ => Ok(()),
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

fn impl_zlib_inflate_end_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let caller = call.self_pid();
    let Some(res) = args.get(0).and_then(|t| {
        t.with_resource::<CoreZlibRes, _>(|r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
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
    // `decode_packet_3` checks the packet type first, as `badopt`.
    let Some(ptype) = ptype else {
        dreamvm_core_bif::registry::set_error_cause("badopt");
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
    ($fn_ident:ident, $impl_fn:ident, $mod_name:literal, $name:literal, $arity:literal, $is_pub:literal $(,)?) => {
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
                // An ordinary BIF: one reduction, as OTP charges (`BUMP_REDS` only where
                // the BIF does its own accounting).
                base_cost: 1,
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
    ($fn_ident:ident, $impl_fn:ident, $mod_name:literal, $name:literal, $arity:literal, $is_pub:literal $(,)?) => {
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
                // An ordinary BIF: one reduction, as OTP charges (`BUMP_REDS` only where
                // the BIF does its own accounting).
                base_cost: 1,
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
    true,
);
register_erl_cbif!(
    cbif_monotonic_time_1,
    impl_erlang_monotonic_time_1,
    "erlang",
    "monotonic_time",
    1,
    true,
);
register_erl_cbif!(
    cbif_system_time_0,
    impl_erlang_system_time_0,
    "erlang",
    "system_time",
    0,
    true,
);
register_erl_cbif!(
    cbif_system_time_1,
    impl_erlang_system_time_1,
    "erlang",
    "system_time",
    1,
    true,
);
register_erl_cbif!(
    cbif_time_offset_0,
    impl_erlang_time_offset_0,
    "erlang",
    "time_offset",
    0,
    true,
);
register_erl_cbif!(
    cbif_time_offset_1,
    impl_erlang_time_offset_1,
    "erlang",
    "time_offset",
    1,
    true,
);
register_erl_cbif!(
    cbif_erts_time_unit_0,
    impl_erts_internal_time_unit_0,
    "erts_internal",
    "time_unit",
    0,
    true,
);
register_erl_cbif!(
    cbif_erts_perf_unit_0,
    impl_erts_internal_time_unit_0,
    "erts_internal",
    "perf_counter_unit",
    0,
    true,
);
register_erl_cbif!(
    cbif_unique_integer_0,
    impl_erlang_unique_integer_0,
    "erlang",
    "unique_integer",
    0,
    true,
);
register_erl_cbif!(
    cbif_unique_integer_1,
    impl_erlang_unique_integer_1,
    "erlang",
    "unique_integer",
    1,
    true,
);
register_erl_cbif!(
    cbif_timestamp_0,
    impl_erlang_timestamp_0,
    "erlang",
    "timestamp",
    0,
    true,
);
register_erl_cbif!(cbif_now_0, impl_erlang_now_0, "erlang", "now", 0, true,);
register_erl_cbif!(cbif_date_0, impl_erlang_date_0, "erlang", "date", 0, true,);
register_erl_cbif!(cbif_time_0, impl_erlang_time_0, "erlang", "time", 0, true,);
register_erl_cbif!(
    cbif_localtime_0,
    impl_erlang_localtime_0,
    "erlang",
    "localtime",
    0,
    true,
);
register_erl_cbif!(
    cbif_universaltime_0,
    impl_erlang_universaltime_0,
    "erlang",
    "universaltime",
    0,
    true,
);
register_erl_cbif!(
    cbif_posix_to_univ_1,
    impl_erlang_posixtime_to_universaltime_1,
    "erlang",
    "posixtime_to_universaltime",
    1,
    true,
);
register_erl_cbif!(
    cbif_univ_to_posix_1,
    impl_erlang_universaltime_to_posixtime_1,
    "erlang",
    "universaltime_to_posixtime",
    1,
    true,
);
register_erl_cbif!(
    cbif_univ_to_local_1,
    impl_erlang_universaltime_to_localtime_1,
    "erlang",
    "universaltime_to_localtime",
    1,
    true,
);
register_erl_cbif!(
    cbif_local_to_univ_1,
    impl_erlang_localtime_to_universaltime_1,
    "erlang",
    "localtime_to_universaltime",
    1,
    true,
);
register_erl_cbif!(
    cbif_local_to_univ_2,
    impl_erlang_localtime_to_universaltime_2,
    "erlang",
    "localtime_to_universaltime",
    2,
    true,
);

// `os`
register_erl_cbif!(
    cbif_os_system_time_0,
    impl_erlang_system_time_0,
    "os",
    "system_time",
    0,
    true,
);
register_erl_cbif!(
    cbif_os_system_time_1,
    impl_erlang_system_time_1,
    "os",
    "system_time",
    1,
    true,
);
register_erl_cbif!(
    cbif_os_perf_counter_0,
    impl_os_perf_counter_0,
    "os",
    "perf_counter",
    0,
    true,
);
register_erl_cbif!(
    cbif_os_timestamp_0,
    impl_erlang_timestamp_0,
    "os",
    "timestamp",
    0,
    true,
);
register_erl_cbif!(cbif_os_env_0, impl_os_env_0, "os", "env", 0, true,);
register_erl_cbif!(cbif_os_getenv_1, impl_os_getenv_1, "os", "getenv", 1, true,);
register_erl_cbif!(cbif_os_putenv_2, impl_os_putenv_2, "os", "putenv", 2, true,);
register_erl_cbif!(
    cbif_os_unsetenv_1,
    impl_os_unsetenv_1,
    "os",
    "unsetenv",
    1,
    true,
);
register_erl_cbif!(cbif_os_type_0, impl_os_type_0, "os", "type", 0, true,);
register_erl_cbif!(
    cbif_os_version_0,
    impl_os_version_0,
    "os",
    "version",
    0,
    true,
);
register_erl_cbif!(cbif_os_getpid_0, impl_os_getpid_0, "os", "getpid", 0, true,);
register_erl_cbif!(
    cbif_os_set_signal_2,
    impl_os_set_signal_2,
    "os",
    "set_signal",
    2,
    true,
);

// `prim_tty` NIFs (`prim_tty_nif.rs`)
register_erl_cbif!(
    cbif_prim_tty_isatty_1,
    impl_isatty_1,
    "prim_tty",
    "isatty",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tty_create_1,
    impl_tty_create_1,
    "prim_tty",
    "tty_create",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tty_init_2,
    impl_tty_init_2,
    "prim_tty",
    "tty_init",
    2,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_setlocale_1,
    impl_setlocale_1,
    "prim_tty",
    "setlocale",
    1,
    false,
);
register_erl_process_cbif!(
    cbif_prim_tty_tty_select_2,
    impl_tty_select_2,
    "prim_tty",
    "tty_select",
    2,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tty_window_size_1,
    impl_tty_window_size_1,
    "prim_tty",
    "tty_window_size",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tty_encoding_1,
    impl_tty_encoding_1,
    "prim_tty",
    "tty_encoding",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tty_is_open_2,
    impl_tty_is_open_2,
    "prim_tty",
    "tty_is_open",
    2,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_write_nif_2,
    impl_write_nif_2,
    "prim_tty",
    "write_nif",
    2,
    false,
);
register_erl_process_cbif!(
    cbif_prim_tty_read_nif_3,
    impl_read_nif_3,
    "prim_tty",
    "read_nif",
    3,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_isprint_1,
    impl_isprint_1,
    "prim_tty",
    "isprint",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_wcwidth_1,
    impl_wcwidth_1,
    "prim_tty",
    "wcwidth",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_wcswidth_1,
    impl_wcswidth_1,
    "prim_tty",
    "wcswidth",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_sizeof_wchar_0,
    impl_sizeof_wchar_0,
    "prim_tty",
    "sizeof_wchar",
    0,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_setupterm_nif_0,
    impl_setupterm_nif_0,
    "prim_tty",
    "setupterm_nif",
    0,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tigetnum_nif_1,
    impl_tigetnum_nif_1,
    "prim_tty",
    "tigetnum_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tigetflag_nif_1,
    impl_tigetflag_nif_1,
    "prim_tty",
    "tigetflag_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tigetstr_nif_1,
    impl_tigetstr_nif_1,
    "prim_tty",
    "tigetstr_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tinfo_nif_0,
    impl_tinfo_nif_0,
    "prim_tty",
    "tinfo_nif",
    0,
    false,
);
register_erl_cbif!(
    cbif_prim_tty_tputs_nif_2,
    impl_tputs_nif_2,
    "prim_tty",
    "tputs_nif",
    2,
    false,
);

// Checksums, IO, Memory, System Flag, `code`
/// `erlang:md5/1`: runs inline up to `64 KiB` and yields cooperatively in
/// power-of-two slices for larger iodata inputs.
fn cbif_md5_1<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let Some(&data) = args.first() else {
        return BifRet::err(dreamvm_core_bif::BifErr::BadArg);
    };
    dreamvm_core_bif::yielding_iodata::checksum_bif(env.ctx, data.raw(), Md5Sum(Md5Context::new()))
}

inventory::submit! {
    CoreBifRegistration {
        module: "erlang",
        function: "md5",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_md5_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_md5_1"),
    }
}

/// Chunked MD5 checksum (`256` bytes per reduction).
struct Md5Sum(Md5Context);

impl dreamvm_core_bif::yielding_iodata::Checksum for Md5Sum {
    fn slice_bytes(reductions: u32) -> usize {
        (reductions.max(1) as usize) << 8
    }
    fn final_reductions(bytes: usize) -> u32 {
        u32::try_from(bytes >> 8).unwrap_or(u32::MAX)
    }
    fn update(&mut self, bytes: &[u8]) {
        self.0.feed(bytes);
    }
    fn finish(&mut self, heap: &mut dreamvm_core_heap::region::HeapMut<'_>) -> RawWord {
        dreamvm_core_heap::binary::alloc_binary_raw(heap, &self.0.finalize())
    }
}
register_erl_cbif!(
    cbif_md5_init_0,
    impl_erlang_md5_init_0,
    "erlang",
    "md5_init",
    0,
    true,
);
register_erl_cbif!(
    cbif_md5_update_2,
    impl_erlang_md5_update_2,
    "erlang",
    "md5_update",
    2,
    true,
);
register_erl_cbif!(
    cbif_md5_final_1,
    impl_erlang_md5_final_1,
    "erlang",
    "md5_final",
    1,
    true,
);
register_erl_cbif!(
    cbif_crc32_1,
    impl_erlang_crc32_1,
    "erlang",
    "crc32",
    1,
    true,
);
register_erl_cbif!(
    cbif_crc32_2,
    impl_erlang_crc32_2,
    "erlang",
    "crc32",
    2,
    true,
);
register_erl_cbif!(
    cbif_crc32_combine_3,
    impl_erlang_crc32_combine_3,
    "erlang",
    "crc32_combine",
    3,
    true,
);
register_erl_cbif!(
    cbif_adler32_1,
    impl_erlang_adler32_1,
    "erlang",
    "adler32",
    1,
    true,
);
register_erl_cbif!(
    cbif_adler32_2,
    impl_erlang_adler32_2,
    "erlang",
    "adler32",
    2,
    true,
);
register_erl_cbif!(
    cbif_adler32_combine_3,
    impl_erlang_adler32_combine_3,
    "erlang",
    "adler32_combine",
    3,
    true,
);
register_erl_cbif!(
    cbif_iolist_to_iovec_1,
    impl_erlang_iolist_to_iovec_1,
    "erlang",
    "iolist_to_iovec",
    1,
    true,
);
register_erl_cbif!(
    cbif_is_builtin_3,
    impl_erlang_is_builtin_3,
    "erlang",
    "is_builtin",
    3,
    true,
);
register_erl_cbif!(
    cbif_display_string_1,
    impl_erlang_display_string_1,
    "erlang",
    "display_string",
    1,
    true,
);
register_erl_cbif!(
    cbif_display_string_2,
    impl_erlang_display_string_2,
    "erlang",
    "display_string",
    2,
    true,
);
register_erl_cbif!(
    cbif_code_cov_sup_0,
    impl_code_coverage_support_0,
    "code",
    "coverage_support",
    0,
    true,
);
register_erl_cbif!(
    cbif_code_get_cov_0,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage_mode",
    0,
    true,
);
register_erl_cbif!(
    cbif_code_get_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage_mode",
    1,
    true,
);
register_erl_cbif!(
    cbif_code_set_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "set_coverage_mode",
    1,
    true,
);
register_erl_cbif!(
    cbif_code_get_cov_2,
    impl_code_coverage_unsupported,
    "code",
    "get_coverage",
    2,
    true,
);
register_erl_cbif!(
    cbif_code_reset_cov_1,
    impl_code_coverage_unsupported,
    "code",
    "reset_coverage",
    1,
    true,
);

// `atomics`, `counters`, `prim_buffer`
inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "atomics_new",
        arity: 2,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_new_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_new_2"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "get",
        arity: 2,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_get_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_get_2"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "put",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_put_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_put_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "add",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_add_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_add_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "add_get",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_add_get_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_add_get_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "exchange",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_exchange_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_exchange_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "compare_exchange",
        arity: 4,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_cmpxchg_4,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_cmpxchg_4"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "atomics",
        function: "info",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_atomics_info_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_atomics_info_1"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "counters_new",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_erts_internal_counters_new_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_erts_internal_counters_new_1"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "counters_get",
        arity: 2,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_erts_internal_counters_get_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_erts_internal_counters_get_2"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "counters_add",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_erts_internal_counters_add_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_erts_internal_counters_add_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "counters_put",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_erts_internal_counters_put_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_erts_internal_counters_put_3"),
    }
}
inventory::submit! {
    CoreBifRegistration {
        module: "erts_internal",
        function: "counters_info",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_erts_internal_counters_info_1,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_erts_internal_counters_info_1"),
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
    cbif_pbuf_new_0,
    impl_prim_buffer_new_0,
    "prim_buffer",
    "new",
    0,
    true,
);
register_erl_cbif!(
    cbif_pbuf_size_1,
    impl_prim_buffer_size_1,
    "prim_buffer",
    "size",
    1,
    true,
);
register_erl_cbif!(
    cbif_pbuf_peek_1,
    impl_prim_buffer_peek_head_1,
    "prim_buffer",
    "peek_head",
    1,
    true,
);
register_erl_cbif!(
    cbif_pbuf_read_2,
    impl_prim_buffer_copying_read_2,
    "prim_buffer",
    "copying_read",
    2,
    true,
);
register_erl_cbif!(
    cbif_pbuf_write_2,
    impl_prim_buffer_write_2,
    "prim_buffer",
    "write",
    2,
    true,
);
register_erl_cbif!(
    cbif_pbuf_skip_2,
    impl_prim_buffer_skip_2,
    "prim_buffer",
    "skip",
    2,
    true,
);
register_erl_cbif!(
    cbif_pbuf_find_2,
    impl_prim_buffer_find_byte_index_2,
    "prim_buffer",
    "find_byte_index",
    2,
    true,
);
register_erl_cbif!(
    cbif_pbuf_trylock_1,
    impl_prim_buffer_try_lock_1,
    "prim_buffer",
    "try_lock",
    1,
    true,
);
register_erl_cbif!(
    cbif_pbuf_unlock_1,
    impl_prim_buffer_unlock_1,
    "prim_buffer",
    "unlock",
    1,
    true,
);

// `re`
register_erl_cbif!(
    cbif_re_version_0,
    impl_re_version_0,
    "re",
    "version",
    0,
    true,
);
register_erl_cbif!(
    cbif_re_compile_1,
    impl_re_compile_1,
    "re",
    "compile",
    1,
    true,
);
register_erl_cbif!(
    cbif_re_compile_2,
    impl_re_compile_2,
    "re",
    "compile",
    2,
    true,
);
register_erl_cbif!(cbif_re_import_1, impl_re_import_1, "re", "import", 1, true,);
register_erl_cbif!(cbif_re_run_2, impl_re_run_2, "re", "run", 2, true,);
register_erl_cbif!(cbif_re_run_3, impl_re_run_3, "re", "run", 3, true,);
register_erl_cbif!(
    cbif_re_internal_run_4,
    impl_re_internal_run_4,
    "re",
    "internal_run",
    4,
    true,
);
register_erl_cbif!(
    cbif_re_inspect_2,
    impl_re_inspect_2,
    "re",
    "inspect",
    2,
    true,
);

// `zlib` private NIFs (`setStash_nif/2` registered directly on `CoreBifEnv`)
register_erl_cbif!(
    cbif_zlib_open_0,
    impl_zlib_open_nif_0,
    "zlib",
    "open_nif",
    0,
    false,
);
register_erl_cbif!(
    cbif_zlib_close_1,
    impl_zlib_close_nif_1,
    "zlib",
    "close_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_set_ctrl_2,
    impl_zlib_set_controller_nif_2,
    "zlib",
    "set_controller_nif",
    2,
    false,
);
register_erl_cbif!(
    cbif_zlib_clear_stash_1,
    impl_zlib_clear_stash_nif_1,
    "zlib",
    "clearStash_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_get_stash_1,
    impl_zlib_get_stash_nif_1,
    "zlib",
    "getStash_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_init_6,
    impl_zlib_deflate_init_nif_6,
    "zlib",
    "deflateInit_nif",
    6,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_init_3,
    impl_zlib_inflate_init_nif_3,
    "zlib",
    "inflateInit_nif",
    3,
    false,
);
register_erl_cbif!(
    cbif_zlib_enqueue_2,
    impl_zlib_enqueue_nif_2,
    "zlib",
    "enqueue_nif",
    2,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_4,
    impl_zlib_deflate_nif_4,
    "zlib",
    "deflate_nif",
    4,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_4,
    impl_zlib_inflate_nif_4,
    "zlib",
    "inflate_nif",
    4,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_end_1,
    impl_zlib_deflate_end_nif_1,
    "zlib",
    "deflateEnd_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_end_1,
    impl_zlib_inflate_end_nif_1,
    "zlib",
    "inflateEnd_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_reset_1,
    impl_zlib_deflate_reset_nif_1,
    "zlib",
    "deflateReset_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_reset_1,
    impl_zlib_inflate_reset_nif_1,
    "zlib",
    "inflateReset_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_sdict_2,
    impl_zlib_deflate_set_dict_nif_2,
    "zlib",
    "deflateSetDictionary_nif",
    2,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_sdict_2,
    impl_zlib_inflate_set_dict_nif_2,
    "zlib",
    "inflateSetDictionary_nif",
    2,
    false,
);
register_erl_cbif!(
    cbif_zlib_inflate_gdict_1,
    impl_zlib_inflate_get_dict_nif_1,
    "zlib",
    "inflateGetDictionary_nif",
    1,
    false,
);
register_erl_cbif!(
    cbif_zlib_deflate_params_3,
    impl_zlib_deflate_params_nif_3,
    "zlib",
    "deflateParams_nif",
    3,
    false,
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
    true,
);
register_erl_cbif!(
    cbif_erts_beamfile_md5_1,
    impl_erts_beamfile_module_md5_1,
    "erts_internal",
    "beamfile_module_md5",
    1,
    true,
);
register_erl_cbif!(
    cbif_erts_get_creation_0,
    impl_erts_get_creation_0,
    "erts_internal",
    "get_creation",
    0,
    true,
);
register_erl_cbif!(
    cbif_erlang_pre_loaded_0,
    impl_erlang_pre_loaded_0,
    "erlang",
    "pre_loaded",
    0,
    true,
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
    // `[Bitstring]` is that bitstring itself, not a copy (`list_to_bitstring_bif`).
    if let Some(&[head, tail]) = env
        .ctx
        .heap
        .object_tail(root, dreamvm_core_word::TAG_CONS)
        .and_then(|c| c.first_chunk::<2>())
        && tail.is_nil()
        && !env
            .ctx
            .heap
            .object_tail(head, TAG_BOXED)
            .and_then(|t| t.first())
            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_MATCH_CTX)
        && unwrap_bit_window_in_heap(&env.ctx.heap, head).is_some()
    {
        return BifRet::ok(env.ctx.brand_raw(head));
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

fn encode_regex_boot_spec(prog: &CompiledRegex) -> Vec<u8> {
    let f = &prog.flags;
    let mut bits: u16 = 0;
    if f.case_insensitive {
        bits |= 1 << 0;
    }
    if f.multi_line {
        bits |= 1 << 1;
    }
    if f.dot_matches_new_line {
        bits |= 1 << 2;
    }
    if f.ignore_whitespace {
        bits |= 1 << 3;
    }
    if f.unicode {
        bits |= 1 << 4;
    }
    if f.ucp {
        bits |= 1 << 5;
    }
    if f.swap_greed {
        bits |= 1 << 6;
    }
    if f.anchored {
        bits |= 1 << 7;
    }
    if f.no_auto_capture {
        bits |= 1 << 8;
    }
    if f.firstline {
        bits |= 1 << 9;
    }
    if f.dupnames {
        bits |= 1 << 10;
    }
    if f.dollar_endonly {
        bits |= 1 << 11;
    }
    if f.export {
        bits |= 1 << 12;
    }
    if f.notbol {
        bits |= 1 << 13;
    }
    if f.noteol {
        bits |= 1 << 14;
    }
    if f.notempty {
        bits |= 1 << 15;
    }
    let nl_byte: u8 = match f.newline {
        NewlineConvention::Lf => 0,
        NewlineConvention::Cr => 1,
        NewlineConvention::CrLf => 2,
        NewlineConvention::AnyCrLf => 3,
        NewlineConvention::Any => 4,
    };
    let bsr_byte: u8 = match f.bsr {
        BsrMode::Unicode => 0,
        BsrMode::AnyCrLf => 1,
    };
    let mut out = Vec::with_capacity(4 + prog.source.len());
    out.extend_from_slice(&bits.to_le_bytes());
    out.push(nl_byte);
    out.push(bsr_byte);
    out.extend_from_slice(prog.source.as_bytes());
    out
}

fn decode_regex_boot_spec(spec: &[u8]) -> Option<Arc<CompiledRegex>> {
    if spec.len() < 4 {
        return None;
    }
    let bits = u16::from_le_bytes([spec[0], spec[1]]);
    let newline = match spec[2] {
        0 => NewlineConvention::Lf,
        1 => NewlineConvention::Cr,
        2 => NewlineConvention::CrLf,
        3 => NewlineConvention::AnyCrLf,
        4 => NewlineConvention::Any,
        _ => return None,
    };
    let bsr = match spec[3] {
        0 => BsrMode::Unicode,
        1 => BsrMode::AnyCrLf,
        _ => return None,
    };
    let source = core::str::from_utf8(&spec[4..]).ok()?.to_owned();
    let flags = CompileFlags {
        case_insensitive: (bits & (1 << 0)) != 0,
        multi_line: (bits & (1 << 1)) != 0,
        dot_matches_new_line: (bits & (1 << 2)) != 0,
        ignore_whitespace: (bits & (1 << 3)) != 0,
        unicode: (bits & (1 << 4)) != 0,
        ucp: (bits & (1 << 5)) != 0,
        swap_greed: (bits & (1 << 6)) != 0,
        anchored: (bits & (1 << 7)) != 0,
        no_auto_capture: (bits & (1 << 8)) != 0,
        firstline: (bits & (1 << 9)) != 0,
        newline,
        bsr,
        dupnames: (bits & (1 << 10)) != 0,
        dollar_endonly: (bits & (1 << 11)) != 0,
        export: (bits & (1 << 12)) != 0,
        notbol: (bits & (1 << 13)) != 0,
        noteol: (bits & (1 << 14)) != 0,
        notempty: (bits & (1 << 15)) != 0,
    };
    crate::re::compile_engine(&source, &flags)
        .ok()
        .map(|eng| crate::re::CompiledRegex::new(eng, source, flags))
}

fn ensure_erlang_boot_cold_serializers_registered() {
    use dreamvm_core_heap::cold_resources::{
        BootColdDescriptor, BootColdSerializer, ResourceDtor, register_boot_cold_serializer,
    };

    struct ErlangColdSerializer;
    impl BootColdSerializer for ErlangColdSerializer {
        fn try_capture(
            &self,
            any: &(dyn core::any::Any + Send + Sync + 'static),
        ) -> Option<BootColdDescriptor> {
            if let Some(slot) = any.downcast_ref::<CountersSlot>() {
                let values = (0..slot.0.len)
                    .map(|i| slot.0.get(i).unwrap_or(0))
                    .collect();
                return Some(BootColdDescriptor::Counters {
                    size: slot.0.len,
                    stripes: slot.0.stripes,
                    values,
                });
            }
            if let Some(slot) = any.downcast_ref::<AtomicsSlot>() {
                let words = slot
                    .0
                    .cells
                    .iter()
                    .map(|c| c.load(Ordering::Acquire))
                    .collect();
                return Some(BootColdDescriptor::Atomics {
                    signed: slot.0.signed,
                    words,
                });
            }
            if let Some(re_res) = any.downcast_ref::<CoreRegexRes>() {
                return Some(BootColdDescriptor::CompiledRegex {
                    spec_bytes: encode_regex_boot_spec(&re_res.program),
                });
            }
            if let Some(bytes) = crate::prim_buffer::try_capture_prim_buffer(any) {
                return Some(BootColdDescriptor::PrimBuffer { bytes });
            }
            if let Some(spec_bytes) = crate::prim_tty_nif::try_capture_tty_resource(any) {
                return Some(BootColdDescriptor::Tty { spec_bytes });
            }
            None
        }

        fn try_rehydrate(
            &self,
            desc: &BootColdDescriptor,
        ) -> Option<(
            Arc<dyn core::any::Any + Send + Sync + 'static>,
            Option<ResourceDtor>,
            usize,
            &'static str,
        )> {
            match desc {
                BootColdDescriptor::Counters {
                    size,
                    stripes,
                    values,
                } => {
                    let res = CoreCountersRes::try_new(*size, *stripes)?;
                    for (idx, &val) in values.iter().enumerate() {
                        let _ = res.put(0, idx, val);
                    }
                    let mem = res.memory_bytes();
                    Some((
                        Arc::new(CountersSlot(res)),
                        None,
                        mem,
                        core::any::type_name::<CountersSlot>(),
                    ))
                }
                BootColdDescriptor::Atomics { signed, words } => {
                    let mut cells = Vec::new();
                    cells.try_reserve_exact(words.len()).ok()?;
                    cells.extend(words.iter().map(|&v| AtomicU64::new(v)));
                    let mem = atomics_memory_bytes(words.len());
                    Some((
                        Arc::new(AtomicsSlot(Arc::new(CoreAtomicsRes {
                            signed: *signed,
                            retired: AtomicBool::new(false),
                            cells: cells.into_boxed_slice(),
                        }))),
                        None,
                        mem,
                        core::any::type_name::<AtomicsSlot>(),
                    ))
                }
                BootColdDescriptor::CompiledRegex { spec_bytes } => {
                    let program = decode_regex_boot_spec(spec_bytes)?;
                    let mem = spec_bytes.len() + 64;
                    Some((
                        Arc::new(CoreRegexRes { program }),
                        None,
                        mem,
                        core::any::type_name::<CoreRegexRes>(),
                    ))
                }
                BootColdDescriptor::PrimBuffer { bytes } => {
                    let (arc, mem, name) = crate::prim_buffer::rehydrate_prim_buffer(bytes);
                    Some((arc, None, mem, name))
                }
                BootColdDescriptor::Tty { spec_bytes } => {
                    let (arc, mem, name) = crate::prim_tty_nif::rehydrate_tty_resource(spec_bytes)?;
                    Some((arc, None, mem, name))
                }
                _ => None,
            }
        }
    }

    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        register_boot_cold_serializer(Arc::new(ErlangColdSerializer));
    });
}

/// Link anchor retaining all `dreamvm-bif-erlang` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    ensure_erlang_boot_cold_serializers_registered();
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
        cbif_display_string_1 as *const (),
        cbif_display_string_2 as *const (),
        cbif_code_cov_sup_0 as *const (),
        cbif_code_get_cov_0 as *const (),
        cbif_code_set_cov_1 as *const (),
        cbif_code_get_cov_1 as *const (),
        cbif_code_get_cov_2 as *const (),
        cbif_code_reset_cov_1 as *const (),
        cbif_atomics_new_2 as *const (),
        cbif_atomics_get_2 as *const (),
        cbif_atomics_put_3 as *const (),
        cbif_atomics_add_3 as *const (),
        cbif_atomics_add_get_3 as *const (),
        cbif_atomics_exchange_3 as *const (),
        cbif_atomics_cmpxchg_4 as *const (),
        cbif_atomics_info_1 as *const (),
        cbif_erts_internal_counters_new_1 as *const (),
        cbif_erts_internal_counters_get_2 as *const (),
        cbif_erts_internal_counters_add_3 as *const (),
        cbif_erts_internal_counters_put_3 as *const (),
        cbif_erts_internal_counters_info_1 as *const (),
        cbif_counters_add_3 as *const (),
        cbif_counters_sub_3 as *const (),
        cbif_counters_get_2 as *const (),
        cbif_counters_put_3 as *const (),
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
        + crate::dist_ctrl::link_anchor()
        + crate::dreamvm_info::link_anchor()
        + crate::term_conversions::link_anchor()
}

#[cfg(test)]
mod counters_striped_tls_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::ets_full::DetachedRow;
    use dreamvm_core_word::AtomTable;
    use std::sync::Arc;

    #[test]
    fn striped_write_concurrency_counters_accumulate_across_fresh_threads() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let wc_atom = atoms.intern("write_concurrency");
        let ets = Arc::new(EtsRegistry::new());

        let mut init_owner = RegionOwner::with_capacity(1024, 128);
        let detached_handle = Arc::new(
            init_owner
                .with_bif_ctx(|ctx| {
                    let mut env =
                        CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                    let sz = env.ctx.brand_raw(RawWord::small(10));
                    let raw_inner = cbif_erts_internal_counters_new_1(&mut env, &[sz])
                        .into_result()
                        .expect("counters_new")
                        .raw();
                    let tup = env.ctx.heap.alloc_tuple2(RawWord::atom(wc_atom), raw_inner);
                    DetachedRow::from_heap_mut(&mut env.ctx.heap, tup).expect("detach counter ref")
                })
                .unwrap()
                .0,
        );

        let mut handles = Vec::new();
        for _ in 0..4 {
            let atoms = Arc::clone(&atoms);
            let ets = Arc::clone(&ets);
            let detached = Arc::clone(&detached_handle);
            handles.push(std::thread::spawn(move || {
                let mut owner = RegionOwner::with_capacity(1024, 128);
                owner
                    .with_bif_ctx(|ctx| {
                        let tup = detached.copy_to_heap(&mut ctx.heap, detached.root);
                        let mut env = CoreBifEnv::with_defaults(
                            ctx,
                            RawWord::local_pid(0, 0, 2),
                            &atoms,
                            &ets,
                        );
                        let ref_v = BifVal::from_raw_unchecked_call(tup);
                        let ix_v = BifVal::from_raw_unchecked_call(RawWord::small(1));
                        let inc_v = BifVal::from_raw_unchecked_call(RawWord::small(250));
                        for _ in 0..1000 {
                            assert!(
                                cbif_counters_add_3(&mut env, &[ref_v, ix_v, inc_v])
                                    .into_result()
                                    .is_ok()
                            );
                        }
                    })
                    .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let total = init_owner
            .with_bif_ctx(|ctx| {
                let tup = detached_handle.copy_to_heap(&mut ctx.heap, detached_handle.root);
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let ref_v = BifVal::from_raw_unchecked_call(tup);
                let ix_v = BifVal::from_raw_unchecked_call(RawWord::small(1));
                cbif_counters_get_2(&mut env, &[ref_v, ix_v])
                    .into_result()
                    .expect("counters:get")
                    .as_small()
            })
            .unwrap()
            .0;
        assert_eq!(total, Some(4 * 1000 * 250));
    }
}
