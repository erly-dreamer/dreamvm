//! Direct `CoreBifRegistration` entries for OTP kernel-boot, runtime, and stdlib BIFs
//! across `os`, `re`, `zlib`, `atomics`, `prim_buffer`, `erlang`, `erts_internal` (including the
//! `write_concurrency` backend of `counters.erl`), and `code`, backed by `CoreBifEnv` and `SharedColdResourceTable`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Write as _;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adler::{Adler32, adler32_slice};
use chrono::{Datelike as _, Local, Timelike as _, Utc};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, set_error_cause};
#[cfg(feature = "regex")]
use dreamvm_core_bif::yielding::trap_to;
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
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
#[cfg(feature = "regex")]
use crate::re::selected::{
    RunResult, WorkerFailure, annotate_list_conversion, decode_pattern, error_message, run_engine,
};
#[cfg(feature = "regex")]
use crate::re::{
    BsrMode, CaptureKey, CaptureSpec, CaptureType, CompileFlags, CompiledRegex, NewlineConvention,
    RegexError, RunOptions, compile_engine, firstline_limit, utf8_lead_width,
};
use crate::time_calendar::{calendar_to_posix, os_system_time_us, us_to_triple};
use crate::zlib_deflate::{DeflateFlush, DeflateInitError, DeflateStepStatus, RawDeflate};
use crate::zlib_inflate::{InflateInitError, InflateStatus, RawInflate};
use crate::zlib_mod::EosBehavior;

// ============================================================================
// Shared Helpers
// ============================================================================

fn raise_error_name<'call>(env: &CoreBifEnv<'_, 'call, '_>, name: &str) -> BifRet<'call> {
    raise_cold_raw(ExcClass::Error, RawWord::atom(env.atoms.intern(name)))
}

/// Streams contiguous byte slices of Erlang `iodata` into `sink` without
/// allocating a flattened `Vec<u8>`, batching list bytes into a 4 KiB stack
/// buffer. Returns `false` if `root` is not valid iodata.
fn stream_iodata_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    mut sink: impl FnMut(&[u8]),
) -> bool {
    if let Some(bytes) = env.as_aligned_bytes(root) {
        sink(&bytes);
        return true;
    }
    if root.is_nil() {
        return true;
    }
    if env.as_cons(root).is_none() {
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
        if let Some(bytes) = env.as_aligned_bytes(cur) {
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
        while let Some((head, tail)) = env.as_cons(iter) {
            if let Some(byte) = env.as_u64(head).and_then(|v| u8::try_from(v).ok()) {
                buf[buf_len] = byte;
                buf_len += 1;
                if buf_len == buf.len() {
                    sink(&buf[..buf_len]);
                    buf_len = 0;
                }
                iter = tail;
            } else if let Some(bytes) = env.as_aligned_bytes(head) {
                if buf_len > 0 {
                    sink(&buf[..buf_len]);
                    buf_len = 0;
                }
                sink(&bytes);
                iter = tail;
            } else if head.is_nil() {
                iter = tail;
            } else if env.as_cons(head).is_some() {
                if !tail.is_nil() {
                    stack.push(tail);
                }
                iter = head;
            } else {
                return false;
            }
        }
        if !iter.is_nil() {
            if let Some(bytes) = env.as_aligned_bytes(iter) {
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

pub(crate) fn flatten_iodata_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Option<Vec<u8>> {
    if let Some(bytes) = env.as_aligned_bytes(root) {
        return Some(bytes.into_vec());
    }
    if root.is_nil() {
        return Some(Vec::new());
    }
    let _ = env.as_cons(root)?;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        if let Some(bytes) = env.as_aligned_bytes(cur) {
            out.extend_from_slice(&bytes);
            continue;
        }
        let mut iter = cur;
        while let Some((head, tail)) = env.as_cons(iter) {
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(byte) = env.as_u64(head).and_then(|v| u8::try_from(v).ok()) {
                out.push(byte);
                break;
            } else if let Some(bytes) = env.as_aligned_bytes(head) {
                out.extend_from_slice(&bytes);
                break;
            } else if head.is_nil() {
                break;
            } else if env.as_cons(head).is_some() {
                iter = head;
            } else {
                return None;
            }
        }
        if env.as_cons(iter).is_none() && !iter.is_nil() && env.as_aligned_bytes(iter).is_none() {
            return None;
        }
    }
    Some(out)
}

/// Reads an Erlang string/chardata argument (for `os:getenv`, `os:putenv`, `re` charlists).
#[cfg(feature = "regex")]
fn read_os_string(env: &mut CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<String> {
    if let Some(bytes) = env.as_aligned_bytes(term) {
        return std::str::from_utf8(&bytes).ok().map(str::to_owned);
    }
    let cps = env
        .try_fold_list(term, Vec::new(), |mut acc, item| {
            let cp = env
                .as_u64(item)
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
#[cfg(feature = "regex")]
fn read_re_bytes(
    env: &mut CoreBifEnv<'_, '_, '_>,
    term: RawWord,
    unicode: bool,
) -> Option<Vec<u8>> {
    if let Some(bytes) = env.as_aligned_bytes(term) {
        return Some(bytes.into_vec());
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
            if let Some(bytes) = env.as_aligned_bytes(cur) {
                out.push_str(std::str::from_utf8(&bytes).ok()?);
                continue;
            }
            let (head, tail) = env.as_cons(cur)?;
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(cp) = env.as_u64(head).and_then(|v| u32::try_from(v).ok()) {
                out.push(char::from_u32(cp)?);
            } else {
                stack.push(head);
            }
        }
        Some(out.into_bytes())
    } else {
        flatten_iodata_ref(env, term)
    }
}

fn read_u32_arg(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<u32> {
    if let Some(u) = env.as_u64(term) {
        return u32::try_from(u).ok();
    }
    let (neg, limbs) = env.as_integer_sign_magnitude(term)?;
    if neg {
        return None;
    }
    match limbs.as_slice() {
        [] => Some(0),
        [w] => u32::try_from(*w).ok(),
        _ => None,
    }
}

fn read_c_int_arg(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<c_int> {
    env.as_i64(term).and_then(|v| c_int::try_from(v).ok())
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

fn parse_time_unit(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<TimeUnitHz> {
    if let Some(name) = env.atom_str(term) {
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
    if let Some(hz) = env.as_i64(term) {
        return (hz > 0).then_some(TimeUnitHz::Small(i128::from(hz)));
    }
    match env.as_integer_sign_magnitude(term)? {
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    ns: i64,
    unit: &TimeUnitHz,
) -> BifRet<'call> {
    let (negative, limbs) = scale_ns_to_unit(ns, unit);
    match limbs.as_slice() {
        [] => env.ret_raw(RawWord::small(0)),
        [magnitude] if *magnitude <= i64::MAX as u64 => {
            let value = *magnitude as i64;
            let w = env.alloc_i64(if negative { -value } else { value });
            env.ret_raw(w)
        }
        _ => match env.alloc_bigint_from_limbs(negative, &limbs) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        },
    }
}

fn monotonic_ns() -> i128 {
    i128::from(dreamvm_core_heap::clock::monotonic_time_ns())
}

fn system_ns() -> i128 {
    i128::from(dreamvm_core_heap::clock::system_time_ns())
}

fn impl_erlang_monotonic_time_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = env.alloc_i64(monotonic_ns() as i64);
    env.ret_raw(w)
}

/// `os:perf_counter/0`: the OS performance counter in nanoseconds
/// (`erts_sys_perf_counter`, `CLOCK_MONOTONIC` on Linux), not Erlang monotonic time.
fn impl_os_perf_counter_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let w = env.alloc_i64(
        now.tv_sec
            .saturating_mul(1_000_000_000)
            .saturating_add(now.tv_nsec),
    );
    env.ret_raw(w)
}

fn impl_erlang_monotonic_time_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(unit) = args.first().and_then(|v| parse_time_unit(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_scaled_time(env, monotonic_ns() as i64, &unit)
}

fn impl_erlang_system_time_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = env.alloc_i64(system_ns() as i64);
    env.ret_raw(w)
}

fn impl_erlang_system_time_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(unit) = args.first().and_then(|v| parse_time_unit(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_scaled_time(env, system_ns() as i64, &unit)
}

fn impl_erlang_time_offset_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = env.alloc_i64((system_ns() - monotonic_ns()) as i64);
    env.ret_raw(w)
}

fn impl_erlang_time_offset_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(unit) = args.first().and_then(|v| parse_time_unit(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    return_scaled_time(env, (system_ns() - monotonic_ns()) as i64, &unit)
}

fn impl_erts_internal_time_unit_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = env.alloc_i64(1_000_000_000);
    env.ret_raw(w)
}

fn impl_erlang_unique_integer_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let v = dreamvm_core_heap::clock::next_monotonic_unique() - (1_i64 << 46);
    let w = env.alloc_i64(v);
    env.ret_raw(w)
}

fn impl_erlang_unique_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [opts] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    // One strictly increasing sequence serves `monotonic` and plain unique integers alike.
    let mut positive = false;
    let ok = env
        .try_fold_list(opts.raw(), (), |(), elem| {
            match env.atom_str(elem).as_deref() {
                Some("positive") => {
                    positive = true;
                    Ok(())
                }
                Some("monotonic") => Ok(()),
                _ => Err(()),
            }
        })
        .ok()
        .flatten()
        .is_some();
    if !ok {
        return BifRet::err(BifErr::BadArg);
    }
    let seq = dreamvm_core_heap::clock::next_monotonic_unique();
    let v = if positive { seq } else { seq - (1_i64 << 46) };
    let w = env.alloc_i64(v);
    env.ret_raw(w)
}

fn impl_erlang_timestamp_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (mega, secs, micro) = us_to_triple(os_system_time_us());
    let m = env.alloc_i64(mega);
    let s = env.alloc_i64(secs);
    let u = env.alloc_i64(micro);
    let tup = env.ctx.heap.alloc_tuple(&[m, s, u]);
    env.ret_raw(tup)
}

fn impl_erlang_now_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let chosen = dreamvm_core_heap::clock::erlang_now_us();
    let (mega, secs, micro) = us_to_triple(chosen);
    let m = env.alloc_i64(mega);
    let s = env.alloc_i64(secs);
    let u = env.alloc_i64(micro);
    let tup = env.ctx.heap.alloc_tuple(&[m, s, u]);
    env.ret_raw(tup)
}

fn build_datetime<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    y: i64,
    mo: u32,
    d: u32,
    h: u32,
    mi: u32,
    s: u32,
) -> BifRet<'call> {
    let yw = env.alloc_i64(y);
    let mow = env.alloc_i64(i64::from(mo));
    let dw = env.alloc_i64(i64::from(d));
    let date = env.ctx.heap.alloc_tuple(&[yw, mow, dw]);
    let hw = env.alloc_i64(i64::from(h));
    let miw = env.alloc_i64(i64::from(mi));
    let sw = env.alloc_i64(i64::from(s));
    let time = env.ctx.heap.alloc_tuple(&[hw, miw, sw]);
    let dt = env.ctx.heap.alloc_tuple2(date, time);
    env.ret_raw(dt)
}

fn parse_datetime_arg(
    env: &CoreBifEnv<'_, '_, '_>,
    term: RawWord,
) -> Option<(i64, u32, u32, u32, u32, u32)> {
    if env.tuple_len(term) != Some(2) {
        return None;
    }
    let dt = env.tuple_element(term, 0)?;
    let tm = env.tuple_element(term, 1)?;
    if env.tuple_len(dt) != Some(3) || env.tuple_len(tm) != Some(3) {
        return None;
    }
    let y = env.as_i64(env.tuple_element(dt, 0)?)?;
    let mo = u32::try_from(env.as_i64(env.tuple_element(dt, 1)?)?).ok()?;
    let d = u32::try_from(env.as_i64(env.tuple_element(dt, 2)?)?).ok()?;
    let h = u32::try_from(env.as_i64(env.tuple_element(tm, 0)?)?).ok()?;
    let mi = u32::try_from(env.as_i64(env.tuple_element(tm, 1)?)?).ok()?;
    let s = u32::try_from(env.as_i64(env.tuple_element(tm, 2)?)?).ok()?;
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

/// Years ERTS's `universaltime_to_posixtime/1` accepts (`erl_time_sup.c`).
const UNIVERSAL_YEARS: std::ops::RangeInclusive<i64> = 1600..=(i32::MAX as i64 - 1);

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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let now = Local::now();
    let y = env.alloc_i64(i64::from(now.year()));
    let m = env.alloc_i64(i64::from(now.month()));
    let d = env.alloc_i64(i64::from(now.day()));
    let tup = env.ctx.heap.alloc_tuple(&[y, m, d]);
    env.ret_raw(tup)
}

fn impl_erlang_time_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let now = Local::now();
    let h = env.alloc_i64(i64::from(now.hour()));
    let m = env.alloc_i64(i64::from(now.minute()));
    let s = env.alloc_i64(i64::from(now.second()));
    let tup = env.ctx.heap.alloc_tuple(&[h, m, s]);
    env.ret_raw(tup)
}

fn impl_erlang_localtime_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let now = Local::now();
    build_datetime(
        env,
        i64::from(now.year()),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

fn impl_erlang_universaltime_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let now = Utc::now();
    build_datetime(
        env,
        i64::from(now.year()),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

fn impl_erlang_posixtime_to_universaltime_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(secs) = args.first().and_then(|v| env.as_i64(v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (y, mo, d, h, mi, s) = crate::time_calendar::posix_to_calendar(secs);
    build_datetime(env, y, mo, d, h, mi, s)
}

fn impl_erlang_universaltime_to_posixtime_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((y, mo, d, h, mi, s)) = args.first().and_then(|v| parse_datetime_arg(env, v.raw()))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if !UNIVERSAL_YEARS.contains(&y) {
        return BifRet::err(BifErr::BadArg);
    }
    let w = env.alloc_i64(calendar_to_posix(y, mo, d, h, mi, s));
    env.ret_raw(w)
}

fn impl_erlang_universaltime_to_localtime_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some((y, mo, d, h, mi, s)) = args
        .first()
        .and_then(|v| parse_datetime_arg(env, v.raw()))
        .and_then(universal_to_local)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    build_datetime(env, y, mo, d, h, mi, s)
}

fn impl_erlang_localtime_to_universaltime_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    local_to_universaltime(env, args, None)
}

fn impl_erlang_localtime_to_universaltime_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let isdst = match args.get(1).and_then(|v| env.atom_str(v.raw())).as_deref() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some("undefined") => None,
        _ => return BifRet::err(BifErr::BadArg),
    };
    local_to_universaltime(env, args, isdst)
}

fn local_to_universaltime<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    isdst: Option<bool>,
) -> BifRet<'call> {
    let Some((y, mo, d, h, mi, s)) = args
        .first()
        .and_then(|v| parse_datetime_arg(env, v.raw()))
        .and_then(|local| local_to_universal(local, isdst))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    build_datetime(env, y, mo, d, h, mi, s)
}

// ============================================================================
// 2. `os:*` BIFs
// ============================================================================

fn env_is_latin1() -> bool {
    use dreamvm_resources::vm_settings::{NativeNameEncoding, with_current_or_fallback};
    with_current_or_fallback(|settings| {
        settings.native_name_encoding() == Some(NativeNameEncoding::Latin1)
    })
}

/// ERTS's native-filename form of an `os:*` environment key or value
/// (`erts_native_filename_need`, UTF-8 or Latin-1 per the VM's filename
/// encoding): a possibly deep list of non-zero code points. A top-level atom,
/// a binary, a NUL, an out-of-range code point, or an improper list is
/// `badarg`.
fn env_native_bytes(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<Vec<u8>> {
    if env.atom_str(term).is_some() {
        return None;
    }
    let latin1 = env_is_latin1();
    let mut out = Vec::new();
    let mut pending = vec![term];
    while let Some(list) = pending.pop() {
        // Walk one flat level; nested lists are processed after the rest of
        // this level is queued, so the output keeps the term's order.
        let mut level = Vec::new();
        env.try_fold_list(list, (), |(), item| {
            level.push(item);
            Ok::<_, ()>(())
        })
        .ok()??;
        for item in level.into_iter().rev() {
            pending.push(item);
        }
        while let Some(&item) = pending.last() {
            let Some(code) = env.as_i64(item) else {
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
fn env_key_bytes(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<Vec<u8>> {
    env_native_bytes(env, term).filter(|key| !key.contains(&b'='))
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

/// `erts_convert_native_to_filename`: in Latin-1 mode every native byte maps
/// directly to its code point; otherwise valid UTF-8 becomes its code points
/// and non-UTF-8 falls back to one code point per byte.
fn env_term_chars(value: &std::ffi::OsStr, latin1: bool) -> Vec<u32> {
    let bytes = value.as_encoded_bytes();
    if !latin1 && let Ok(text) = std::str::from_utf8(bytes) {
        return text.chars().map(u32::from).collect();
    }
    bytes.iter().map(|&b| u32::from(b)).collect()
}

fn impl_os_env_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let latin1 = env_is_latin1();
    let vars = dreamvm_resources::env_store::with_current(|e| e.snapshot());
    // ERTS conses each pair onto the result in key order, so the list
    // comes back in descending key order.
    let mut items = Vec::with_capacity(vars.len());
    for (k, v) in vars.iter().rev() {
        let Ok(kl) = char_list(env, &env_term_chars(k, latin1)) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        let Ok(vl) = char_list(env, &env_term_chars(v, latin1)) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        items.push(env.ctx.heap.alloc_tuple2(kl, vl));
    }
    match env.alloc_proper_list(&items) {
        Ok(list) => env.ret_raw(list),
        Err(e) => BifRet::err(e),
    }
}

fn char_list(env: &mut CoreBifEnv<'_, '_, '_>, chars: &[u32]) -> Result<RawWord, BifErr> {
    let items: Vec<RawWord> = chars.iter().map(|&c| env.alloc_i64(i64::from(c))).collect();
    env.alloc_proper_list(&items)
}

fn impl_os_getenv_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(key) = args.first().and_then(|v| env_key_bytes(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let key = os_string_from_bytes(key);
    let latin1 = env_is_latin1();
    match dreamvm_resources::env_store::with_current(|e| e.get(&key)) {
        Some(value) => {
            let chars = env_term_chars(&value, latin1);
            match char_list(env, &chars) {
                Ok(list) => env.ret_raw(list),
                Err(e) => BifRet::err(e),
            }
        }
        None => env.ret_atom_str("false"),
    }
}

fn impl_os_putenv_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(key), Some(value)) = (
        args.first().and_then(|v| env_key_bytes(env, v.raw())),
        args.get(1).and_then(|v| env_native_bytes(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (key, value) = (os_string_from_bytes(key), os_string_from_bytes(value));
    dreamvm_resources::env_store::with_current(|e| e.put(key, value));
    env.ret_atom_str("true")
}

fn impl_os_unsetenv_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(key) = args.first().and_then(|v| env_key_bytes(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let key = os_string_from_bytes(key);
    dreamvm_resources::env_store::with_current(|e| e.unset(&key));
    env.ret_atom_str("true")
}

fn impl_os_type_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (family, osname) = if cfg!(target_os = "macos") {
        ("unix", "darwin")
    } else if cfg!(target_os = "freebsd") {
        ("unix", "freebsd")
    } else if cfg!(windows) {
        ("win32", "nt")
    } else {
        ("unix", "linux")
    };
    let f = RawWord::atom(env.atoms.intern(family));
    let n = RawWord::atom(env.atoms.intern(osname));
    let tup = env.ctx.heap.alloc_tuple2(f, n);
    env.ret_raw(tup)
}

fn impl_os_version_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (maj, min, rel) = crate::os_info::os_version_triple();
    let a = env.alloc_i64(maj);
    let c = env.alloc_i64(min);
    let d = env.alloc_i64(rel);
    let tup = env.ctx.heap.alloc_tuple(&[a, c, d]);
    env.ret_raw(tup)
}

fn impl_os_getpid_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let pid_str = std::process::id().to_string();
    match env.alloc_charlist(&pid_str) {
        Ok(list) => env.ret_raw(list),
        Err(e) => BifRet::err(e),
    }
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_resources::os_signal::{Disposition, OsSignal};

    let disposition = match args.get(1).and_then(|v| env.atom_str(v.raw())).as_deref() {
        Some("default") => Disposition::Default,
        Some("ignore") => Disposition::Ignore,
        Some("handle") => Disposition::Handle,
        _ => {
            set_error_cause("badopt");
            return BifRet::err(BifErr::BadArg);
        }
    };
    let Some(signal) = args
        .first()
        .and_then(|v| env.atom_str(v.raw()))
        .and_then(|name| OsSignal::from_set_signal_name(&name))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match dreamvm_resources::os_signal::set_signal(signal, disposition) {
        Ok(()) | Err(dreamvm_resources::os_signal::SetError::NotOwner) => env.ret_atom_str("ok"),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

// ============================================================================
// 3. Checksums, Display, Memory, System Flag, & `code:*` Coverage
// ============================================================================

fn impl_erlang_md5_init_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_bytes(&Md5Context::new().to_bytes())
}

fn impl_erlang_md5_update_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(mut ctx) = args
        .first()
        .and_then(|v| env.as_aligned_bytes(v.raw()))
        .and_then(|b| Md5Context::from_bytes(&b))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(data) = args.get(1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !stream_iodata_ref(env, data.raw(), |chunk| ctx.feed(chunk)) {
        return BifRet::err(BifErr::BadArg);
    }
    env.ret_bytes(&ctx.to_bytes())
}

fn impl_erlang_md5_final_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(ctx) = args
        .first()
        .and_then(|v| env.as_aligned_bytes(v.raw()))
        .and_then(|b| Md5Context::from_bytes(&b))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    env.ret_bytes(&ctx.finalize())
}

fn impl_erlang_crc32_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut crc = 0u32;
    if !stream_iodata_ref(env, data.raw(), |chunk| crc = crc32_bytes(crc, chunk)) {
        return BifRet::err(BifErr::BadArg);
    }
    let w = env.alloc_u64(u64::from(crc));
    env.ret_raw(w)
}

fn impl_erlang_crc32_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(old_crc) = args.first().and_then(|v| read_u32_arg(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(data) = args.get(1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut crc = old_crc;
    if !stream_iodata_ref(env, data.raw(), |chunk| crc = crc32_bytes(crc, chunk)) {
        return BifRet::err(BifErr::BadArg);
    }
    let w = env.alloc_u64(u64::from(crc));
    env.ret_raw(w)
}

fn impl_erlang_crc32_combine_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(c1), Some(c2), Some(l2)) = (
        args.first().and_then(|v| read_u32_arg(env, v.raw())),
        args.get(1).and_then(|v| read_u32_arg(env, v.raw())),
        args.get(2).and_then(|v| read_u32_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = env.alloc_u64(u64::from(crc32_combine(c1, c2, u64::from(l2))));
    env.ret_raw(w)
}

fn impl_erlang_adler32_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut adler = 1u32;
    if !stream_iodata_ref(env, data.raw(), |chunk| {
        adler = adler32_update(adler, chunk)
    }) {
        return BifRet::err(BifErr::BadArg);
    }
    let w = env.alloc_u64(u64::from(adler));
    env.ret_raw(w)
}

fn impl_erlang_adler32_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(old_adler) = args.first().and_then(|v| read_u32_arg(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(data) = args.get(1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut adler = old_adler;
    if !stream_iodata_ref(env, data.raw(), |chunk| {
        adler = adler32_update(adler, chunk)
    }) {
        return BifRet::err(BifErr::BadArg);
    }
    let w = env.alloc_u64(u64::from(adler));
    env.ret_raw(w)
}

fn impl_erlang_adler32_combine_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(a1), Some(a2), Some(l2)) = (
        args.first().and_then(|v| read_u32_arg(env, v.raw())),
        args.get(1).and_then(|v| read_u32_arg(env, v.raw())),
        args.get(2).and_then(|v| read_u32_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let res = if l2 == 0 {
        a1
    } else {
        adler32_combine(a1, a2, u64::from(l2))
    };
    let w = env.alloc_u64(u64::from(res));
    env.ret_raw(w)
}

fn impl_erlang_iolist_to_iovec_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(root) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if root.is_nil() {
        return env.ret_raw(RawWord::nil());
    }
    if env.as_aligned_bytes(root).is_some() {
        return match env.alloc_proper_list(&[root]) {
            Ok(list) => env.ret_raw(list),
            Err(e) => BifRet::err(e),
        };
    }
    let Some(bytes) = flatten_iodata_ref(env, root) else {
        return BifRet::err(BifErr::BadArg);
    };
    if bytes.is_empty() {
        env.ret_raw(RawWord::nil())
    } else {
        let Ok(bin) = env.alloc_bytes(&bytes) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        match env.alloc_proper_list(&[bin]) {
            Ok(list) => env.ret_raw(list),
            Err(e) => BifRet::err(e),
        }
    }
}

fn impl_erlang_is_builtin_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // OTP `bif.c::is_builtin_3` requires atoms for M/F and a small integer for
    // Arity (`badarg` on non-atoms or bignums); negative or out-of-range small
    // arities return `false`.
    let (Some(m), Some(f), Some(a)) = (
        args.first().and_then(|v| env.atom_str(v.raw())),
        args.get(1).and_then(|v| env.atom_str(v.raw())),
        args.get(2).and_then(|v| v.as_small()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let yes = u32::try_from(a).ok().is_some_and(|arity| {
        if !crate::is_canonical_bif(&m, &f, arity) {
            return false;
        }
        let Ok(ar8) = u8::try_from(arity) else {
            return false;
        };
        if (dreamvm_core_bif::required_surface_for_mfa(&m, &f, ar8) as u8)
            > (env.sandbox_surface as u8)
        {
            return false;
        }
        if let Some(slot) = dreamvm_core_bif::CoreBifRegistry::resolve_by_names(&m, &f, ar8) {
            return env.bif_visibility.is_slot_allowed(slot);
        }
        true
    });
    env.ret_atom_str(if yes { "true" } else { "false" })
}

fn impl_erlang_display_string_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(t) = args.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    // `display_string/1` is `display_string(stderr, String)` (erlang.erl).
    display_string(env, DisplayDevice::Stderr, None, t.raw())
}

/// `erlang:display_string/2` (`display_string_2` in `bif.c`).
///
/// The device is checked first, and `stdin`, which injects the bytes as terminal
/// input with TIOCSTI, opens `/dev/tty` before the string is looked at. A
/// string is a binary of whole bytes, written as is, or a proper list of Unicode
/// scalars, written as UTF-8. Interrupted and blocked writes are retried; any
/// other host failure raises `badarg` with its POSIX name as the error cause.
fn impl_erlang_display_string_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let device = match args.first().and_then(|v| env.atom_str(v.raw())).as_deref() {
        Some("stdout") => DisplayDevice::Stdout,
        Some("stderr") => DisplayDevice::Stderr,
        Some("stdin") if crate::display_string_ffi::SUPPORTED => DisplayDevice::Stdin,
        _ => return BifRet::err(BifErr::BadArg),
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
                return display_failure(&error);
            }
        }
    } else {
        None
    };
    let Some(t) = args.get(1) else {
        return BifRet::err(BifErr::BadArg);
    };
    display_string(env, device, terminal, t.raw())
}

#[derive(Clone, Copy)]
enum DisplayDevice {
    Stdout,
    Stderr,
    Stdin,
}

fn display_string<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    device: DisplayDevice,
    terminal: Option<std::fs::File>,
    string: RawWord,
) -> BifRet<'call> {
    let Some(bytes) = display_string_bytes(env, string) else {
        return BifRet::err(BifErr::BadArg);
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
        (DisplayDevice::Stdin, None) => return BifRet::err(BifErr::BadArg),
    };
    match written {
        Ok(()) => env.ret_atom_str("true"),
        Err(error) => display_failure(&error),
    }
}

/// The bytes `display_string` writes: a binary of whole bytes as is, or a proper
/// list of Unicode scalars as UTF-8. Nested lists and binaries in a list are not
/// strings.
fn display_string_bytes(env: &mut CoreBifEnv<'_, '_, '_>, string: RawWord) -> Option<Vec<u8>> {
    if let Some(bytes) = env.as_aligned_bytes(string) {
        return Some(bytes.into_vec());
    }
    let mut out = String::new();
    let mut cur = string;
    while !cur.is_nil() {
        let (head, tail) = env.as_cons(cur)?;
        let scalar = env.as_u64(head).and_then(|v| u32::try_from(v).ok())?;
        out.push(char::from_u32(scalar)?);
        cur = tail;
    }
    Some(out.into_bytes())
}

/// `badarg` with the failure's POSIX name as the error cause.
fn display_failure<'call>(error: &std::io::Error) -> BifRet<'call> {
    // `erl_errno_id`: an errno ERTS has no name for is `unknown`.
    let name = error
        .raw_os_error()
        .map(rustix::io::Errno::from_raw_os_error)
        .and_then(crate::prim_tty_nif::errno_atom)
        .unwrap_or("unknown");
    set_error_cause(name);
    BifRet::err(BifErr::BadArg)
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_atom_str("false")
}

fn impl_code_coverage_unsupported<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::err(BifErr::BadArg)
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

/// Marks a freed atomics array retired so a thread cache stops serving it.
fn atomics_retire_dtor() -> dreamvm_core_heap::cold_resources::ResourceDtor {
    Box::new(|any| {
        if let Some(slot) = any.downcast_ref::<AtomicsSlot>() {
            slot.0.retired.store(true, Ordering::Release);
        }
    })
}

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
    use dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap;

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
    let (cold, _holder) = env.resources.alloc_resource_arc_sized(
        Arc::new(AtomicsSlot(res)),
        Some(atomics_retire_dtor()),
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
///
/// When `stripes > 1`, stripe `0` is the single shared base cell written by
/// `put/3`, and stripes `1..=stripes` are the per-thread `add/3` cells
/// (matching OTP `erl_bif_counters.c`). Overlapping `put` calls therefore
/// overwrite one shared authority instead of leaving summed corrections across
/// distinct writer stripes.
struct CoreCountersRes {
    len: usize,
    stripes: usize,
    total_stripes: usize,
    blocks_per_stripe: usize,
    retired: AtomicBool,
    blocks: Box<[CounterCacheBlock]>,
}

impl CoreCountersRes {
    fn try_new(len: usize, stripes: usize) -> Option<Arc<Self>> {
        let stripes = stripes.clamp(1, COUNTER_WC_MAX_STRIPES).next_power_of_two();
        let total_stripes = if stripes == 1 { 1 } else { stripes + 1 };
        let blocks_per_stripe = len.div_ceil(8);
        let total_blocks = blocks_per_stripe.checked_mul(total_stripes)?;
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(total_blocks).ok()?;
        blocks.resize_with(total_blocks, CounterCacheBlock::default);
        Some(Arc::new(Self {
            len,
            stripes,
            total_stripes,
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
        for _ in 0..self.total_stripes {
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
        let s = if self.stripes == 1 {
            0
        } else {
            1 + (stripe & (self.stripes - 1))
        };
        if let Some(blk) = self.blocks.get(s * self.blocks_per_stripe + (idx >> 3)) {
            blk.0[idx & 7].fetch_add(delta, Ordering::Relaxed);
        }
        Some(())
    }

    #[inline(always)]
    fn put(&self, idx: usize, val: i64) -> Option<()> {
        if idx >= self.len {
            return None;
        }
        if self.stripes == 1 {
            self.cell(0, idx).store(val, Ordering::Relaxed);
            return Some(());
        }
        let adds = (1..=self.stripes).fold(0i64, |sum, s| {
            sum.wrapping_add(self.cell(s, idx).load(Ordering::Relaxed))
        });
        self.cell(0, idx)
            .store(val.wrapping_sub(adds), Ordering::Relaxed);
        Some(())
    }
}

struct CountersSlot(Arc<CoreCountersRes>);

/// Marks a freed counters array retired so a thread cache stops serving it.
fn counters_retire_dtor() -> dreamvm_core_heap::cold_resources::ResourceDtor {
    Box::new(|any| {
        if let Some(slot) = any.downcast_ref::<CountersSlot>() {
            slot.0.retired.store(true, Ordering::Release);
        }
    })
}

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
    use dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap;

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
    let total_stripes = if stripes == 1 { 1 } else { stripes + 1 };
    if size > u64::MAX / (8 * total_stripes as u64) {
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
    let (cold, _holder) = env.resources.alloc_resource_arc_sized(
        Arc::new(CountersSlot(arc)),
        Some(counters_retire_dtor()),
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
    if with_counters(env, *ref_v, |c, _| c.put(idx, val)).is_some() {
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
    use dreamvm_core_bif::yielding::decline_call;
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
    use dreamvm_core_bif::yielding::decline_call;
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
    use dreamvm_core_bif::yielding::decline_call;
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
    use dreamvm_core_bif::yielding::decline_call;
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
            with_counters(env, env.ctx.brand_raw(inner_ref), |c, _| c.put(idx, val)).is_some()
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

#[cfg(feature = "regex")]
mod re_support {
    use super::*;

    pub(super) struct CoreRegexRes {
        pub(super) program: Arc<CompiledRegex>,
    }

    fn parse_re_compile_opt(
        env: &CoreBifEnv<'_, '_, '_>,
        elem: RawWord,
        flags: &mut CompileFlags,
    ) -> Result<bool, ()> {
        if let Some(atom) = env.atom_str(elem) {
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
        if env.tuple_len(elem) == Some(2)
            && env
                .tuple_element(elem, 0)
                .is_some_and(|t| env.is_atom_str(t, "newline"))
        {
            let nl = env
                .tuple_element(elem, 1)
                .and_then(|t| env.atom_str(t))
                .and_then(|s| NewlineConvention::from_atom(&s))
                .ok_or(())?;
            flags.newline = nl;
            return Ok(true);
        }
        Ok(false)
    }

    fn parse_capture_spec(env: &mut CoreBifEnv<'_, '_, '_>, val: RawWord) -> Option<CaptureSpec> {
        if let Some(a) = env.atom_str(val) {
            return match a.as_str() {
                "all" => Some(CaptureSpec::All),
                "first" => Some(CaptureSpec::First),
                "none" => Some(CaptureSpec::None),
                "all_but_first" => Some(CaptureSpec::AllButFirst),
                "all_names" => Some(CaptureSpec::AllNames),
                _ => None,
            };
        }
        let mut keys = Vec::new();
        let mut cur = val;
        while !cur.is_nil() {
            let (item, tail) = env.as_cons(cur)?;
            cur = tail;
            if let Some(idx) = env.as_i64(item) {
                // A group number is a C `int` (`term_to_int` in erl_bif_re.c).
                if idx >= 0 && idx <= i64::from(i32::MAX) {
                    keys.push(CaptureKey::Index(idx as usize));
                    continue;
                }
                return None;
            }
            if let Some(a) = env.atom_str(item) {
                keys.push(CaptureKey::Name(a));
                continue;
            }
            if let Some(s) = read_os_string(env, item) {
                keys.push(CaptureKey::Name(s));
                continue;
            }
            return None;
        }
        Some(CaptureSpec::Named(keys))
    }

    fn parse_re_run_options(
        env: &mut CoreBifEnv<'_, '_, '_>,
        opts_term: RawWord,
    ) -> Result<(CompileFlags, RunOptions), WorkerFailure> {
        let mut cflags = CompileFlags::default();
        let mut ropts = RunOptions::default();
        let Some(elems) = env
            .try_fold_list(opts_term, Vec::new(), |mut acc, elem| {
                acc.push(elem);
                Ok::<_, ()>(acc)
            })
            .ok()
            .flatten()
        else {
            return Err(WorkerFailure::Badarg);
        };
        for elem in elems {
            match parse_re_compile_opt(env, elem, &mut cflags) {
                Ok(true) => {
                    let is_anchored = env.is_atom_str(elem, "anchored");
                    let is_nl_or_bsr = env.is_atom_str(elem, "bsr_anycrlf")
                        || env.is_atom_str(elem, "bsr_unicode")
                        || (env.tuple_len(elem) == Some(2)
                            && env
                                .tuple_element(elem, 0)
                                .is_some_and(|t| env.is_atom_str(t, "newline")));
                    if is_anchored {
                        ropts.anchored = true;
                    } else if is_nl_or_bsr {
                        if env.is_atom_str(elem, "bsr_anycrlf") {
                            ropts.bsr = Some(BsrMode::AnyCrLf);
                        } else if env.is_atom_str(elem, "bsr_unicode") {
                            ropts.bsr = Some(BsrMode::Unicode);
                        } else {
                            ropts.newline = Some(cflags.newline);
                        }
                    } else if env.is_atom_str(elem, "export") {
                        return Err(WorkerFailure::Badopt);
                    } else {
                        ropts.compile_only_opt = true;
                    }
                    continue;
                }
                Ok(false) => {}
                Err(()) => return Err(WorkerFailure::Badopt),
            }
            if let Some(a) = env.atom_str(elem) {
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
            if env.tuple_len(elem) == Some(2) {
                let Some(k) = env.tuple_element(elem, 0).and_then(|t| env.atom_str(t)) else {
                    return Err(WorkerFailure::Badopt);
                };
                let v = env.tuple_element(elem, 1).ok_or(WorkerFailure::Badopt)?;
                match k.as_str() {
                    "offset" => {
                        let off = env
                            .as_i64(v)
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or(WorkerFailure::Badopt)?;
                        ropts.offset = off;
                    }
                    "capture" => {
                        ropts.capture_spec =
                            parse_capture_spec(env, v).ok_or(WorkerFailure::Badopt)?;
                        // OTP's two-element `{capture, Spec}` resets the return
                        // type to `index`, overriding any earlier 3-tuple.
                        ropts.capture_type = CaptureType::Index;
                    }
                    "match_limit" => {
                        // `term_to_int`: a C `int`, and not negative.
                        let n = env.as_i64(v).ok_or(WorkerFailure::Badopt)?;
                        if n < 0 || n > i64::from(i32::MAX) {
                            return Err(WorkerFailure::Badopt);
                        }
                        ropts.match_limit = Some(n as u32);
                    }
                    "match_limit_recursion" => {
                        let n = env.as_i64(v).ok_or(WorkerFailure::Badopt)?;
                        if n < 0 || n > i64::from(i32::MAX) {
                            return Err(WorkerFailure::Badopt);
                        }
                        ropts.match_limit_recursion = Some(n as u32);
                    }
                    _ => return Err(WorkerFailure::Badopt),
                }
                continue;
            }
            if env.tuple_len(elem) == Some(3)
                && env
                    .tuple_element(elem, 0)
                    .is_some_and(|t| env.is_atom_str(t, "capture"))
            {
                let v1 = env.tuple_element(elem, 1).ok_or(WorkerFailure::Badopt)?;
                let v2 = env
                    .tuple_element(elem, 2)
                    .and_then(|t| env.atom_str(t))
                    .ok_or(WorkerFailure::Badopt)?;
                ropts.capture_spec = parse_capture_spec(env, v1).ok_or(WorkerFailure::Badopt)?;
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

    fn inspect_compiled_mp(
        env: &CoreBifEnv<'_, '_, '_>,
        pat_term: RawWord,
    ) -> Option<Result<InspectedMp, ()>> {
        let arity = env.tuple_len(pat_term)?;
        if arity != 5 {
            return Some(Err(()));
        }
        if !env
            .tuple_element(pat_term, 0)
            .is_some_and(|t| env.is_atom_str(t, "re_pattern"))
        {
            return Some(Err(()));
        }
        let Some(nsub) = env.tuple_element(pat_term, 1).and_then(|t| env.as_i64(t)) else {
            return Some(Err(()));
        };
        let Some(uni) = env.tuple_element(pat_term, 2).and_then(|t| env.as_i64(t)) else {
            return Some(Err(()));
        };
        let Some(_crlf) = env.tuple_element(pat_term, 3).and_then(|t| env.as_i64(t)) else {
            return Some(Err(()));
        };
        let Some(prog) = env
            .tuple_element(pat_term, 4)
            .and_then(|t| env.with_resource::<CoreRegexRes, _>(t, |r| r.program.clone()))
        else {
            return Some(Err(()));
        };
        Some(Ok((prog, nsub, uni != 0)))
    }

    /// `{re_pattern, Captures, Unicode, CRLF, Program}`, as `re:compile/2` returns it.
    fn build_mp(
        env: &mut CoreBifEnv<'_, '_, '_>,
        program: Arc<CompiledRegex>,
    ) -> Result<RawWord, BifErr> {
        let nsub = program.engine.nsub();
        let uni = i64::from(program.flags.unicode);
        let crlf = i64::from(program.engine.crlf(program.flags.newline));
        let tag = RawWord::atom(env.atoms.intern("re_pattern"));
        let ns = env.alloc_i64(nsub);
        let uw = env.alloc_i64(uni);
        let cw = env.alloc_i64(crlf);
        let res = env.alloc_resource(CoreRegexRes { program });
        env.alloc_tuple(&[tag, ns, uw, cw, res])
    }

    fn build_mp_tuple<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        program: Arc<CompiledRegex>,
        wrap_ok: bool,
    ) -> BifRet<'call> {
        let mp = match build_mp(env, program) {
            Ok(m) => m,
            Err(e) => return BifRet::err(e),
        };
        if wrap_ok {
            env.ret_ok_tuple(mp)
        } else {
            env.ret_raw(mp)
        }
    }

    pub(super) fn impl_re_version_0<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        env.ret_bytes(b"fancy-regex-0.18.0 (PCRE-subset/Rust)")
    }

    fn impl_re_compile_common<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
        has_opts: bool,
    ) -> BifRet<'call> {
        let mut flags = CompileFlags::default();
        if has_opts {
            let Some(opts_t) = args.get(1) else {
                return BifRet::err(BifErr::BadArg);
            };
            let Some(elems) = env
                .try_fold_list(opts_t.raw(), Vec::new(), |mut acc, e| {
                    acc.push(e);
                    Ok::<_, ()>(acc)
                })
                .ok()
                .flatten()
            else {
                // Options that are not a proper list are invalid options too.
                set_error_cause("badopt");
                return BifRet::err(BifErr::BadArg);
            };
            for elem in elems {
                if !matches!(parse_re_compile_opt(env, elem, &mut flags), Ok(true)) {
                    set_error_cause("badopt");
                    return BifRet::err(BifErr::BadArg);
                }
            }
        }
        let Some(pat_t) = args.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(src_bytes) = read_re_bytes(env, pat_t.raw(), flags.unicode) else {
            return BifRet::err(BifErr::BadArg);
        };
        let compiled = match std::str::from_utf8(&src_bytes) {
            Err(error) if flags.unicode => Err(RegexError::Utf8(error.valid_up_to())),
            _ => {
                let Ok(text) = decode_pattern(&src_bytes, flags.unicode) else {
                    return BifRet::err(BifErr::BadArg);
                };
                compile_engine(&text, &flags).map(|engine| (engine, text))
            }
        };
        match compiled {
            Ok((engine, text)) => {
                if flags.export {
                    let mut header = *b"re-PCRE2\0\0\0\0\0\0";
                    header[13] = u8::from(flags.unicode);
                    let opts_w = args.get(1).map(|v| v.raw()).unwrap_or_else(RawWord::nil);
                    let tag = RawWord::atom(env.atoms.intern("re_exported_pattern"));
                    let Ok(hdr) = env.alloc_bytes(&header) else {
                        return BifRet::err(BifErr::SystemLimit);
                    };
                    let Ok(src) = env.alloc_bytes(&src_bytes) else {
                        return BifRet::err(BifErr::SystemLimit);
                    };
                    let Ok(empty) = env.alloc_bytes(&[]) else {
                        return BifRet::err(BifErr::SystemLimit);
                    };
                    let exp = env.ctx.heap.alloc_tuple(&[tag, hdr, src, opts_w, empty]);
                    return env.ret_ok_tuple(exp);
                }
                build_mp_tuple(env, CompiledRegex::new(engine, text, flags), true)
            }
            Err(err) => {
                let (msg_s, pos_i) = error_message(&err);
                let Ok(msg) = env.alloc_charlist(&msg_s) else {
                    return BifRet::err(BifErr::SystemLimit);
                };
                let pos = env.alloc_i64(pos_i);
                let inner = env.ctx.heap.alloc_tuple2(msg, pos);
                env.ret_error_tuple(inner)
            }
        }
    }

    pub(super) fn impl_re_compile_1<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        impl_re_compile_common(env, args, false)
    }

    pub(super) fn impl_re_compile_2<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        impl_re_compile_common(env, args, true)
    }

    pub(super) fn impl_re_import_1<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(exp) = args.first().map(|v| v.raw()) else {
            return BifRet::err(BifErr::BadArg);
        };
        if env.tuple_len(exp) != Some(5)
            || !env
                .tuple_element(exp, 0)
                .is_some_and(|t| env.is_atom_str(t, "re_exported_pattern"))
        {
            return BifRet::err(BifErr::BadArg);
        }
        // `re_import_1`: a header of at least 14 bytes titled `re-PCRE2`. Encode version 1
        // carries PCRE2's serialized program, whose CRC32 the header holds; this engine
        // cannot load that, so it compiles the source, as OTP does for another version.
        let Some(header) = env
            .tuple_element(exp, 1)
            .and_then(|t| env.as_aligned_bytes(t))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        if header.len() < 14 || &header[..8] != b"re-PCRE2" {
            return BifRet::err(BifErr::BadArg);
        }
        if header[12] == 1 {
            let Some(encoded) = env
                .tuple_element(exp, 4)
                .and_then(|t| env.as_aligned_bytes(t))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            let checksum = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
            if checksum != crate::checksum::crc32_bytes(0, &encoded) {
                return BifRet::err(BifErr::BadArg);
            }
        }
        let Some(src_bytes) = env
            .tuple_element(exp, 2)
            .and_then(|t| env.as_aligned_bytes(t))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(opts_t) = env.tuple_element(exp, 3) else {
            return BifRet::err(BifErr::BadArg);
        };
        let mut flags = CompileFlags::default();
        let Some(elems) = env
            .try_fold_list(opts_t, Vec::new(), |mut acc, e| {
                acc.push(e);
                Ok::<_, ()>(acc)
            })
            .ok()
            .flatten()
        else {
            return BifRet::err(BifErr::BadArg);
        };
        for elem in elems {
            if !matches!(parse_re_compile_opt(env, elem, &mut flags), Ok(true)) {
                return BifRet::err(BifErr::BadArg);
            }
        }
        flags.export = false;
        let Ok(text) = decode_pattern(&src_bytes, flags.unicode) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Ok(engine) = compile_engine(&text, &flags) else {
            return BifRet::err(BifErr::BadArg);
        };
        build_mp_tuple(env, CompiledRegex::new(engine, text, flags), false)
    }

    pub(super) fn impl_re_inspect_2<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        if !args
            .get(1)
            .is_some_and(|v| env.is_atom_str(v.raw(), "namelist"))
        {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(Some(Ok((program, _, _)))) =
            args.first().map(|v| inspect_compiled_mp(env, v.raw()))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let names = program.engine.sorted_names();
        let tag = RawWord::atom(env.atoms.intern("namelist"));
        let mut bins = Vec::with_capacity(names.len());
        for n in &names {
            let Ok(w) = env.alloc_bytes(n.as_bytes()) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            bins.push(w);
        }
        let Ok(list) = env.alloc_proper_list(&bins) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        let tup = env.ctx.heap.alloc_tuple2(tag, list);
        env.ret_raw(tup)
    }

    enum SubjectBacking {
        AlignedBinary(RawWord),
        Owned(Vec<u8>),
    }

    fn read_subject_span(
        env: &CoreBifEnv<'_, '_, '_>,
        backing: &SubjectBacking,
        start: usize,
        end: usize,
    ) -> Option<Vec<u8>> {
        let len = end.checked_sub(start)?;
        match backing {
            SubjectBacking::AlignedBinary(bin_w) => {
                let read = env.turn_read();
                let view = dreamvm_core_heap::binary::read_binary_range(
                    &read,
                    read.brand(*bin_w),
                    start,
                    len,
                )?;
                Some(view.into_vec())
            }
            SubjectBacking::Owned(vec) => vec.get(start..end).map(<[u8]>::to_vec),
        }
    }

    fn build_capture_val(
        env: &mut CoreBifEnv<'_, '_, '_>,
        backing: &SubjectBacking,
        unicode: bool,
        cap: &crate::re::selected::Capture,
    ) -> Result<RawWord, BifErr> {
        match (cap.span, cap.ty) {
            (None, CaptureType::Index) => Ok(env
                .ctx
                .heap
                .alloc_tuple2(RawWord::small(-1), RawWord::small(0))),
            (None, CaptureType::Binary) => env.alloc_bytes(&[]),
            (None, CaptureType::List) => Ok(RawWord::nil()),
            (Some((start, end)), CaptureType::Index) => {
                let st = env.alloc_i64(start as i64);
                let ln = env.alloc_i64((end - start) as i64);
                Ok(env.ctx.heap.alloc_tuple2(st, ln))
            }
            (Some((start, end)), CaptureType::Binary) => {
                let slice = read_subject_span(env, backing, start, end).ok_or(BifErr::BadArg)?;
                env.alloc_bytes(&slice)
            }
            (Some((start, end)), CaptureType::List) => {
                let slice = read_subject_span(env, backing, start, end).ok_or(BifErr::BadArg)?;
                if let Some(fail) = cap.list_failure {
                    let tag = RawWord::atom(env.atoms.intern(if fail.incomplete {
                        "incomplete"
                    } else {
                        "error"
                    }));
                    let valid_len = fail.valid_end.saturating_sub(start).min(slice.len());
                    let prefix_str = std::str::from_utf8(&slice[..valid_len]).unwrap_or("");
                    let prefix = env.alloc_charlist(prefix_str)?;
                    let rem = env.alloc_bytes(&slice[valid_len..])?;
                    env.alloc_tuple(&[tag, prefix, rem])
                } else if unicode {
                    let s = std::str::from_utf8(&slice).unwrap_or("");
                    env.alloc_charlist(s)
                } else {
                    let cps: Vec<RawWord> = slice
                        .iter()
                        .map(|&byte| RawWord::small(i64::from(byte)))
                        .collect();
                    env.alloc_proper_list(&cps)
                }
            }
        }
    }

    fn run_single_or_global<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
        has_opts: bool,
        is_internal: bool,
    ) -> BifRet<'call> {
        if is_internal {
            let valid_bool = args
                .get(3)
                .and_then(|v| env.atom_str(v.raw()))
                .is_some_and(|s| matches!(s.as_str(), "true" | "false"));
            if !valid_bool {
                return BifRet::err(BifErr::BadArg);
            }
        }
        let (mut cflags, mut ropts) = if has_opts {
            let Some(opts_t) = args.get(2) else {
                return BifRet::err(BifErr::BadArg);
            };
            match parse_re_run_options(env, opts_t.raw()) {
                Ok(pair) => pair,
                // Any options `re:run` cannot parse, a non-list included, are `badopt`.
                Err(_) => {
                    set_error_cause("badopt");
                    return BifRet::err(BifErr::BadArg);
                }
            }
        } else {
            (CompileFlags::default(), RunOptions::default())
        };

        let Some(subj_t) = args.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(pat_t) = args.get(1) else {
            return BifRet::err(BifErr::BadArg);
        };

        let compiled_program: Arc<CompiledRegex>;
        let count_cap: Option<i64>;
        let unicode_mode: bool;

        match inspect_compiled_mp(env, pat_t.raw()) {
            Some(Err(())) => return BifRet::err(BifErr::BadArg),
            Some(Ok((prog, nsub, uni))) => {
                if ropts.compile_only_opt
                    || ropts
                        .newline
                        .is_some_and(|nl| Some(nl) != prog.engine.newline(prog.flags.newline))
                    || ropts.bsr.is_some_and(|b| b != prog.flags.bsr)
                {
                    return BifRet::err(BifErr::BadArg);
                }
                compiled_program = prog;
                count_cap = Some(nsub);
                unicode_mode = uni;
            }
            None => {
                unicode_mode = cflags.unicode;
                let Some(pat_bytes) = read_re_bytes(env, pat_t.raw(), unicode_mode) else {
                    return BifRet::err(BifErr::BadArg);
                };
                if !ropts.global {
                    cflags.notbol = ropts.notbol;
                    cflags.noteol = ropts.noteol;
                }
                let compiled = match std::str::from_utf8(&pat_bytes) {
                    Err(error) if unicode_mode => Err(RegexError::Utf8(error.valid_up_to())),
                    _ => {
                        let Ok(text) = decode_pattern(&pat_bytes, unicode_mode) else {
                            return BifRet::err(BifErr::BadArg);
                        };
                        compile_engine(&text, &cflags).map(|engine| (engine, text))
                    }
                };
                match compiled {
                    Ok((engine, text)) => {
                        count_cap = None;
                        compiled_program = CompiledRegex::new(engine, text, cflags);
                    }
                    Err(err) if ropts.report_errors => {
                        let (msg, pos) = error_message(&err);
                        let e_a = RawWord::atom(env.atoms.intern("error"));
                        let c_a = RawWord::atom(env.atoms.intern("compile"));
                        let Ok(m_w) = env.alloc_charlist(&msg) else {
                            return BifRet::err(BifErr::SystemLimit);
                        };
                        let p_w = env.alloc_i64(pos);
                        let inner = env.ctx.heap.alloc_tuple2(m_w, p_w);
                        let comp = env.ctx.heap.alloc_tuple2(c_a, inner);
                        let full = env.ctx.heap.alloc_tuple2(e_a, comp);
                        return env.ret_raw(full);
                    }
                    Err(_) => return BifRet::err(BifErr::BadArg),
                }
            }
        }

        if ropts.global && !is_internal {
            // OTP's `re_run` hands a global run to `re:grun/3`, which drives
            // `re:internal_run/4` match by match (`loopexec` in re.erl): a
            // precompiled pattern with `{Options, false}`, an inline one compiled
            // first, with `{Options, NeedClean, Pattern}` for its exceptions.
            let Some(opts_t) = args.get(2) else {
                return BifRet::err(BifErr::BadArg);
            };
            let precompiled = count_cap.is_some();
            let state = if precompiled {
                let need_clean = RawWord::atom(env.atoms.intern("false"));
                env.ctx.heap.alloc_tuple2(opts_t.raw(), need_clean)
            } else {
                let need_clean = RawWord::atom(env.atoms.intern(if ropts.compile_only_opt {
                    "true"
                } else {
                    "false"
                }));
                env.ctx
                    .heap
                    .alloc_tuple(&[opts_t.raw(), need_clean, pat_t.raw()])
            };
            let mp = if precompiled {
                pat_t.raw()
            } else {
                match build_mp(env, compiled_program.clone()) {
                    Ok(m) => m,
                    Err(e) => return BifRet::err(e),
                }
            };
            return trap_to("re", "grun", &[subj_t.raw(), mp, state]);
        }

        let subject_backing = {
            let is_aligned_bin = {
                let read = env.turn_read();
                dreamvm_core_heap::binary::read_binary(&read, read.brand(subj_t.raw())).is_some()
            };
            if is_aligned_bin {
                SubjectBacking::AlignedBinary(subj_t.raw())
            } else {
                let Some(owned) = read_re_bytes(env, subj_t.raw(), unicode_mode) else {
                    return BifRet::err(BifErr::BadArg);
                };
                SubjectBacking::Owned(owned)
            }
        };

        let (single_res, scanned) = {
            let read = env.turn_read();
            let bin_view = match &subject_backing {
                SubjectBacking::AlignedBinary(bin_w) => {
                    dreamvm_core_heap::binary::read_binary(&read, read.brand(*bin_w))
                }
                SubjectBacking::Owned(_) => None,
            };
            let subject: &[u8] = match (&subject_backing, &bin_view) {
                (SubjectBacking::AlignedBinary(_), Some(view)) => view.as_slice(),
                (SubjectBacking::Owned(vec), _) => vec.as_slice(),
                _ => return BifRet::err(BifErr::BadArg),
            };
            if ropts.offset > subject.len() {
                return BifRet::err(BifErr::BadArg);
            }
            // The program matches as it was compiled; the `{re_pattern, _, Unicode, _, _}`
            // element only says how a list subject and list captures convert, so a byte
            // program whose tuple claims Unicode still matches bytes (`re_run` in
            // `erl_bif_re.c` reads `PCRE2_UTF` from the compiled pattern).
            let match_unicode = compiled_program.flags.unicode;
            let flags = &compiled_program.flags;
            if flags.firstline && !flags.anchored && !ropts.anchored {
                ropts.firstline_limit = Some(firstline_limit(
                    subject,
                    ropts.offset,
                    compiled_program.engine.newline(flags.newline),
                    compiled_program.engine.unicode(flags.unicode),
                ));
            }

            let run = |opts: &RunOptions| {
                compiled_program.with_variant(
                    opts.notbol,
                    opts.noteol,
                    false,
                    opts.anchored,
                    opts.match_limit,
                    opts.match_limit_recursion,
                    |eng| {
                        let Some(engine) = eng else {
                            return Ok(RunResult::Nomatch);
                        };
                        if opts.notempty || opts.notempty_atstart {
                            compiled_program.with_variant(
                                opts.notbol,
                                opts.noteol,
                                true,
                                opts.anchored || (opts.notempty_atstart && !opts.notempty),
                                opts.match_limit,
                                opts.match_limit_recursion,
                                |ne| {
                                    run_engine(engine, ne, subject, match_unicode, opts, count_cap)
                                },
                            )?
                        } else {
                            run_engine(engine, None, subject, match_unicode, opts, count_cap)
                        }
                    },
                )
            };
            let mut single_res = match ropts.firstline_limit {
                // `\K` can report a start past the `firstline` bound although the
                // candidate began before it, so try each candidate start up to the
                // bound as an anchored match, sharing one cumulative backtrack budget.
                Some(limit) if compiled_program.keeps_out() => {
                    const DEFAULT_FIRSTLINE_K_BUDGET: u32 = 1_000_000;
                    let mut attempt = ropts.clone();
                    attempt.anchored = true;
                    attempt.firstline_limit = None;
                    let mut remaining_budget =
                        attempt.match_limit.unwrap_or(DEFAULT_FIRSTLINE_K_BUDGET);
                    loop {
                        if remaining_budget == 0 {
                            break Ok(Ok(RunResult::MatchLimit));
                        }
                        remaining_budget = remaining_budget.saturating_sub(1);
                        let result = run(&attempt);
                        let next = if compiled_program.engine.unicode(flags.unicode) {
                            subject.get(attempt.offset..).and_then(utf8_lead_width)
                        } else {
                            Some(1)
                        };
                        match (&result, next) {
                            (Ok(Ok(RunResult::Nomatch)), Some(width))
                                if attempt.offset + width <= limit =>
                            {
                                attempt.offset += width;
                                // NOTEMPTY_ATSTART applies at the search offset only.
                                attempt.notempty_atstart = false;
                            }
                            _ => break result,
                        }
                    }
                }
                _ => run(&ropts),
            };

            let scanned = if let Ok(Ok(run_res)) = &mut single_res {
                annotate_list_conversion(run_res, subject, unicode_mode);
                re_scan_reductions(run_res, subject, ropts.offset)
            } else {
                0
            };
            (single_res, scanned)
        };

        if scanned > 0 {
            env.ctx.charge_work(scanned);
        }
        match single_res {
            Ok(Ok(RunResult::Nomatch)) => env.ret_atom_str("nomatch"),
            Ok(Ok(RunResult::Match { .. })) => env.ret_atom_str("match"),
            Ok(Ok(RunResult::MatchLimit)) => {
                if ropts.report_errors {
                    let reason = RawWord::atom(env.atoms.intern("match_limit"));
                    env.ret_error_tuple(reason)
                } else {
                    env.ret_atom_str("nomatch")
                }
            }
            Ok(Ok(RunResult::MatchLimitRecursion)) => {
                if ropts.report_errors {
                    let reason = RawWord::atom(env.atoms.intern("match_limit_recursion"));
                    env.ret_error_tuple(reason)
                } else {
                    env.ret_atom_str("nomatch")
                }
            }
            Ok(Ok(RunResult::Captures { matches, .. })) => {
                let Some(row) = matches.first() else {
                    return env.ret_atom_str("match");
                };
                let mut built_caps = Vec::with_capacity(row.len());
                for cap in row {
                    let Ok(c_w) = build_capture_val(env, &subject_backing, unicode_mode, cap)
                    else {
                        return BifRet::err(BifErr::SystemLimit);
                    };
                    built_caps.push(c_w);
                }
                let m_a = RawWord::atom(env.atoms.intern("match"));
                let Ok(list) = env.alloc_proper_list(&built_caps) else {
                    return BifRet::err(BifErr::SystemLimit);
                };
                let tup = env.ctx.heap.alloc_tuple2(m_a, list);
                env.ret_raw(tup)
            }
            _ => BifRet::err(BifErr::BadArg),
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
            RunResult::MatchLimit | RunResult::MatchLimitRecursion => subject
                .len()
                .saturating_sub(offset)
                .max(RE_SCAN_BYTES_PER_REDUCTION),
            RunResult::Match { end } => end.saturating_sub(offset),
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

    pub(super) fn impl_re_run_2<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        run_single_or_global(env, args, false, false)
    }

    pub(super) fn impl_re_run_3<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        run_single_or_global(env, args, true, false)
    }

    pub(super) fn impl_re_internal_run_4<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        run_single_or_global(env, args, true, true)
    }
}
#[cfg(feature = "regex")]
use re_support::{
    CoreRegexRes, impl_re_compile_1, impl_re_compile_2, impl_re_import_1, impl_re_inspect_2,
    impl_re_internal_run_4, impl_re_run_2, impl_re_run_3, impl_re_version_0,
};

// ============================================================================
// 6. `zlib:*` Private NIFs
// ============================================================================

struct PendingDeflateOut {
    finished: bool,
    bytes: Vec<u8>,
}

enum PendingInflateOut {
    Chunk { finished: bool, bytes: Vec<u8> },
    NeedDict { adler: u32, bytes: Vec<u8> },
}

enum CoreZlibMode {
    Uninit,
    Deflate {
        /// Raw framing (negative `windowBits`): the `deflateSetDictionary`
        /// result adler is seeded from 0 rather than the standard 1 (OTP
        /// returns 38404390 for `<<"abc">>` raw vs 38600999 wrapped).
        raw_mode: bool,
        enc: RawDeflate,
        pending_out: Option<PendingDeflateOut>,
    },
    Inflate {
        dec: RawInflate,
        eos: bool,
        eos_behavior: EosBehavior,
        pending_out: Option<PendingInflateOut>,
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

enum ZlibErr {
    ErrorName(&'static str),
}

impl ZlibErr {
    fn into_ret<'call>(self, env: &CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        match self {
            Self::ErrorName(name) => raise_error_name(env, name),
        }
    }
}

fn check_zlib_owner(res: &CoreZlibRes, caller: Option<RawWord>) -> Result<(), ZlibErr> {
    let g = res.owner.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(owner), Some(c)) = (*g, caller)
        && !owner.is_nil()
        && !c.is_nil()
        && owner != c
    {
        return Err(ZlibErr::ErrorName("not_on_controlling_process"));
    }
    Ok(())
}

fn zlib_self_pid(env: &CoreBifEnv<'_, '_, '_>) -> Option<RawWord> {
    (!env.self_pid.is_nil()).then_some(env.self_pid)
}

fn zlib_chunk_list(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> Result<RawWord, BifErr> {
    if bytes.is_empty() {
        Ok(RawWord::nil())
    } else {
        let bin = env.alloc_bytes(bytes)?;
        env.alloc_proper_list(&[bin])
    }
}

fn impl_zlib_open_nif_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let owner = zlib_self_pid(env);
    let res = env.alloc_resource(CoreZlibRes {
        owner: Mutex::new(owner),
        state: Mutex::new(CoreZlibMode::Uninit),
        queue: Mutex::new(VecDeque::new()),
        stash: Mutex::new(None),
    });
    env.ret_raw(res)
}

fn impl_zlib_close_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            // `zlib_close`: the caller first, then `not_initialized` once closed.
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*st, CoreZlibMode::Closed) {
                return Err(ZlibErr::ErrorName("not_initialized"));
            }
            *st = CoreZlibMode::Closed;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *r.stash.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_set_controller_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(new_pid) = args.get(1).map(|v| v.raw()).filter(|&w| env.is_pid(w)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        // `zlib_set_controller` checks only the stream and the caller: a
        // closed stream still changes hands.
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            *r.owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(new_pid);
            Ok::<_, ZlibErr>(())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_set_stash_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [z_v, term_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(slab) = DetachedTermSlab::from_heap(&env.ctx.heap, term_v.raw()) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let slab = Arc::new(slab);
    let mut out_spec = None;
    let ok = {
        let Some(id) =
            dreamvm_core_heap::cold_resources::read_cold_handle_in_heap(&env.ctx.heap, z_v.raw())
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let caller = zlib_self_pid(env);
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
        return raise_error_name(env, name);
    }
    if ok {
        env.ret_raw(RawWord::atom(dreamvm_core_word::ATOM_OK))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn impl_zlib_clear_stash_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            // `zlib_clearStash` raises `error` when nothing is stashed.
            r.stash
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .map(drop)
                .ok_or(ZlibErr::ErrorName("error"))
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_get_stash_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            Ok::<_, ZlibErr>(r.stash.lock().unwrap_or_else(|e| e.into_inner()).clone())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Some(slab)) => {
            let Ok(v) = slab.copy_into_heap(&mut env.ctx.heap) else {
                return BifRet::err(BifErr::BadArg);
            };
            env.ret_ok_tuple(v)
        }
        Ok(None) => env.ret_atom_str("empty"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_init_nif_6<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let (Some(level), Some(method), Some(wbits), Some(mem_lvl), Some(strategy)) = (
        args.get(1).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(2).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(3).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(4).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(5).and_then(|v| read_c_int_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(&*st, CoreZlibMode::Uninit) {
                return Err(ZlibErr::ErrorName("already_initialized"));
            }
            if method != 8 {
                return Err(ZlibErr::ErrorName("stream_error"));
            }
            match RawDeflate::new(level, wbits, mem_lvl, strategy) {
                Ok(enc) => {
                    *st = CoreZlibMode::Deflate {
                        raw_mode: wbits < 0,
                        enc,
                        pending_out: None,
                    };
                    Ok("ok")
                }
                Err(DeflateInitError::Stream) => Err(ZlibErr::ErrorName("stream_error")),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(atom) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_init_nif_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let (Some(wbits), Some(eos_i)) = (
        args.get(1).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(2).and_then(|v| read_c_int_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let eos_behavior = match eos_i {
        0 => EosBehavior::Error,
        1 => EosBehavior::Reset,
        2 => EosBehavior::Cut,
        _ => return BifRet::err(BifErr::BadArg),
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(&*st, CoreZlibMode::Uninit) {
                return Err(ZlibErr::ErrorName("already_initialized"));
            }
            match RawInflate::new(wbits) {
                Ok(dec) => {
                    *st = CoreZlibMode::Inflate {
                        dec,
                        eos: false,
                        eos_behavior,
                        pending_out: None,
                    };
                    Ok("ok")
                }
                Err(InflateInitError::Stream) => Err(ZlibErr::ErrorName("stream_error")),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(atom) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_enqueue_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(bytes) = args.get(1).and_then(|v| flatten_iodata_ref(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(
                &*st,
                CoreZlibMode::Deflate { .. } | CoreZlibMode::Inflate { .. }
            ) {
                return Err(ZlibErr::ErrorName("not_initialized"));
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
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_nif_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    const CHUNK: usize = 8 * 1024;
    let caller = zlib_self_pid(env);
    let (Some(in_c), Some(out_c), Some(flush_i)) = (
        args.get(1).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(2).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(3).and_then(|v| read_c_int_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    if in_c != CHUNK as c_int || out_c != CHUNK as c_int {
        return BifRet::err(BifErr::BadArg);
    }
    let flush = match flush_i {
        0 => DeflateFlush::None,
        2 => DeflateFlush::Sync,
        3 => DeflateFlush::Full,
        4 => DeflateFlush::Finish,
        _ => return raise_error_name(env, "stream_error"),
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Deflate {
                enc, pending_out, ..
            } = &mut *st
            else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            if let Some(staged) = pending_out.take() {
                return Ok(Ok((staged.finished, staged.bytes)));
            }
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
                    .map_err(|_| ZlibErr::ErrorName("stream_error"))?;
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
                    .map_err(|_| ZlibErr::ErrorName("stream_error"))?;
                produced += step.produced;
                status = step.status;
            }
            let queue_rem = !queue.is_empty();
            output.truncate(produced);
            match status {
                DeflateStepStatus::StreamError => Err(ZlibErr::ErrorName("stream_error")),
                DeflateStepStatus::DataError => Err(ZlibErr::ErrorName("data_error")),
                DeflateStepStatus::MemoryError => Ok(Err("mem_error")),
                _ if consumed == 0 && produced == 0 && queue_rem => {
                    Err(ZlibErr::ErrorName("data_error"))
                }
                _ => Ok(Ok((!queue_rem && produced < CHUNK, output))),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Ok((finished, bytes))) => {
            let tag =
                RawWord::atom(
                    env.atoms
                        .intern(if finished { "finished" } else { "continue" }),
                );
            let Ok(chunks) = zlib_chunk_list(env, &bytes) else {
                // Preserve undelivered output on the resource so a caller that
                // recovers from `system_limit` does not lose stream bytes.
                if let Some(z_arg) = args.first() {
                    let _ = env.with_resource::<CoreZlibRes, _>(z_arg.raw(), |r| {
                        let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let CoreZlibMode::Deflate { pending_out, .. } = &mut *st {
                            *pending_out = Some(PendingDeflateOut { finished, bytes });
                        }
                    });
                }
                return BifRet::err(BifErr::SystemLimit);
            };
            let tup = env.ctx.heap.alloc_tuple2(tag, chunks);
            env.ret_raw(tup)
        }
        Ok(Err(atom)) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_nif_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    const IN_CHUNK: usize = 8 * 1024;
    const OUT_CHUNK: usize = 16 * 1024;
    let caller = zlib_self_pid(env);
    let (Some(in_c), Some(out_c), Some(flush_i)) = (
        args.get(1).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(2).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(3).and_then(|v| read_c_int_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    if in_c != IN_CHUNK as c_int || out_c != OUT_CHUNK as c_int {
        return BifRet::err(BifErr::BadArg);
    }
    if flush_i != 0 {
        return raise_error_name(env, "stream_error");
    }
    enum InfOut {
        Chunk(bool, Vec<u8>),
        NeedDict(u32, Vec<u8>),
        Atom(&'static str),
    }
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Inflate {
                dec,
                eos,
                eos_behavior,
                pending_out,
            } = &mut *st
            else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            if let Some(staged) = pending_out.take() {
                return Ok(match staged {
                    PendingInflateOut::Chunk { finished, bytes } => InfOut::Chunk(finished, bytes),
                    PendingInflateOut::NeedDict { adler, bytes } => InfOut::NeedDict(adler, bytes),
                });
            }
            let mut queue = r.queue.lock().unwrap_or_else(|e| e.into_inner());
            if *eos && !queue.is_empty() {
                match eos_behavior {
                    EosBehavior::Error => {
                        return Err(ZlibErr::ErrorName("data_error"));
                    }
                    EosBehavior::Reset => {
                        dec.reset();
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
                    .map_err(|_| ZlibErr::ErrorName("stream_error"))?;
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
                    .map_err(|_| ZlibErr::ErrorName("stream_error"))?;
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
                InflateStatus::StreamError => Err(ZlibErr::ErrorName("stream_error")),
                InflateStatus::DataError => Err(ZlibErr::ErrorName("data_error")),
                InflateStatus::MemoryError => Ok(InfOut::Atom("mem_error")),
                _ if consumed == 0 && produced == 0 && queue_rem => {
                    Err(ZlibErr::ErrorName("data_error"))
                }
                InflateStatus::NeedDictionary => Ok(InfOut::NeedDict(adler, output)),
                _ => Ok(InfOut::Chunk(!queue_rem && produced < OUT_CHUNK, output)),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(InfOut::Chunk(finished, bytes)) => {
            let tag =
                RawWord::atom(
                    env.atoms
                        .intern(if finished { "finished" } else { "continue" }),
                );
            let Ok(chunks) = zlib_chunk_list(env, &bytes) else {
                if let Some(z_arg) = args.first() {
                    let _ = env.with_resource::<CoreZlibRes, _>(z_arg.raw(), |r| {
                        let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let CoreZlibMode::Inflate { pending_out, .. } = &mut *st {
                            *pending_out = Some(PendingInflateOut::Chunk { finished, bytes });
                        }
                    });
                }
                return BifRet::err(BifErr::SystemLimit);
            };
            let tup = env.ctx.heap.alloc_tuple2(tag, chunks);
            env.ret_raw(tup)
        }
        Ok(InfOut::NeedDict(adler, bytes)) => {
            let tag = RawWord::atom(env.atoms.intern("need_dictionary"));
            let ad = env.alloc_u64(u64::from(adler));
            let Ok(chunks) = zlib_chunk_list(env, &bytes) else {
                if let Some(z_arg) = args.first() {
                    let _ = env.with_resource::<CoreZlibRes, _>(z_arg.raw(), |r| {
                        let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
                        if let CoreZlibMode::Inflate { pending_out, .. } = &mut *st {
                            *pending_out = Some(PendingInflateOut::NeedDict { adler, bytes });
                        }
                    });
                }
                return BifRet::err(BifErr::SystemLimit);
            };
            let tup = env.ctx.heap.alloc_tuple(&[tag, ad, chunks]);
            env.ret_raw(tup)
        }
        Ok(InfOut::Atom(a)) => env.ret_atom_str(a),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_end_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(&*st, CoreZlibMode::Deflate { .. }) {
                return Err(ZlibErr::ErrorName("not_initialized"));
            }
            let CoreZlibMode::Deflate {
                enc, pending_out, ..
            } = std::mem::replace(&mut *st, CoreZlibMode::Uninit)
            else {
                unreachable!("checked above");
            };
            let had_pending_in = {
                let mut q = r.queue.lock().unwrap_or_else(|e| e.into_inner());
                let non_empty = !q.is_empty();
                q.clear();
                non_empty
            };
            let had_pending_out = pending_out.is_some();
            // zlib's `deflateEnd` reports a stream freed before it finished (or
            // with unprocessed input / undelivered output) as `Z_DATA_ERROR`,
            // which `zlib_nif.c` raises as `data_error`.
            match enc.end() {
                DeflateStepStatus::DataError => Err(ZlibErr::ErrorName("data_error")),
                DeflateStepStatus::StreamError => Err(ZlibErr::ErrorName("stream_error")),
                _ if had_pending_in || had_pending_out => Err(ZlibErr::ErrorName("data_error")),
                _ => Ok(()),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_end_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Inflate {
                eos, pending_out, ..
            } = &*st
            else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            let was_eos = *eos;
            let had_pending_out = pending_out.is_some();
            *st = CoreZlibMode::Uninit;
            let had_pending_in = {
                let mut q = r.queue.lock().unwrap_or_else(|e| e.into_inner());
                let non_empty = !q.is_empty();
                q.clear();
                non_empty
            };
            if !was_eos || had_pending_in || had_pending_out {
                return Err(ZlibErr::ErrorName("data_error"));
            }
            Ok(())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_reset_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Deflate {
                enc, pending_out, ..
            } = &mut *st
            else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            *pending_out = None;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            enc.reset();
            Ok(())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_reset_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Inflate {
                dec,
                eos,
                pending_out,
                ..
            } = &mut *st
            else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            *pending_out = None;
            r.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *eos = false;
            dec.reset();
            Ok(())
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(()) => env.ret_atom_str("ok"),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_set_dict_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(dict) = args.get(1).and_then(|v| flatten_iodata_ref(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Deflate { raw_mode, enc, .. } = &mut *st else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            match enc.set_dictionary(&dict) {
                DeflateStepStatus::Ok => {
                    let out_adler = if *raw_mode {
                        let mut a = Adler32::from_checksum(0);
                        a.write_slice(&dict);
                        a.checksum()
                    } else {
                        adler32_slice(&dict)
                    };
                    Ok(Ok(out_adler))
                }
                DeflateStepStatus::MemoryError => Ok(Err("mem_error")),
                _ => Err(ZlibErr::ErrorName("stream_error")),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Ok(adler)) => {
            let w = env.alloc_u64(u64::from(adler));
            env.ret_raw(w)
        }
        Ok(Err(atom)) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_set_dict_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(dict) = args.get(1).and_then(|v| flatten_iodata_ref(env, v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Inflate { dec, .. } = &mut *st else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            match dec.set_dictionary(&dict) {
                InflateStatus::Ok => Ok("ok"),
                InflateStatus::MemoryError => Ok("mem_error"),
                InflateStatus::DataError => Err(ZlibErr::ErrorName("data_error")),
                _ => Err(ZlibErr::ErrorName("stream_error")),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(atom) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_inflate_get_dict_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Inflate { dec, .. } = &mut *st else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            let mut bytes = vec![0u8; 32 * 1024];
            let window: &mut [u8; 32 * 1024] = bytes
                .as_mut_slice()
                .try_into()
                .expect("32 KiB inflate dictionary window");
            let len = dec.get_dictionary(window);
            bytes.truncate(len);
            Ok(Ok(bytes))
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Ok(bytes)) => env.ret_bytes(&bytes),
        Ok(Err(atom)) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

fn impl_zlib_deflate_params_nif_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let caller = zlib_self_pid(env);
    let (Some(level), Some(strategy)) = (
        args.get(1).and_then(|v| read_c_int_arg(env, v.raw())),
        args.get(2).and_then(|v| read_c_int_arg(env, v.raw())),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(res) = args.first().and_then(|v| {
        env.with_resource::<CoreZlibRes, _>(v.raw(), |r| {
            check_zlib_owner(r, caller)?;
            let mut st = r.state.lock().unwrap_or_else(|e| e.into_inner());
            let CoreZlibMode::Deflate { enc, .. } = &mut *st else {
                return Err(ZlibErr::ErrorName("not_initialized"));
            };
            match enc.params(level, strategy) {
                DeflateStepStatus::Ok => Ok("ok"),
                DeflateStepStatus::Buffer => Ok("buf_error"),
                DeflateStepStatus::MemoryError => Ok("mem_error"),
                _ => Err(ZlibErr::ErrorName("stream_error")),
            }
        })
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(atom) => env.ret_atom_str(atom),
        Err(e) => e.into_ret(env),
    }
}

// ============================================================================
// 7. BEAM File Introspection & Preloaded Module Identity (`erts_internal`, `erlang`)
// ============================================================================

fn impl_erts_beamfile_chunk_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [beam_v, id_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let beam_raw = beam_v.raw();
    let chunk_range = {
        let Some(bytes) = env.as_aligned_bytes(beam_raw) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(id_elems) = env
            .try_fold_list(id_v.raw(), Vec::with_capacity(4), |mut acc, item| {
                if acc.len() >= 4 {
                    return Err(());
                }
                let b = env
                    .as_i64(item)
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or(())?;
                acc.push(b);
                Ok(acc)
            })
            .ok()
            .flatten()
            .filter(|v| v.len() == 4)
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let chunk_id: [u8; 4] = [id_elems[0], id_elems[1], id_elems[2], id_elems[3]];
        let Ok(beam) = erly_beam::ParsedBeam::parse(&bytes) else {
            drop(bytes);
            return env.ret_atom_str("undefined");
        };
        match beam.chunk(&chunk_id) {
            Some(raw) if !raw.data.is_empty() => {
                let Some(range) = bytes.subslice_range(raw.data) else {
                    let copied = raw.data.to_vec();
                    drop(bytes);
                    return env.ret_bytes(&copied);
                };
                range
            }
            _ => {
                drop(bytes);
                return env.ret_atom_str("undefined");
            }
        }
    };
    match env.alloc_extract_otp_sub_binary(
        beam_raw,
        chunk_range.start,
        chunk_range.end.saturating_sub(chunk_range.start),
    ) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

fn impl_erts_beamfile_module_md5_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(bytes) = args.first().and_then(|v| env.as_aligned_bytes(v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    match dreamvm_core_code::beam_loader::beamfile_module_md5(&bytes) {
        Ok(md5) => env.ret_bytes(&md5),
        Err(_) => env.ret_atom_str("undefined"),
    }
}

fn impl_erts_get_creation_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_raw(RawWord::small(0))
}

fn impl_erlang_pre_loaded_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let items: Vec<RawWord> = dreamvm_core_code::OTP_PRELOADED_MODULES
        .iter()
        .map(|&name| RawWord::atom(env.atoms.intern(name)))
        .collect();
    match env.alloc_proper_list(&items) {
        Ok(list) => env.ret_raw(list),
        Err(e) => BifRet::err(e),
    }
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
            $impl_fn(env, args)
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
                reentrant: None,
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
            $impl_fn(env, args)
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
                reentrant: None,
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
    crate::yielding_iodata::checksum_bif(env.ctx, data.raw(), Md5Sum(Md5Context::new()))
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_md5_1"),
    }
}

/// Chunked MD5 checksum (`256` bytes per reduction).
struct Md5Sum(Md5Context);

impl crate::yielding_iodata::Checksum for Md5Sum {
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
#[cfg(feature = "regex")]
mod re_registrations {
    use super::*;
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
    pub(super) fn anchor_fns() -> [*const (); 8] {
        [
            cbif_re_version_0 as *const (),
            cbif_re_compile_1 as *const (),
            cbif_re_compile_2 as *const (),
            cbif_re_import_1 as *const (),
            cbif_re_run_2 as *const (),
            cbif_re_run_3 as *const (),
            cbif_re_internal_run_4 as *const (),
            cbif_re_inspect_2 as *const (),
        ]
    }
}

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
        reentrant: None,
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

/// Whether `raw` is a binary match context. The bit-window reader accepts one,
/// but a match context is never a bitstring argument.
fn is_match_ctx(heap: &dreamvm_core_heap::region::HeapMut<'_>, raw: RawWord) -> bool {
    use dreamvm_core_word::{HDR_MATCH_CTX, HDR_SUBTAG_MASK, TAG_BOXED};
    heap.object_tail(raw, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_MATCH_CTX)
}

fn impl_erlang_bitstring_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::BifErr;
    use dreamvm_core_heap::binary::{
        extract_otp_bitstring_raw, read_bits_be_u64, unwrap_bit_window_in_heap,
    };
    let [bs_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let raw = bs_v.raw();
    if is_match_ctx(&env.ctx.heap, raw) {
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
        && !is_match_ctx(&env.ctx.heap, head)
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
            if is_match_ctx(&env.ctx.heap, w) {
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::impl_erlang_decode_packet_3"),
    }
}

/// The sixteen boolean compile flags in their boot-spec bit order (bit `i` is
/// entry `i`). Encoding and decoding share this one list.
#[cfg(feature = "regex")]
fn regex_boot_flag_bits(f: &mut CompileFlags) -> [&mut bool; 16] {
    [
        &mut f.case_insensitive,
        &mut f.multi_line,
        &mut f.dot_matches_new_line,
        &mut f.ignore_whitespace,
        &mut f.unicode,
        &mut f.ucp,
        &mut f.swap_greed,
        &mut f.anchored,
        &mut f.no_auto_capture,
        &mut f.firstline,
        &mut f.dupnames,
        &mut f.dollar_endonly,
        &mut f.export,
        &mut f.notbol,
        &mut f.noteol,
        &mut f.notempty,
    ]
}

/// Boot-spec byte for each newline convention (the index is the byte).
#[cfg(feature = "regex")]
const REGEX_BOOT_NEWLINES: [NewlineConvention; 5] = [
    NewlineConvention::Lf,
    NewlineConvention::Cr,
    NewlineConvention::CrLf,
    NewlineConvention::AnyCrLf,
    NewlineConvention::Any,
];

/// Boot-spec byte for each `\R` mode (the index is the byte).
#[cfg(feature = "regex")]
const REGEX_BOOT_BSR: [BsrMode; 2] = [BsrMode::Unicode, BsrMode::AnyCrLf];

/// `[flag bits: u16 LE, newline byte, bsr byte, UTF-8 source...]`. Match
/// limits are per-run options and are not part of the compiled program.
#[cfg(feature = "regex")]
fn encode_regex_boot_spec(prog: &CompiledRegex) -> Vec<u8> {
    let mut flags = prog.flags.clone();
    let bits = regex_boot_flag_bits(&mut flags)
        .into_iter()
        .enumerate()
        .fold(0u16, |bits, (i, flag)| bits | (u16::from(*flag) << i));
    let nl_byte = REGEX_BOOT_NEWLINES
        .iter()
        .position(|n| *n == flags.newline)
        .expect("every newline convention has a boot byte");
    let bsr_byte = REGEX_BOOT_BSR
        .iter()
        .position(|b| *b == flags.bsr)
        .expect("every bsr mode has a boot byte");
    let mut out = Vec::with_capacity(4 + prog.source.len());
    out.extend_from_slice(&bits.to_le_bytes());
    out.push(nl_byte as u8);
    out.push(bsr_byte as u8);
    out.extend_from_slice(prog.source.as_bytes());
    out
}

#[cfg(feature = "regex")]
fn decode_regex_boot_spec(spec: &[u8]) -> Option<Arc<CompiledRegex>> {
    let [b0, b1, nl, bsr, source @ ..] = spec else {
        return None;
    };
    let bits = u16::from_le_bytes([*b0, *b1]);
    let mut flags = CompileFlags {
        newline: *REGEX_BOOT_NEWLINES.get(usize::from(*nl))?,
        bsr: *REGEX_BOOT_BSR.get(usize::from(*bsr))?,
        ..CompileFlags::default()
    };
    for (i, flag) in regex_boot_flag_bits(&mut flags).into_iter().enumerate() {
        *flag = bits & (1 << i) != 0;
    }
    let source = core::str::from_utf8(source).ok()?;
    let engine = crate::re::compile_engine(source, &flags).ok()?;
    Some(crate::re::CompiledRegex::new(
        engine,
        source.to_owned(),
        flags,
    ))
}

/// Captures and restores this crate's cold resources in boot snapshots. A
/// restored resource keeps the invariants and retirement callback a fresh one
/// has; a descriptor that breaks them is refused.
struct ErlangColdSerializer;

impl dreamvm_core_heap::cold_resources::BootColdSerializer for ErlangColdSerializer {
    fn try_capture(
        &self,
        any: &(dyn core::any::Any + Send + Sync + 'static),
    ) -> Option<dreamvm_core_heap::cold_resources::BootColdDescriptor> {
        use dreamvm_core_heap::cold_resources::BootColdDescriptor;
        if let Some(slot) = any.downcast_ref::<CountersSlot>() {
            let values = (0..slot.0.len).filter_map(|i| slot.0.get(i)).collect();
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
        #[cfg(feature = "regex")]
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
        desc: &dreamvm_core_heap::cold_resources::BootColdDescriptor,
    ) -> Option<dreamvm_core_heap::cold_resources::RehydratedBootCold> {
        use dreamvm_core_heap::cold_resources::BootColdDescriptor;
        match desc {
            BootColdDescriptor::Counters {
                size,
                stripes,
                values,
            } => {
                // `counters:new/2` refuses an empty array, and capture records
                // one value per element.
                if *size == 0 || values.len() != *size {
                    return None;
                }
                let res = CoreCountersRes::try_new(*size, *stripes)?;
                for (idx, &val) in values.iter().enumerate() {
                    res.put(idx, val)?;
                }
                let mem = res.memory_bytes();
                Some((
                    Arc::new(CountersSlot(res)),
                    Some(counters_retire_dtor()),
                    mem,
                    core::any::type_name::<CountersSlot>(),
                ))
            }
            BootColdDescriptor::Atomics { signed, words } => {
                // `atomics:new/2` refuses an empty array.
                if words.is_empty() {
                    return None;
                }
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
                    Some(atomics_retire_dtor()),
                    mem,
                    core::any::type_name::<AtomicsSlot>(),
                ))
            }
            #[cfg(feature = "regex")]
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

fn ensure_erlang_boot_cold_serializers_registered() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        dreamvm_core_heap::cold_resources::register_boot_cold_serializer(Arc::new(
            ErlangColdSerializer,
        ));
    });
}

/// Link anchor retaining all `dreamvm-bif-stdlib` `CoreBifRegistration`s in the assembled VM.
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
    #[allow(unused_mut)]
    let mut total = core::hint::black_box(fns).len()
        + crate::dist_ctrl::link_anchor()
        + crate::dreamvm_info::link_anchor()
        + crate::term_conversions::link_anchor();
    #[cfg(feature = "regex")]
    {
        total += core::hint::black_box(re_registrations::anchor_fns()).len();
    }
    total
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

    #[test]
    fn concurrent_counter_puts_leave_a_requested_value() {
        use std::sync::Barrier;

        let res = CoreCountersRes::try_new(4, 4).expect("counters");
        let barrier = Arc::new(Barrier::new(4));
        for round in 0..200 {
            let mut handles = Vec::new();
            for tid in 0..4usize {
                let res = Arc::clone(&res);
                let barrier = Arc::clone(&barrier);
                let val = if tid % 2 == 0 {
                    100 + round
                } else {
                    200 + round
                };
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..200 {
                        res.put(0, val).unwrap();
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            let final_val = res.get(0).unwrap();
            assert!(
                final_val == 100 + round || final_val == 200 + round,
                "round {round}: overlapping puts produced unrequested stable value {final_val}"
            );
        }
        // Adds on distinct stripes compose cleanly with subsequent put/get.
        res.add(0, 1, 10).unwrap();
        res.add(1, 1, 25).unwrap();
        res.add(2, 1, -5).unwrap();
        assert_eq!(res.get(1), Some(30));
        res.put(1, 7).unwrap();
        assert_eq!(res.get(1), Some(7));
        res.add(3, 1, 3).unwrap();
        assert_eq!(res.get(1), Some(10));
    }

    #[test]
    fn universaltime_and_posixtime_bounds_match_otp() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let mut owner = RegionOwner::with_capacity(4096, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let mk_dt = |env: &mut CoreBifEnv<'_, '_, '_>,
                             y: i64,
                             mo: i64,
                             d: i64,
                             h: i64,
                             mi: i64,
                             s: i64| {
                    let yw = env.alloc_i64(y);
                    let mow = env.alloc_i64(mo);
                    let dw = env.alloc_i64(d);
                    let date = env.ctx.heap.alloc_tuple(&[yw, mow, dw]);
                    let hw = env.alloc_i64(h);
                    let miw = env.alloc_i64(mi);
                    let sw = env.alloc_i64(s);
                    let time = env.ctx.heap.alloc_tuple(&[hw, miw, sw]);
                    env.ctx.heap.alloc_tuple2(date, time)
                };

                // Below 1600 and above i32::MAX - 1 raise badarg (pinned OTP 29.1.2).
                for bad_year in [-1, 0, 1599, i64::from(i32::MAX), 100_000_000_000] {
                    let dt = mk_dt(&mut env, bad_year, 1, 1, 0, 0, 0);
                    let arg = BifVal::from_raw_unchecked_call(dt);
                    assert_eq!(
                        impl_erlang_universaltime_to_posixtime_1(&mut env, &[arg]).into_result(),
                        Err(BifErr::BadArg),
                        "year {bad_year} must fail"
                    );
                }
                let dt_min = mk_dt(&mut env, 1600, 1, 1, 0, 0, 0);
                let min_res = impl_erlang_universaltime_to_posixtime_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(dt_min)],
                )
                .into_result()
                .unwrap()
                .raw();
                assert_eq!(env.as_i64(min_res), Some(-11_676_096_000));

                let dt_max = mk_dt(&mut env, i64::from(i32::MAX) - 1, 12, 31, 23, 59, 59);
                let max_res = impl_erlang_universaltime_to_posixtime_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(dt_max)],
                )
                .into_result()
                .unwrap()
                .raw();
                assert_eq!(env.as_i64(max_res), Some(67_767_976_201_996_799));

                // Inverse covers the full signed 64-bit POSIX range beyond Chrono's NaiveDate cap.
                // Exact OTP 29.1.2 overlap starts at `0001-01-01T00:00:00Z` (`-62_135_596_800`)
                // through `i64::MAX`; `i64::MIN` (`1, 27`) reflects proleptic Gregorian (where
                // year 0 is a leap year) rather than `erl_time_sup.c`'s 365-day year 0 (`1, 26`).
                for (secs, expected) in [
                    (-62_135_596_800i64, (1, 1, 1, 0, 0, 0)),
                    (-11_676_096_000i64, (1600, 1, 1, 0, 0, 0)),
                    (9_999_999_999_999i64, (318_857, 5, 20, 17, 46, 39)),
                    (
                        67_767_976_201_996_799i64,
                        (i64::from(i32::MAX) - 1, 12, 31, 23, 59, 59),
                    ),
                    (i64::MAX, (292_277_026_596, 12, 4, 15, 30, 7)),
                    (i64::MIN, (-292_277_022_657, 1, 27, 8, 29, 52)),
                ] {
                    let sw = env.alloc_i64(secs);
                    let res = impl_erlang_posixtime_to_universaltime_1(
                        &mut env,
                        &[BifVal::from_raw_unchecked_call(sw)],
                    )
                    .into_result()
                    .unwrap()
                    .raw();
                    let date = env.tuple_element(res, 0).unwrap();
                    let time = env.tuple_element(res, 1).unwrap();
                    let got = (
                        env.as_i64(env.tuple_element(date, 0).unwrap()).unwrap(),
                        env.as_i64(env.tuple_element(date, 1).unwrap()).unwrap(),
                        env.as_i64(env.tuple_element(date, 2).unwrap()).unwrap(),
                        env.as_i64(env.tuple_element(time, 0).unwrap()).unwrap(),
                        env.as_i64(env.tuple_element(time, 1).unwrap()).unwrap(),
                        env.as_i64(env.tuple_element(time, 2).unwrap()).unwrap(),
                    );
                    assert_eq!(got, expected, "posix {secs}");
                }
            })
            .unwrap();
    }

    #[test]
    fn os_env_readback_honors_explicit_latin1_encoding() {
        use dreamvm_resources::env_store::EnvStore;
        use dreamvm_resources::vm_settings::{NativeNameEncoding, VmContext, enter};

        let vm_ctx = VmContext::new(Arc::new(EnvStore::from_pairs(std::iter::empty::<(
            &str,
            &str,
        )>())));
        vm_ctx
            .settings()
            .set_native_name_encoding(Some(NativeNameEncoding::Latin1));
        let _guard = enter(vm_ctx);

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let mut owner = RegionOwner::with_capacity(4096, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let key = env.alloc_charlist("TEST_LATIN1").unwrap();
                let val = char_list(&mut env, &[0xC3, 0xA9]).unwrap();
                assert!(
                    impl_os_putenv_2(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(key),
                            BifVal::from_raw_unchecked_call(val),
                        ],
                    )
                    .into_result()
                    .is_ok()
                );

                // `os:getenv/1` must preserve [0xC3, 0xA9] rather than decoding UTF-8 [0xE9].
                let got = impl_os_getenv_1(&mut env, &[BifVal::from_raw_unchecked_call(key)])
                    .into_result()
                    .unwrap()
                    .raw();
                let cps = env
                    .try_fold_list(got, Vec::new(), |mut acc, item| {
                        acc.push(env.as_i64(item).unwrap());
                        Ok::<_, ()>(acc)
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(cps, vec![0xC3, 0xA9]);

                // `os:env/0` must likewise decode the stored bytes in Latin-1 mode.
                let all = impl_os_env_0(&mut env, &[]).into_result().unwrap().raw();
                let entries = env
                    .try_fold_list(all, Vec::new(), |mut acc, tup| {
                        let v = env.tuple_element(tup, 1).unwrap();
                        let vcps = env
                            .try_fold_list(v, Vec::new(), |mut vs, item| {
                                vs.push(env.as_i64(item).unwrap());
                                Ok::<_, ()>(vs)
                            })
                            .unwrap()
                            .unwrap();
                        acc.push(vcps);
                        Ok::<_, ()>(acc)
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(entries, vec![vec![0xC3, 0xA9]]);
            })
            .unwrap();
    }

    #[test]
    fn md5_update_streams_iodata_chunks_matching_stepwise_context() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let mut owner = RegionOwner::with_capacity(4096, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let c0 = impl_erlang_md5_init_0(&mut env, &[]).into_result().unwrap();
                let a32 = env.alloc_bytes(&[b'a'; 32]).unwrap();
                let b32 = env.alloc_bytes(&[b'b'; 32]).unwrap();
                let iolist = env.alloc_proper_list(&[a32, b32]).unwrap();

                let c_iolist = impl_erlang_md5_update_2(
                    &mut env,
                    &[c0, BifVal::from_raw_unchecked_call(iolist)],
                )
                .into_result()
                .unwrap();
                let c_step1 =
                    impl_erlang_md5_update_2(&mut env, &[c0, BifVal::from_raw_unchecked_call(a32)])
                        .into_result()
                        .unwrap();
                let c_step2 = impl_erlang_md5_update_2(
                    &mut env,
                    &[c_step1, BifVal::from_raw_unchecked_call(b32)],
                )
                .into_result()
                .unwrap();

                let bytes_iolist = env.as_aligned_bytes(c_iolist.raw()).unwrap().into_vec();
                let bytes_step = env.as_aligned_bytes(c_step2.raw()).unwrap().into_vec();
                assert_eq!(bytes_iolist, bytes_step);

                let d1 = impl_erlang_md5_final_1(&mut env, &[c_iolist])
                    .into_result()
                    .unwrap()
                    .raw();
                let d2 = impl_erlang_md5_final_1(&mut env, &[c_step2])
                    .into_result()
                    .unwrap()
                    .raw();
                assert_eq!(
                    env.as_aligned_bytes(d1).unwrap().into_vec(),
                    env.as_aligned_bytes(d2).unwrap().into_vec()
                );
            })
            .unwrap();
    }

    #[cfg(feature = "regex")]
    #[test]
    fn re_two_tuple_capture_resets_type_and_match_limits_enforce_budget() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let mut owner = RegionOwner::with_capacity(4096, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                let subj = env.alloc_bytes(b"abc").unwrap();
                let pat = env.alloc_bytes(b"(b)").unwrap();
                let cap_a = RawWord::atom(env.atoms.intern("capture"));
                let all_a = RawWord::atom(env.atoms.intern("all"));
                let bin_a = RawWord::atom(env.atoms.intern("binary"));
                let first_a = RawWord::atom(env.atoms.intern("first"));
                let opt1 = env.alloc_tuple(&[cap_a, all_a, bin_a]).unwrap();
                let opt2 = env.ctx.heap.alloc_tuple2(cap_a, first_a);
                let opts = env.alloc_proper_list(&[opt1, opt2]).unwrap();

                let res = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(subj),
                        BifVal::from_raw_unchecked_call(pat),
                        BifVal::from_raw_unchecked_call(opts),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(env.tuple_element(res, 0).unwrap(), "match"));
                let caps = env.tuple_element(res, 1).unwrap();
                let (head, tail) = env.as_cons(caps).unwrap();
                assert!(tail.is_nil());
                assert_eq!(env.tuple_len(head), Some(2), "must reset to index tuple");
                assert_eq!(env.as_i64(env.tuple_element(head, 0).unwrap()), Some(1));
                assert_eq!(env.as_i64(env.tuple_element(head, 1).unwrap()), Some(1));

                // Backtracking pattern with trailing `'b'` so OTP 29.1.2 enters the
                // backtracking loop: `{match_limit, 5}` hits `match_limit`, while
                // `{match_limit_recursion, 5}` stays within depth and returns `nomatch`.
                let bt_subj = env.alloc_bytes(b"aaaaaaaaaaaaaaaaaaaaaaacb").unwrap();
                let bt_pat = env.alloc_bytes(br"(a+)\1+b").unwrap();
                let ml_a = RawWord::atom(env.atoms.intern("match_limit"));
                let mlr_a = RawWord::atom(env.atoms.intern("match_limit_recursion"));
                let rep_a = RawWord::atom(env.atoms.intern("report_errors"));

                let ml_opt = env.ctx.heap.alloc_tuple2(ml_a, RawWord::small(5));
                let opts_rep = env.alloc_proper_list(&[ml_opt, rep_a]).unwrap();
                let res_err = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(bt_subj),
                        BifVal::from_raw_unchecked_call(bt_pat),
                        BifVal::from_raw_unchecked_call(opts_rep),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(env.tuple_element(res_err, 0).unwrap(), "error"));
                assert!(env.is_atom_str(env.tuple_element(res_err, 1).unwrap(), "match_limit"));

                let opts_norep = env.alloc_proper_list(&[ml_opt]).unwrap();
                let res_nomatch = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(bt_subj),
                        BifVal::from_raw_unchecked_call(bt_pat),
                        BifVal::from_raw_unchecked_call(opts_norep),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(res_nomatch, "nomatch"));

                let mlr_opt = env.ctx.heap.alloc_tuple2(mlr_a, RawWord::small(5));
                let opts_rec = env.alloc_proper_list(&[mlr_opt, rep_a]).unwrap();
                let res_rec = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(bt_subj),
                        BifVal::from_raw_unchecked_call(bt_pat),
                        BifVal::from_raw_unchecked_call(opts_rec),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(res_rec, "nomatch"));

                // Zero limits short-circuit on linear patterns like `"a"`, matching OTP 29.1.2.
                let lin = env.alloc_bytes(b"a").unwrap();
                let ml0 = env.ctx.heap.alloc_tuple2(ml_a, RawWord::small(0));
                let opts_ml0 = env.alloc_proper_list(&[ml0, rep_a]).unwrap();
                let res_ml0 = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(lin),
                        BifVal::from_raw_unchecked_call(lin),
                        BifVal::from_raw_unchecked_call(opts_ml0),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(env.tuple_element(res_ml0, 0).unwrap(), "error"));
                assert!(env.is_atom_str(env.tuple_element(res_ml0, 1).unwrap(), "match_limit"));

                let mlr0 = env.ctx.heap.alloc_tuple2(mlr_a, RawWord::small(0));
                let opts_mlr0 = env.alloc_proper_list(&[mlr0, rep_a]).unwrap();
                let res_mlr0 = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(lin),
                        BifVal::from_raw_unchecked_call(lin),
                        BifVal::from_raw_unchecked_call(opts_mlr0),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(env.tuple_element(res_mlr0, 0).unwrap(), "error"));
                assert!(env.is_atom_str(
                    env.tuple_element(res_mlr0, 1).unwrap(),
                    "match_limit_recursion"
                ));

                // Inline `(*LIMIT_DEPTH=2)` without any `{match_limit_recursion, _}`
                // option must disable PCRE2 JIT and return `{error, match_limit_recursion}`
                // when `report_errors` is passed.
                #[cfg(feature = "c-pcre2")]
                {
                    let depth_subj = env.alloc_bytes(b"aaaaaaaaaa").unwrap();
                    let depth_pat = env
                        .alloc_bytes(b"(*LIMIT_DEPTH=2)(((((((((a)))))))))")
                        .unwrap();
                    let opts_rep_only = env.alloc_proper_list(&[rep_a]).unwrap();
                    let res_inline = impl_re_run_3(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(depth_subj),
                            BifVal::from_raw_unchecked_call(depth_pat),
                            BifVal::from_raw_unchecked_call(opts_rep_only),
                        ],
                    )
                    .into_result()
                    .unwrap()
                    .raw();
                    assert!(env.is_atom_str(env.tuple_element(res_inline, 0).unwrap(), "error"));
                    assert!(env.is_atom_str(
                        env.tuple_element(res_inline, 1).unwrap(),
                        "match_limit_recursion"
                    ));
                }
            })
            .unwrap();
    }

    #[test]
    fn zlib_end_checks_pending_input_and_output_handoff_survives_system_limit() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let mut owner = RegionOwner::with_capacity(8192, 512);

        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);

                // 1. Deflate end with enqueued input that was never compressed -> data_error.
                let zd = impl_zlib_open_nif_0(&mut env, &[]).into_result().unwrap();
                assert!(
                    impl_zlib_deflate_init_nif_6(
                        &mut env,
                        &[
                            zd,
                            BifVal::small(6),
                            BifVal::small(8),
                            BifVal::small(15),
                            BifVal::small(8),
                            BifVal::small(0),
                        ],
                    )
                    .into_result()
                    .is_ok()
                );
                let data = env.alloc_bytes(b"pending input").unwrap();
                assert!(
                    impl_zlib_enqueue_nif_2(
                        &mut env,
                        &[zd, BifVal::from_raw_unchecked_call(data)],
                    )
                    .into_result()
                    .is_ok()
                );
                assert!(
                    impl_zlib_deflate_end_nif_1(&mut env, &[zd])
                        .into_result()
                        .is_err()
                );
                let Some(BifColdOutcome::Exception { reason_raw, .. }) =
                    take_pending_cold_outcome().map(|b| *b)
                else {
                    panic!("expected data_error raise");
                };
                assert!(env.is_atom_str(reason_raw, "data_error"));

                // 2. Deflate quota refusal stages output; retrying after quota lifts delivers it intact.
                assert!(
                    impl_zlib_deflate_init_nif_6(
                        &mut env,
                        &[
                            zd,
                            BifVal::small(0), // stored (uncompressed) so output > 64B off-heap threshold
                            BifVal::small(8),
                            BifVal::small(15),
                            BifVal::small(8),
                            BifVal::small(0),
                        ],
                    )
                    .into_result()
                    .is_ok()
                );
                let payload: Vec<u8> = (0..256u32).map(|i| (i as u8).wrapping_mul(7)).collect();
                let payload_w = env.alloc_bytes(&payload).unwrap();
                assert!(
                    impl_zlib_enqueue_nif_2(
                        &mut env,
                        &[zd, BifVal::from_raw_unchecked_call(payload_w)],
                    )
                    .into_result()
                    .is_ok()
                );
                let tiny_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 16,
                    ..IsolateMemoryQuota::unlimited()
                });
                let refusal = with_isolate_quota(Some(&tiny_quota), || {
                    impl_zlib_deflate_nif_4(
                        &mut env,
                        &[
                            zd,
                            BifVal::small(8192),
                            BifVal::small(8192),
                            BifVal::small(4),
                        ],
                    )
                    .into_result()
                });
                assert_eq!(refusal, Err(BifErr::SystemLimit));

                // Retry without quota: must return the exact staged compressed bytes.
                let delivered = impl_zlib_deflate_nif_4(
                    &mut env,
                    &[
                        zd,
                        BifVal::small(8192),
                        BifVal::small(8192),
                        BifVal::small(4),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert!(env.is_atom_str(env.tuple_element(delivered, 0).unwrap(), "finished"));
                let chunk_list = env.tuple_element(delivered, 1).unwrap();
                let (comp_bin, _) = env.as_cons(chunk_list).unwrap();
                let comp_bytes = env.as_aligned_bytes(comp_bin).unwrap().into_vec();
                assert!(
                    impl_zlib_deflate_end_nif_1(&mut env, &[zd])
                        .into_result()
                        .is_ok()
                );

                // 3. Inflate quota refusal stages output; retrying delivers exact payload.
                let zi = impl_zlib_open_nif_0(&mut env, &[]).into_result().unwrap();
                assert!(
                    impl_zlib_inflate_init_nif_3(
                        &mut env,
                        &[zi, BifVal::small(15), BifVal::small(0)],
                    )
                    .into_result()
                    .is_ok()
                );
                let mut comp_plus_trailing = comp_bytes.clone();
                comp_plus_trailing.extend_from_slice(&[1, 2, 3]);
                let comp_w = env.alloc_bytes(&comp_plus_trailing).unwrap();
                assert!(
                    impl_zlib_enqueue_nif_2(
                        &mut env,
                        &[zi, BifVal::from_raw_unchecked_call(comp_w)],
                    )
                    .into_result()
                    .is_ok()
                );
                let inf_refusal = with_isolate_quota(Some(&tiny_quota), || {
                    impl_zlib_inflate_nif_4(
                        &mut env,
                        &[
                            zi,
                            BifVal::small(8192),
                            BifVal::small(16384),
                            BifVal::small(0),
                        ],
                    )
                    .into_result()
                });
                assert_eq!(inf_refusal, Err(BifErr::SystemLimit));

                let inf_ok = impl_zlib_inflate_nif_4(
                    &mut env,
                    &[
                        zi,
                        BifVal::small(8192),
                        BifVal::small(16384),
                        BifVal::small(0),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let inf_chunks = env.tuple_element(inf_ok, 1).unwrap();
                let (out_bin, _) = env.as_cons(inf_chunks).unwrap();
                assert_eq!(env.as_aligned_bytes(out_bin).unwrap().into_vec(), payload);

                // 4. Inflate reached EOS, but trailing bytes remain in queue -> inflateEnd raises data_error!
                assert!(
                    impl_zlib_inflate_end_nif_1(&mut env, &[zi])
                        .into_result()
                        .is_err()
                );
                let Some(BifColdOutcome::Exception { reason_raw, .. }) =
                    take_pending_cold_outcome().map(|b| *b)
                else {
                    panic!("expected data_error raise on inflateEnd with pending input");
                };
                assert!(env.is_atom_str(reason_raw, "data_error"));
            })
            .unwrap();
    }
}

#[cfg(test)]
mod boot_cold_restore_tests {
    use super::*;
    use dreamvm_core_heap::cold_resources::{BootColdDescriptor, BootColdSerializer};

    #[test]
    fn restore_refuses_arrays_a_fresh_constructor_cannot_produce() {
        let serializer = ErlangColdSerializer;
        for (size, values) in [(0, vec![]), (2, vec![1]), (1, vec![1, 2])] {
            let desc = BootColdDescriptor::Counters {
                size,
                stripes: 1,
                values,
            };
            assert!(serializer.try_rehydrate(&desc).is_none(), "{desc:?}");
        }
        let empty_atomics = BootColdDescriptor::Atomics {
            signed: true,
            words: Vec::new(),
        };
        assert!(serializer.try_rehydrate(&empty_atomics).is_none());
    }

    #[test]
    fn restored_counters_and_atomics_keep_values_and_retire_when_freed() {
        let serializer = ErlangColdSerializer;
        let counters = BootColdDescriptor::Counters {
            size: 3,
            stripes: 4,
            values: vec![5, -1, 7],
        };
        let (arc, dtor, ..) = serializer.try_rehydrate(&counters).expect("counters");
        let res = Arc::clone(&arc.downcast_ref::<CountersSlot>().expect("slot").0);
        assert_eq!(
            (0..3).map(|i| res.get(i)).collect::<Vec<_>>(),
            [Some(5), Some(-1), Some(7)]
        );
        dtor.expect("restored counters retire like fresh ones")(&*arc);
        assert!(res.retired.load(Ordering::Acquire));

        let atomics = BootColdDescriptor::Atomics {
            signed: false,
            words: vec![9, u64::MAX],
        };
        let (arc, dtor, ..) = serializer.try_rehydrate(&atomics).expect("atomics");
        let res = Arc::clone(&arc.downcast_ref::<AtomicsSlot>().expect("slot").0);
        let words: Vec<u64> = res
            .cells
            .iter()
            .map(|c| c.load(Ordering::Acquire))
            .collect();
        assert_eq!(words, [9, u64::MAX]);
        dtor.expect("restored atomics retire like fresh ones")(&*arc);
        assert!(res.retired.load(Ordering::Acquire));
    }

    #[cfg(feature = "regex")]
    #[test]
    fn regex_boot_spec_round_trips_each_flag_bit() {
        for bit in 0..16 {
            let mut flags = CompileFlags {
                newline: NewlineConvention::AnyCrLf,
                bsr: BsrMode::AnyCrLf,
                ..CompileFlags::default()
            };
            *regex_boot_flag_bits(&mut flags)[bit] = true;
            let Ok(engine) = crate::re::compile_engine("a", &flags) else {
                continue;
            };
            let spec = encode_regex_boot_spec(&CompiledRegex::new(engine, "a".to_owned(), flags));
            assert_eq!(
                spec[..4],
                [
                    (1u16 << bit).to_le_bytes()[0],
                    (1u16 << bit).to_le_bytes()[1],
                    3,
                    1
                ]
            );
            let restored = decode_regex_boot_spec(&spec).expect("decodes");
            assert_eq!(encode_regex_boot_spec(&restored), spec, "bit {bit}");
        }
    }

    #[test]
    fn is_builtin_3_matches_otp_on_negative_large_and_bignum_arities() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::bigint::from_sign_and_limbs;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(2048, 0);
        let erlang_id = atoms.intern("erlang");
        let hd_id = atoms.intern("hd");
        let foo_id = atoms.intern("foo");

        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let m_erlang = BifVal::atom(erlang_id);
                let f_hd = BifVal::atom(hd_id);
                let a_foo = BifVal::atom(foo_id);
                let pos_big = BifVal::from_raw_unchecked_call(from_sign_and_limbs(
                    &mut env.ctx.heap,
                    false,
                    &[0, 1 << 36],
                ));
                let neg_big = BifVal::from_raw_unchecked_call(from_sign_and_limbs(
                    &mut env.ctx.heap,
                    true,
                    &[0, 1 << 36],
                ));
                let flt = BifVal::from_raw_unchecked_call(env.ctx.heap.alloc_float(1.0));

                assert_eq!(
                    impl_erlang_is_builtin_3(&mut env, &[m_erlang, f_hd, BifVal::small(1)]),
                    BifRet::ok(BifVal::atom(ATOM_TRUE))
                );
                assert_eq!(
                    impl_erlang_is_builtin_3(&mut env, &[m_erlang, f_hd, BifVal::small(-1)]),
                    BifRet::ok(BifVal::atom(ATOM_FALSE))
                );
                assert_eq!(
                    impl_erlang_is_builtin_3(&mut env, &[m_erlang, f_hd, BifVal::small(256)]),
                    BifRet::ok(BifVal::atom(ATOM_FALSE))
                );
                assert_eq!(
                    impl_erlang_is_builtin_3(
                        &mut env,
                        &[m_erlang, f_hd, BifVal::small((1i64 << 59) - 1)]
                    ),
                    BifRet::ok(BifVal::atom(ATOM_FALSE))
                );
                assert_eq!(
                    impl_erlang_is_builtin_3(
                        &mut env,
                        &[m_erlang, f_hd, BifVal::small(-(1i64 << 59))]
                    ),
                    BifRet::ok(BifVal::atom(ATOM_FALSE))
                );

                // Bignum and non-integer arities, or non-atom M/F, raise badarg as in OTP.
                for bad_args in [
                    [m_erlang, f_hd, pos_big],
                    [m_erlang, f_hd, neg_big],
                    [m_erlang, f_hd, flt],
                    [m_erlang, f_hd, a_foo],
                    [BifVal::small(1), f_hd, BifVal::small(1)],
                    [m_erlang, BifVal::small(1), BifVal::small(1)],
                ] {
                    assert_eq!(
                        impl_erlang_is_builtin_3(&mut env, &bad_args),
                        BifRet::err(BifErr::BadArg)
                    );
                }
            })
            .unwrap();
    }
}
