//! Extended Core OTP 29 `erlang`, `lists`, `maps`, and `erts_internal` BIFs (`#![forbid(unsafe_code)]`),
//! returning single-register `BifRet<'call>` (`8 B` in `rax`, `0` `sret` spills) with panic-free
//! stack-buffered integer formatting (`[u8; 24]` / `[u8; 66]`), arbitrary-precision `HDR_BIG_INT`
//! parsing/formatting, zero-`Vec` `iolist_size/1` traversal, and zero-copy
//! `BifCtx::split_young_for_write` list construction.

use core::cmp::Ordering;
use core::hint::cold_path;

use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_pairs_raw,
    alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_core_heap::region::{HeapMut, compute_flatmap_flags, pack_bytes_le_into_slice};
use dreamvm_core_word::{
    AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE,
    HeaderSubtag, HeaderWord, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW,
    RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::registry::{CoreBifEntry, CoreBifEnv};
use crate::{BifCtx, BifErr, BifRet, BifVal};

const MAP_NEXT_CHUNK_SIZE: usize = 32;
const INLINE_TRAVERSAL_STACK: usize = 16;

/// Hard upper bound on parsed `HDR_BIG_INT` magnitude limbs (`4096` limbs = `262,144` bits).
const MAX_PARSED_BIGINT_LIMBS: usize = 4096;

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & 0b110) == 0
}

#[inline(always)]
const fn is_cons_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_CONS
        || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

#[inline(always)]
const fn is_tuple_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_TUPLE
        || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
}

#[inline(always)]
const fn is_boxed_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_BOXED
        || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_BOXED)
}

/// Static zero-`dyn` table of extended OTP 29 stdlib BIFs (`erlang`, `lists`, `maps`, `erts_internal`).
pub static EXT_STDLIB_BIF_TABLE: &[CoreBifEntry] = &[
    CoreBifEntry {
        module: "erlang",
        name: "integer_to_binary",
        arity: 1,
        func: cbif_erlang_integer_to_binary_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "integer_to_binary",
        arity: 2,
        func: cbif_erlang_integer_to_binary_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_integer",
        arity: 1,
        func: cbif_erlang_binary_to_integer_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_integer",
        arity: 2,
        func: cbif_erlang_binary_to_integer_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "integer_to_list",
        arity: 1,
        func: cbif_erlang_integer_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "integer_to_list",
        arity: 2,
        func: cbif_erlang_integer_to_list_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_integer",
        arity: 1,
        func: cbif_erlang_list_to_integer_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_integer",
        arity: 2,
        func: cbif_erlang_list_to_integer_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "tuple_to_list",
        arity: 1,
        func: cbif_erlang_tuple_to_list,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_tuple",
        arity: 1,
        func: cbif_erlang_list_to_tuple,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_list",
        arity: 1,
        func: cbif_erlang_binary_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_list",
        arity: 3,
        func: cbif_erlang_binary_to_list_3,
    },
    CoreBifEntry {
        module: "erlang",
        name: "iolist_size",
        arity: 1,
        func: cbif_erlang_iolist_size,
    },
    CoreBifEntry {
        module: "lists",
        name: "append",
        arity: 2,
        func: cbif_lists_append_2,
    },
    CoreBifEntry {
        module: "lists",
        name: "flatten",
        arity: 1,
        func: cbif_lists_flatten_1,
    },
    CoreBifEntry {
        module: "maps",
        name: "keys",
        arity: 1,
        func: cbif_maps_keys_1,
    },
    CoreBifEntry {
        module: "maps",
        name: "values",
        arity: 1,
        func: cbif_maps_values_1,
    },
    CoreBifEntry {
        module: "maps",
        name: "to_list",
        arity: 1,
        func: cbif_maps_to_list_1,
    },
    CoreBifEntry {
        module: "maps",
        name: "from_list",
        arity: 1,
        func: cbif_maps_from_list_1,
    },
    CoreBifEntry {
        module: "erts_internal",
        name: "map_next",
        arity: 3,
        func: cbif_erts_internal_map_next_3,
    },
    CoreBifEntry {
        module: "erts_internal",
        name: "term_type",
        arity: 1,
        func: cbif_erts_internal_term_type_1,
    },
    CoreBifEntry {
        module: "erts_internal",
        name: "map_to_tuple_keys",
        arity: 1,
        func: cbif_erts_internal_map_to_tuple_keys_1,
    },
    CoreBifEntry {
        module: "erts_internal",
        name: "map_hashmap_children",
        arity: 1,
        func: cbif_erts_internal_map_hashmap_children_1,
    },
];

/// Static zero-`dyn` lookup & dispatch facade over [`EXT_STDLIB_BIF_TABLE`].
pub struct ExtStdlibBifRegistry;

impl ExtStdlibBifRegistry {
    #[inline]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        EXT_STDLIB_BIF_TABLE
            .iter()
            .position(|e| e.arity == arity && e.module == module && e.name == name)
    }

    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms.with_read_slice(|slice| {
            let m = slice.get(mod_atom as usize)?.as_str();
            let f = slice.get(fun_atom as usize)?.as_str();
            Self::resolve_by_names(m, f, arity)
        })
    }

    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(entry) = EXT_STDLIB_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

// ============================================================================
// Integer <-> Binary / List Conversions (Panic-Free Stack Buffers + `HDR_BIG_INT`)
// ============================================================================

#[inline(always)]
fn alloc_small_heap_bin_raw(heap: &mut HeapMut<'_>, bytes: &[u8]) -> RawWord {
    let data_words = bytes.len().div_ceil(8);
    let total_words = 1 + data_words;
    let top = heap.young_top;
    if let Some(end) = top.checked_add(total_words)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::heap_bin_header(bytes.len());
        if let Some(payload) = dst.get_mut(1..) {
            pack_bytes_le_into_slice(payload, bytes);
        }
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_heap_bin(bytes)
}

#[inline(always)]
fn format_i64_base10(val: i64, buf: &mut [u8; 24]) -> &[u8] {
    if val == 0 {
        buf[23] = b'0';
        return &buf[23..];
    }
    let neg = val < 0;
    let mut mag: u64 = val.unsigned_abs();
    let mut written = 0usize;
    for slot in buf.iter_mut().rev() {
        if mag == 0 {
            if neg {
                *slot = b'-';
                written += 1;
            }
            break;
        }
        *slot = b'0' + ((mag % 10) as u8);
        mag /= 10;
        written += 1;
    }
    buf.get(buf.len() - written..).unwrap_or(&[])
}

#[inline(always)]
fn format_i64_base(val: i64, base: u32, buf: &mut [u8; 66]) -> &[u8] {
    if val == 0 {
        buf[65] = b'0';
        return &buf[65..];
    }
    let neg = val < 0;
    let mut mag: u64 = val.unsigned_abs();
    let b = u64::from(base);
    let mut written = 0usize;
    for slot in buf.iter_mut().rev() {
        if mag == 0 {
            if neg {
                *slot = b'-';
                written += 1;
            }
            break;
        }
        let d = (mag % b) as u8;
        *slot = if d < 10 { b'0' + d } else { b'A' + (d - 10) };
        mag /= b;
        written += 1;
    }
    buf.get(buf.len() - written..).unwrap_or(&[])
}

fn read_bigint_in_heap<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<(bool, &'a [RawWord])> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let limb_count = RawWord::header_payload(hdr);
    if limb_count == 0 {
        return None;
    }
    let is_neg = ((hdr >> 7) & 1) != 0;
    let limbs = tail.get(1..1 + limb_count)?;
    Some((is_neg, limbs))
}

fn alloc_bigint_in_heap(heap: &mut HeapMut<'_>, is_neg: bool, limbs: &[RawWord]) -> RawWord {
    let hdr =
        RawWord(HeaderWord::new(HeaderSubtag::BigInt, u8::from(is_neg), limbs.len() as u64).0);
    let total = 1 + limbs.len();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = hdr;
        if let Some(payload) = dst.get_mut(1..) {
            payload.copy_from_slice(limbs);
        }
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    let scratch = heap.overflow_mut();
    let idx = scratch.words.len();
    scratch.words.reserve(total);
    scratch.words.push(hdr);
    scratch.words.extend_from_slice(limbs);
    RawWord::overflow_ref(TAG_BOXED, idx)
}

/// The digits of a bignum in `base` (`2..=36`, upper-case letters), with a leading `-` when
/// `is_neg`, as `integer_to_list/2` and the ERTS term printer write it.
pub fn format_bigint_bytes(is_neg: bool, raw_limbs: &[RawWord], base: u32) -> Vec<u8> {
    let mut work: Vec<u64> = raw_limbs.iter().map(|w| w.0).collect();
    while work.last() == Some(&0) {
        work.pop();
    }
    if work.is_empty() {
        return vec![b'0'];
    }
    let b = u64::from(base);
    let mut chunk_base: u64 = b;
    let mut chunk_digits: usize = 1;
    while let Some(next) = chunk_base.checked_mul(b) {
        if next > (1u64 << 32) {
            break;
        }
        chunk_base = next;
        chunk_digits += 1;
    }
    let cb128 = u128::from(chunk_base);
    let mut rev_digits: Vec<u8> = Vec::with_capacity(work.len() * 20 + 2);
    while !work.is_empty() {
        let mut rem: u128 = 0;
        for limb in work.iter_mut().rev() {
            let cur = (rem << 64) | u128::from(*limb);
            *limb = (cur / cb128) as u64;
            rem = cur % cb128;
        }
        while work.last() == Some(&0) {
            work.pop();
        }
        let mut r = rem as u64;
        if work.is_empty() {
            while r > 0 {
                let d = (r % b) as u8;
                rev_digits.push(if d < 10 { b'0' + d } else { b'A' + (d - 10) });
                r /= b;
            }
        } else {
            for _ in 0..chunk_digits {
                let d = (r % b) as u8;
                rev_digits.push(if d < 10 { b'0' + d } else { b'A' + (d - 10) });
                r /= b;
            }
        }
    }
    if is_neg {
        rev_digits.push(b'-');
    }
    rev_digits.reverse();
    rev_digits
}

#[inline(never)]
#[cold]
fn format_bigint_to_binary_slow<'call>(
    ctx: &mut BifCtx<'call>,
    int_raw: RawWord,
    base: u32,
) -> BifRet<'call> {
    cold_path();
    let Some((is_neg, limbs)) = read_bigint_in_heap(&ctx.heap, int_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let bytes = format_bigint_bytes(is_neg, limbs, base);
    BifRet::ok(ctx.binary(&bytes))
}

#[inline(never)]
#[cold]
fn format_bigint_to_list_slow<'call>(
    ctx: &mut BifCtx<'call>,
    int_raw: RawWord,
    base: u32,
) -> BifRet<'call> {
    cold_path();
    let Some((is_neg, limbs)) = read_bigint_in_heap(&ctx.heap, int_raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let bytes = format_bigint_bytes(is_neg, limbs, base);
    BifRet::ok(BifVal::from_raw_unchecked_call(build_byte_list_raw(
        &mut ctx.heap,
        &bytes,
    )))
}

/// `erlang:integer_to_binary/1` — base-10 stack `[u8; 24]` formatter returning `BifRet<'call>`
/// in `rax` (`0` `sret` spills, `0` `Vec` heap allocations, `0` `panic_bounds_check` calls).
#[inline(never)]
pub fn bif_integer_to_binary_10<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(val) = int_val.as_small() else {
        return format_bigint_to_binary_slow(ctx, int_val.raw(), 10);
    };
    let mut buf = [0u8; 24];
    let formatted = format_i64_base10(val, &mut buf);
    let bin = alloc_small_heap_bin_raw(&mut ctx.heap, formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(bin))
}

/// `erlang:integer_to_binary/2` — bases `2..=36`, zero-`Vec` stack `[u8; 66]` buffer on `Small`.
pub fn bif_integer_to_binary<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(base) = base_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(val) = int_val.as_small() else {
        return format_bigint_to_binary_slow(ctx, int_val.raw(), base as u32);
    };
    let mut buf = [0u8; 66];
    let formatted = format_i64_base(val, base as u32, &mut buf);
    let bin = alloc_small_heap_bin_raw(&mut ctx.heap, formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(bin))
}

/// `erlang:integer_to_list/1`
pub fn bif_integer_to_list_10<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(val) = int_val.as_small() else {
        return format_bigint_to_list_slow(ctx, int_val.raw(), 10);
    };
    let mut buf = [0u8; 24];
    let formatted = format_i64_base10(val, &mut buf);
    BifRet::ok(BifVal::from_raw_unchecked_call(build_byte_list_raw(
        &mut ctx.heap,
        formatted,
    )))
}

/// `erlang:integer_to_list/2`
pub fn bif_integer_to_list<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(base) = base_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(val) = int_val.as_small() else {
        return format_bigint_to_list_slow(ctx, int_val.raw(), base as u32);
    };
    let mut buf = [0u8; 66];
    let formatted = format_i64_base(val, base as u32, &mut buf);
    BifRet::ok(BifVal::from_raw_unchecked_call(build_byte_list_raw(
        &mut ctx.heap,
        formatted,
    )))
}

#[inline(always)]
fn decode_digit(b: u8, base_u: u64) -> Option<u64> {
    let d = match b {
        b'0'..=b'9' => u64::from(b - b'0'),
        b'a'..=b'z' => u64::from(b - b'a' + 10),
        b'A'..=b'Z' => u64::from(b - b'A' + 10),
        _ => return None,
    };
    (d < base_u).then_some(d)
}

#[inline(always)]
fn finalize_u64_integer(heap: &mut HeapMut<'_>, neg: bool, mag: u64) -> RawWord {
    if mag == 0 {
        return RawWord::small(0);
    }
    if neg {
        if mag <= dreamvm_core_word::SMALL_MIN.unsigned_abs() {
            return RawWord::small((mag as i64).wrapping_neg());
        }
    } else if mag <= dreamvm_core_word::SMALL_MAX as u64 {
        return RawWord::small(mag as i64);
    }
    alloc_bigint_in_heap(heap, neg, &[RawWord(mag)])
}

#[inline(never)]
#[cold]
fn parse_bigint_digits_slow(
    heap: &mut HeapMut<'_>,
    neg: bool,
    digits: &[u8],
    base_u: u64,
) -> Result<RawWord, BifErr> {
    cold_path();
    let mut limbs: Vec<u64> = Vec::with_capacity(4);
    let mut over_limit = false;
    let b128 = u128::from(base_u);

    for &byte in digits {
        let Some(d) = decode_digit(byte, base_u) else {
            return Err(BifErr::BadArg);
        };
        if over_limit {
            continue;
        }
        if limbs.is_empty() {
            if d != 0 {
                limbs.push(d);
            }
            continue;
        }
        let mut carry = u128::from(d);
        for limb in &mut limbs {
            let prod = u128::from(*limb) * b128 + carry;
            *limb = prod as u64;
            carry = prod >> 64;
        }
        if carry != 0 {
            if limbs.len() >= MAX_PARSED_BIGINT_LIMBS {
                over_limit = true;
            } else {
                limbs.push(carry as u64);
            }
        }
    }

    if over_limit {
        return Err(BifErr::SystemLimit);
    }
    if limbs.is_empty() {
        return Ok(RawWord::small(0));
    }
    if limbs.len() == 1 {
        return Ok(finalize_u64_integer(heap, neg, limbs[0]));
    }
    let raw_limbs: Vec<RawWord> = limbs.into_iter().map(RawWord).collect();
    Ok(alloc_bigint_in_heap(heap, neg, &raw_limbs))
}

fn parse_integer_bytes_in_heap(
    heap: &mut HeapMut<'_>,
    bytes: &[u8],
    base: i64,
) -> Result<RawWord, BifErr> {
    if !(2..=36).contains(&base) {
        return Err(BifErr::BadArg);
    }
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(BifErr::BadArg);
    };
    let (neg, digits) = match first {
        b'+' => (false, rest),
        b'-' => (true, rest),
        _ => (false, bytes),
    };
    if digits.is_empty() {
        return Err(BifErr::BadArg);
    }

    let base_u = base as u64;
    let mut mag: u64 = 0;

    for &b in digits {
        let Some(d) = decode_digit(b, base_u) else {
            return Err(BifErr::BadArg);
        };
        match mag.checked_mul(base_u).and_then(|m| m.checked_add(d)) {
            Some(next) => mag = next,
            None => return parse_bigint_digits_slow(heap, neg, digits, base_u),
        }
    }

    Ok(finalize_u64_integer(heap, neg, mag))
}

/// `erlang:binary_to_integer/1`
#[inline]
pub fn bif_binary_to_integer<'call>(
    ctx: &mut BifCtx<'call>,
    bin_val: BifVal<'call>,
) -> BifRet<'call> {
    bif_binary_to_integer_base(ctx, bin_val, BifVal::small(10))
}

/// `erlang:binary_to_integer/2`
pub fn bif_binary_to_integer_base<'call>(
    ctx: &mut BifCtx<'call>,
    bin_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(base) = base_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let parsed_fast = {
        let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, bin_val.raw()) else {
            return BifRet::err(BifErr::BadArg);
        };
        parse_integer_preview(bytes.as_slice(), base as u64)
    };
    match parsed_fast {
        PreviewInt::SmallOrU64 { neg, mag } => {
            let w = finalize_u64_integer(&mut ctx.heap, neg, mag);
            BifRet::ok(BifVal::from_raw_unchecked_call(w))
        }
        PreviewInt::BigDigits { neg, owned } => {
            match parse_bigint_digits_slow(&mut ctx.heap, neg, &owned, base as u64) {
                Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
                Err(e) => BifRet::err(e),
            }
        }
        PreviewInt::BadArg => BifRet::err(BifErr::BadArg),
    }
}

enum PreviewInt {
    SmallOrU64 { neg: bool, mag: u64 },
    BigDigits { neg: bool, owned: Vec<u8> },
    BadArg,
}

#[inline]
fn parse_integer_preview(bytes: &[u8], base_u: u64) -> PreviewInt {
    let Some((&first, rest)) = bytes.split_first() else {
        return PreviewInt::BadArg;
    };
    let (neg, digits) = match first {
        b'+' => (false, rest),
        b'-' => (true, rest),
        _ => (false, bytes),
    };
    if digits.is_empty() {
        return PreviewInt::BadArg;
    }
    let mut mag: u64 = 0;
    for &b in digits {
        let Some(d) = decode_digit(b, base_u) else {
            return PreviewInt::BadArg;
        };
        match mag.checked_mul(base_u).and_then(|m| m.checked_add(d)) {
            Some(next) => mag = next,
            None => {
                return PreviewInt::BigDigits {
                    neg,
                    owned: digits.to_vec(),
                };
            }
        }
    }
    PreviewInt::SmallOrU64 { neg, mag }
}

/// `erlang:list_to_integer/1`
#[inline]
pub fn bif_list_to_integer<'call>(
    ctx: &mut BifCtx<'call>,
    list_val: BifVal<'call>,
) -> BifRet<'call> {
    bif_list_to_integer_base(ctx, list_val, BifVal::small(10))
}

/// `erlang:list_to_integer/2`
pub fn bif_list_to_integer_base<'call>(
    ctx: &mut BifCtx<'call>,
    list_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(base) = base_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let mut stack_buf = [0u8; 64];
    let mut stack_len = 0usize;
    let mut spill: Option<Vec<u8>> = None;
    let mut cur = list_val.raw();

    while is_cons_word(cur) {
        let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(byte) = pair[0].as_small() else {
            return BifRet::err(BifErr::BadArg);
        };
        if !(0..=255).contains(&byte) {
            return BifRet::err(BifErr::BadArg);
        }
        let b = byte as u8;
        if let Some(vec) = spill.as_mut() {
            vec.push(b);
        } else if let Some(slot) = stack_buf.get_mut(stack_len) {
            *slot = b;
            stack_len += 1;
        } else {
            let mut vec = Vec::with_capacity(128);
            vec.extend_from_slice(&stack_buf);
            vec.push(b);
            spill = Some(vec);
        }
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }

    let slice = match spill.as_ref() {
        Some(v) => v.as_slice(),
        None => stack_buf.get(..stack_len).unwrap_or(&[]),
    };
    match parse_integer_bytes_in_heap(&mut ctx.heap, slice, base) {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Err(e) => BifRet::err(e),
    }
}

// ============================================================================
// Tuple / Binary / IOList Conversions
// ============================================================================

/// `erlang:tuple_to_list/1` — single-pass zero-`Vec` construction via `split_young_for_write`.
pub fn bif_tuple_to_list<'call>(ctx: &mut BifCtx<'call>, tup_val: BifVal<'call>) -> BifRet<'call> {
    let raw = tup_val.raw();
    if raw.0 == EMPTY_TUPLE_RAW {
        return BifRet::ok(BifVal::nil());
    }

    if let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(src_tail) = read.object_tail(raw, TAG_TUPLE)
        && let Some(&hdr) = src_tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        let arity = RawWord::header_payload(hdr.0);
        if arity == 0 {
            return BifRet::ok(BifVal::nil());
        }
        if let Some(elems) = src_tail.get(1..1 + arity)
            && let Some(need) = arity.checked_mul(2)
            && let Some(dst) = young_free.get_mut(..need)
        {
            for (i, (cell, &elem)) in dst
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(elems.iter())
                .enumerate()
            {
                cell[0] = elem;
                cell[1] = if i + 1 < arity {
                    RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                } else {
                    RawWord::nil()
                };
            }
            ctx.advance_young_top(top + need);
            return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                TAG_CONS,
                SPACE_YOUNG,
                top,
            )));
        }
    }

    cold_path();
    let elems_opt = {
        let Some(tail) = ctx.heap.object_tail(raw, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return BifRet::err(BifErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        tail.get(1..1 + arity).map(|s| s.to_vec())
    };
    let Some(elems) = elems_opt else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = build_word_list_raw(&mut ctx.heap, &elems, RawWord::nil());
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

/// `erlang:list_to_tuple/1`
pub fn bif_list_to_tuple<'call>(ctx: &mut BifCtx<'call>, list_val: BifVal<'call>) -> BifRet<'call> {
    let mut cur = list_val.raw();
    if cur.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::EMPTY_TUPLE));
    }

    let mut stack_elems = [RawWord::nil(); 16];
    let mut stack_len = 0usize;
    let mut spill: Option<Vec<RawWord>> = None;

    while is_cons_word(cur) {
        let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return BifRet::err(BifErr::BadArg);
        };
        let elem = pair[0];
        if let Some(vec) = spill.as_mut() {
            vec.push(elem);
        } else if let Some(slot) = stack_elems.get_mut(stack_len) {
            *slot = elem;
            stack_len += 1;
        } else {
            let mut vec = Vec::with_capacity(32);
            vec.extend_from_slice(&stack_elems);
            vec.push(elem);
            spill = Some(vec);
        }
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }

    let slice = match spill.as_ref() {
        Some(v) => v.as_slice(),
        None => stack_elems.get(..stack_len).unwrap_or(&[]),
    };
    let tup = ctx.heap.alloc_tuple(slice);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

/// `erlang:binary_to_list/1`
pub fn bif_binary_to_list<'call>(ctx: &mut BifCtx<'call>, bin_val: BifVal<'call>) -> BifRet<'call> {
    let raw = bin_val.raw();
    if let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(tail) = read.object_tail(raw, TAG_BOXED)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_REFC_BIN
        && let Some(&id_w) = tail.get(1)
    {
        let total = RawWord::header_payload(hdr.0);
        if let Some(src) = read.bins.get_slice(id_w.0 as u32, total) {
            if src.is_empty() {
                return BifRet::ok(BifVal::nil());
            }
            if let Some(need) = src.len().checked_mul(2)
                && let Some(dst) = young_free.get_mut(..need)
            {
                let n = src.len();
                for (i, (cell, &b)) in dst
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(src.iter())
                    .enumerate()
                {
                    cell[0] = RawWord::small(i64::from(b));
                    cell[1] = if i + 1 < n {
                        RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                    } else {
                        RawWord::nil()
                    };
                }
                ctx.advance_young_top(top + need);
                return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                    TAG_CONS,
                    SPACE_YOUNG,
                    top,
                )));
            }
        }
    }

    enum Materialized {
        Inline([u8; ON_HEAP_BIN_LIMIT], u8),
        Owned(Vec<u8>),
    }
    let mat = {
        let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, raw) else {
            return BifRet::err(BifErr::BadArg);
        };
        match bytes {
            BinBytes::Inline { buf, len } => Materialized::Inline(buf, len),
            BinBytes::Borrowed(s) => Materialized::Owned(s.to_vec()),
            BinBytes::Owned(v) => Materialized::Owned(v),
        }
    };
    let list = match &mat {
        Materialized::Inline(buf, len) => {
            build_byte_list_raw(&mut ctx.heap, buf.get(..(*len as usize)).unwrap_or(&[]))
        }
        Materialized::Owned(v) => build_byte_list_raw(&mut ctx.heap, v),
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

/// `erlang:binary_to_list/3` (`1 <= Start <= Stop <= byte_size(Bin)`).
pub fn bif_binary_to_list_range<'call>(
    ctx: &mut BifCtx<'call>,
    bin_val: BifVal<'call>,
    start_val: BifVal<'call>,
    stop_val: BifVal<'call>,
) -> BifRet<'call> {
    let (Some(start), Some(stop)) = (start_val.as_small(), stop_val.as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if start < 1 || stop < start {
        return BifRet::err(BifErr::BadArg);
    }
    let start_idx = (start as usize) - 1;
    let stop_idx = stop as usize;

    let raw = bin_val.raw();
    if let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(tail) = read.object_tail(raw, TAG_BOXED)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_REFC_BIN
        && let Some(&id_w) = tail.get(1)
    {
        let total = RawWord::header_payload(hdr.0);
        if let Some(full) = read.bins.get_slice(id_w.0 as u32, total) {
            let Some(sub) = full.get(start_idx..stop_idx) else {
                return BifRet::err(BifErr::BadArg);
            };
            if let Some(need) = sub.len().checked_mul(2)
                && let Some(dst) = young_free.get_mut(..need)
            {
                let n = sub.len();
                for (i, (cell, &b)) in dst
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(sub.iter())
                    .enumerate()
                {
                    cell[0] = RawWord::small(i64::from(b));
                    cell[1] = if i + 1 < n {
                        RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                    } else {
                        RawWord::nil()
                    };
                }
                ctx.advance_young_top(top + need);
                return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                    TAG_CONS,
                    SPACE_YOUNG,
                    top,
                )));
            }
        }
    }

    enum SubMat {
        Inline([u8; ON_HEAP_BIN_LIMIT], u8),
        Owned(Vec<u8>),
    }
    let mat = {
        let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, raw) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(sub) = bytes.as_slice().get(start_idx..stop_idx) else {
            return BifRet::err(BifErr::BadArg);
        };
        if sub.len() <= ON_HEAP_BIN_LIMIT {
            let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
            if let Some(dst) = buf.get_mut(..sub.len()) {
                dst.copy_from_slice(sub);
            }
            SubMat::Inline(buf, sub.len() as u8)
        } else {
            SubMat::Owned(sub.to_vec())
        }
    };
    let list = match &mat {
        SubMat::Inline(buf, len) => {
            build_byte_list_raw(&mut ctx.heap, buf.get(..(*len as usize)).unwrap_or(&[]))
        }
        SubMat::Owned(v) => build_byte_list_raw(&mut ctx.heap, v),
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

#[inline(never)]
#[cold]
fn push_spill_stack(
    inline_stack: &[RawWord; INLINE_TRAVERSAL_STACK],
    spill: &mut Option<Vec<RawWord>>,
    word: RawWord,
) {
    cold_path();
    let vec = spill.get_or_insert_with(|| {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(inline_stack);
        v
    });
    vec.push(word);
}

#[inline(always)]
fn pop_traversal_stack(
    inline_stack: &[RawWord; INLINE_TRAVERSAL_STACK],
    inline_len: &mut usize,
    spill: &mut Option<Vec<RawWord>>,
) -> Option<RawWord> {
    if let Some(vec) = spill.as_mut() {
        return vec.pop();
    }
    if *inline_len == 0 {
        return None;
    }
    *inline_len -= 1;
    inline_stack.get(*inline_len).copied()
}

/// `erlang:iolist_size/1` — tail-steps flat lists with an inline `[RawWord; 16]` stack
/// (`0` `Vec` heap allocations on flat and `<= 16`-deep iolists; spill `Vec` for `10,000`-deep lists).
pub fn bif_iolist_size<'call>(ctx: &BifCtx<'call>, iolist_val: BifVal<'call>) -> BifRet<'call> {
    let root = iolist_val.raw();
    if root.is_nil() {
        return BifRet::ok(BifVal::small(0));
    }
    if let Some(len) = aligned_binary_byte_len(&ctx.heap, root) {
        return match RawWord::try_from_i64(len as i64) {
            Some(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
            None => BifRet::err(BifErr::SystemLimit),
        };
    }
    if !is_cons_word(root) {
        return BifRet::err(BifErr::BadArg);
    }

    let mut total: u128 = 0;
    let mut inline_stack = [RawWord::nil(); INLINE_TRAVERSAL_STACK];
    let mut inline_len = 0usize;
    let mut spill: Option<Vec<RawWord>> = None;
    let mut next_cur = Some(root);

    while let Some(mut cur) = next_cur {
        while is_cons_word(cur) {
            let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let head = pair[0];
            let tail = pair[1];

            if is_cons_word(head) {
                if !tail.is_nil() {
                    if is_cons_word(tail) {
                        if spill.is_none()
                            && let Some(slot) = inline_stack.get_mut(inline_len)
                        {
                            *slot = tail;
                            inline_len += 1;
                        } else {
                            push_spill_stack(&inline_stack, &mut spill, tail);
                        }
                    } else if let Some(len) = aligned_binary_byte_len(&ctx.heap, tail) {
                        total += len as u128;
                    } else {
                        return BifRet::err(BifErr::BadArg);
                    }
                }
                cur = head;
                continue;
            }

            if let Some(b) = head.as_small() {
                if !(0..=255).contains(&b) {
                    return BifRet::err(BifErr::BadArg);
                }
                total += 1;
            } else if !head.is_nil() {
                if let Some(len) = aligned_binary_byte_len(&ctx.heap, head) {
                    total += len as u128;
                } else {
                    return BifRet::err(BifErr::BadArg);
                }
            }

            if tail.is_nil() {
                break;
            } else if is_cons_word(tail) {
                cur = tail;
            } else if let Some(len) = aligned_binary_byte_len(&ctx.heap, tail) {
                total += len as u128;
                break;
            } else {
                return BifRet::err(BifErr::BadArg);
            }
        }
        next_cur = pop_traversal_stack(&inline_stack, &mut inline_len, &mut spill);
    }

    match i64::try_from(total).ok().and_then(RawWord::try_from_i64) {
        Some(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        None => BifRet::err(BifErr::SystemLimit),
    }
}

// ============================================================================
// `lists:*` (`append/2`, `flatten/1`, `seq/2,3`)
// ============================================================================

/// `lists:append/2` (`A ++ B`) — validates `A` is a proper list; `B` may be any term.
pub fn bif_lists_append<'call>(
    ctx: &mut BifCtx<'call>,
    list_a: BifVal<'call>,
    term_b: BifVal<'call>,
) -> BifRet<'call> {
    let a_raw = list_a.raw();
    let b_raw = term_b.raw();
    if a_raw.is_nil() {
        return BifRet::ok(term_b);
    }

    if (b_raw.0 & TAG_MASK) != TAG_OVERFLOW
        && let Some((read, young_free, top)) = ctx.split_young_for_write()
    {
        let mut cur = a_raw;
        let mut count = 0usize;
        let mut valid_young = true;
        while cur.tag() == TAG_CONS {
            let Some(pair) = read.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                valid_young = false;
                break;
            };
            let Some(dst_slot) = young_free.get_mut(count * 2..count * 2 + 2) else {
                valid_young = false;
                break;
            };
            dst_slot[0] = pair[0];
            let next_cur = pair[1];
            dst_slot[1] = if next_cur.is_nil() {
                b_raw
            } else {
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (count + 1) * 2)
            };
            count += 1;
            cur = next_cur;
        }
        if valid_young && cur.is_nil() {
            ctx.advance_young_top(top + count * 2);
            return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                TAG_CONS,
                SPACE_YOUNG,
                top,
            )));
        }
        if valid_young && !cur.is_nil() && !is_cons_word(cur) {
            return BifRet::err(BifErr::BadArg);
        }
    }

    cold_path();
    let mut elems = Vec::new();
    let mut cur = a_raw;
    while is_cons_word(cur) {
        let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return BifRet::err(BifErr::BadArg);
        };
        elems.push(pair[0]);
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }
    let out = build_word_list_raw(&mut ctx.heap, &elems, b_raw);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

/// `lists:flatten/1` — iterative tail-stepping traversal (`0` Rust call-stack recursion).
pub fn bif_lists_flatten<'call>(ctx: &mut BifCtx<'call>, list_val: BifVal<'call>) -> BifRet<'call> {
    let root = list_val.raw();
    if root.is_nil() {
        return BifRet::ok(BifVal::nil());
    }
    if !is_cons_word(root) {
        return BifRet::err(BifErr::BadArg);
    }

    let mut flat = Vec::new();
    let mut inline_stack = [RawWord::nil(); INLINE_TRAVERSAL_STACK];
    let mut inline_len = 0usize;
    let mut spill: Option<Vec<RawWord>> = None;
    let mut next_cur = Some(root);

    while let Some(mut cur) = next_cur {
        while is_cons_word(cur) {
            let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let head = pair[0];
            let tail = pair[1];
            if is_cons_word(head) {
                if !tail.is_nil() {
                    if !is_cons_word(tail) {
                        return BifRet::err(BifErr::BadArg);
                    }
                    if spill.is_none()
                        && let Some(slot) = inline_stack.get_mut(inline_len)
                    {
                        *slot = tail;
                        inline_len += 1;
                    } else {
                        push_spill_stack(&inline_stack, &mut spill, tail);
                    }
                }
                cur = head;
                continue;
            }
            if !head.is_nil() {
                flat.push(head);
            }
            if tail.is_nil() {
                cur = RawWord::nil();
                break;
            }
            if !is_cons_word(tail) {
                return BifRet::err(BifErr::BadArg);
            }
            cur = tail;
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
        next_cur = pop_traversal_stack(&inline_stack, &mut inline_len, &mut spill);
    }

    let out = build_word_list_raw(&mut ctx.heap, &flat, RawWord::nil());
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

// ============================================================================
// `maps:*` & `erts_internal:map_next/3`
// ============================================================================

/// `maps:keys/1`
pub fn bif_maps_keys<'call>(ctx: &mut BifCtx<'call>, map_val: BifVal<'call>) -> BifRet<'call> {
    let map = map_val.raw();
    if !ctx.heap.has_overflow()
        && let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(tail) = read.object_tail(map, TAG_BOXED)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_FLATMAP
    {
        let arity = RawWord::header_payload(hdr.0);
        if arity == 0 {
            return BifRet::ok(BifVal::nil());
        }
        if let Some(&kt_word) = tail.get(1)
            && let Some(kt_tail) = read.object_tail(kt_word, TAG_TUPLE)
            && let Some(&kt_hdr) = kt_tail.first()
            && (kt_hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
            && RawWord::header_payload(kt_hdr.0) == arity
            && let Some(keys) = kt_tail.get(1..1 + arity)
            && let Some(need) = arity.checked_mul(2)
            && let Some(dst) = young_free.get_mut(..need)
        {
            for (i, (cell, &k)) in dst
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(keys.iter())
                .enumerate()
            {
                cell[0] = k;
                cell[1] = if i + 1 < arity {
                    RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                } else {
                    RawWord::nil()
                };
            }
            ctx.advance_young_top(top + need);
            return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                TAG_CONS,
                SPACE_YOUNG,
                top,
            )));
        }
    }
    let Ok(pairs) = collect_map_pairs_in_heap(&ctx.heap, map) else {
        return BifRet::err(BifErr::BadMap);
    };
    let mut acc = RawWord::nil();
    for &(k, _) in pairs.iter().rev() {
        acc = ctx.heap.alloc_cons(k, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

/// `maps:values/1`
pub fn bif_maps_values<'call>(ctx: &mut BifCtx<'call>, map_val: BifVal<'call>) -> BifRet<'call> {
    let map = map_val.raw();
    if !ctx.heap.has_overflow()
        && let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(tail) = read.object_tail(map, TAG_BOXED)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_FLATMAP
    {
        let arity = RawWord::header_payload(hdr.0);
        if arity == 0 {
            return BifRet::ok(BifVal::nil());
        }
        if let Some(vals) = tail.get(2..2 + arity)
            && let Some(need) = arity.checked_mul(2)
            && let Some(dst) = young_free.get_mut(..need)
        {
            for (i, (cell, &v)) in dst
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(vals.iter())
                .enumerate()
            {
                cell[0] = v;
                cell[1] = if i + 1 < arity {
                    RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                } else {
                    RawWord::nil()
                };
            }
            ctx.advance_young_top(top + need);
            return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
                TAG_CONS,
                SPACE_YOUNG,
                top,
            )));
        }
    }
    let Ok(pairs) = collect_map_pairs_in_heap(&ctx.heap, map) else {
        return BifRet::err(BifErr::BadMap);
    };
    let mut acc = RawWord::nil();
    for &(_, v) in pairs.iter().rev() {
        acc = ctx.heap.alloc_cons(v, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

/// `maps:to_list/1`
pub fn bif_maps_to_list<'call>(ctx: &mut BifCtx<'call>, map_val: BifVal<'call>) -> BifRet<'call> {
    let Ok(pairs) = collect_map_pairs_in_heap(&ctx.heap, map_val.raw()) else {
        return BifRet::err(BifErr::BadMap);
    };
    let mut acc = RawWord::nil();
    for &(k, v) in pairs.iter().rev() {
        let tup = ctx.heap.alloc_tuple2(k, v);
        acc = ctx.heap.alloc_cons(tup, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

/// `maps:from_list/1` — deduplicates (`last wins`) via exact `=:=` key equality (`+0.0 =/= -0.0`,
/// `1 =/= 1.0`, full `TAG_OVERFLOW` & `SubBin` bitstring support) and creates `FlatMap` (`<= 32`,
/// sorted in OTP `map_key_compare` order) or `HAMT` (`> 32`).
pub fn bif_maps_from_list<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: Option<&AtomTable>,
    list_val: BifVal<'call>,
) -> BifRet<'call> {
    let mut raw_pairs: Vec<(RawWord, RawWord)> = Vec::new();
    let mut cur = list_val.raw();
    while is_cons_word(cur) {
        let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return BifRet::err(BifErr::BadArg);
        };
        let kv_tup = pair[0];
        let Some(tup_tail) = ctx.heap.object_tail(kv_tup, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(&hdr) = tup_tail.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr.0) != 2 {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(kv) = tup_tail.get(1..3) else {
            return BifRet::err(BifErr::BadArg);
        };
        raw_pairs.push((kv[0], kv[1]));
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }

    if raw_pairs.is_empty() {
        return BifRet::from_heap_result(alloc_flatmap_pairs_raw(&mut ctx.heap, &[]));
    }

    let mut unique: Vec<(RawWord, RawWord)> = Vec::with_capacity(raw_pairs.len());
    if raw_pairs.len() > MAX_FLATMAP_ARITY {
        // A stable sort brings equal keys together in list order; the last one wins.
        raw_pairs.sort_by(|(ka, _), (kb, _)| heap_flatmap_key_cmp(&ctx.heap, atoms, *ka, *kb));
        for (k, v) in raw_pairs {
            match unique.last_mut() {
                Some(last) if heap_term_eq_exact(&ctx.heap, last.0, k) => last.1 = v,
                _ => unique.push((k, v)),
            }
        }
    } else {
        for (k, v) in raw_pairs {
            let existing = if is_immediate_word(k) {
                unique.iter().position(|(uk, _)| *uk == k)
            } else {
                unique
                    .iter()
                    .position(|(uk, _)| heap_term_eq_exact(&ctx.heap, *uk, k))
            };
            if let Some(pos) = existing {
                if let Some(slot) = unique.get_mut(pos) {
                    slot.1 = v;
                }
            } else {
                unique.push((k, v));
            }
        }
    }

    if unique.len() <= MAX_FLATMAP_ARITY {
        let all_imm = unique.iter().all(|(k, _)| is_immediate_word(*k));
        if all_imm {
            return BifRet::from_heap_result(alloc_flatmap_pairs_raw(&mut ctx.heap, &unique));
        }
        unique.sort_by(|(ka, _), (kb, _)| heap_flatmap_key_cmp(&ctx.heap, atoms, *ka, *kb));
        let keys: Vec<RawWord> = unique.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = unique.iter().map(|(_, v)| *v).collect();
        let flags = compute_flatmap_flags(&keys);
        let kt_word = alloc_flatmap_keys(&mut ctx.heap, &keys);
        return BifRet::from_heap_result(alloc_flatmap_with_descriptor_raw(
            &mut ctx.heap,
            flags,
            kt_word,
            &vals,
        ));
    }

    let mut hamt = alloc_empty_hamt_raw(&mut ctx.heap);
    for (k, v) in unique {
        match hamt_insert_raw(&mut ctx.heap, hamt, k, v) {
            Ok(next) => hamt = next,
            Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        }
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(hamt))
}

/// `erts_internal:map_next/3` — supports BOTH `iterator` cursor mode (`{K, V, Rest}` / `none` /
/// `[NextPos | Map]`) AND list-accumulator `Acc` mode (`[]` / `[...]` -> `[{K, V}, ... | Acc]` /
/// `[NextPos, Map, {K, V}, ... | Acc]`, raising `badarg` on invalid map/pos/action per OTP 29).
pub fn bif_erts_internal_map_next<'call>(
    ctx: &mut BifCtx<'call>,
    pos_val: BifVal<'call>,
    map_val: BifVal<'call>,
    action_val: BifVal<'call>,
    iterator_atom_id: u32,
    none_atom_id: u32,
) -> BifRet<'call> {
    let action_raw = action_val.raw();
    let is_iter_mode = action_val.as_atom() == Some(iterator_atom_id);
    let is_list_mode = !is_iter_mode && (action_raw.is_nil() || is_cons_word(action_raw));
    if !is_iter_mode && !is_list_mode {
        return BifRet::err(BifErr::BadArg);
    }

    let map = map_val.raw();
    let is_trie = crate::yielding_maps::is_hamt(&ctx.heap, map);
    let ordered = is_iter_mode && (pos_val.raw().is_nil() || is_cons_word(pos_val.raw()));
    if is_trie && !ordered {
        return trie_map_next(
            ctx,
            pos_val.raw(),
            map,
            is_iter_mode,
            action_raw,
            none_atom_id,
        );
    }
    // A trie is read by key below, never collected whole.
    let pairs = if is_trie {
        Vec::new()
    } else {
        match collect_map_pairs_in_heap(&ctx.heap, map) {
            Ok(pairs) => pairs,
            Err(_) => return BifRet::err(BifErr::BadArg),
        }
    };

    if ordered {
        let mut cur = pos_val.raw();
        let mut chunk_pairs: Vec<(RawWord, RawWord)> = Vec::with_capacity(MAP_NEXT_CHUNK_SIZE);
        while is_cons_word(cur) && chunk_pairs.len() < MAP_NEXT_CHUNK_SIZE {
            let Some(cell) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let key = cell[0];
            cur = cell[1];
            // OTP raises `badarg` for an ordered iterator key the map lacks.
            let found = if is_trie {
                dreamvm_core_heap::hamt::hamt_get_in_heap(&ctx.heap, map, key).ok()
            } else {
                pairs
                    .iter()
                    .find(|&&(k, _)| heap_term_eq_exact(&ctx.heap, k, key))
                    .map(|&(_, v)| v)
            };
            let Some(v) = found else {
                return BifRet::err(BifErr::BadArg);
            };
            chunk_pairs.push((key, v));
        }
        // Validate remaining tail if exhausted before hitting chunk limit
        if !cur.is_nil() && !is_cons_word(cur) {
            return BifRet::err(BifErr::BadArg);
        }
        if chunk_pairs.is_empty() {
            return BifRet::ok(BifVal::atom(none_atom_id));
        }
        let mut acc = if cur.is_nil() {
            RawWord::atom(none_atom_id)
        } else {
            ctx.heap.alloc_cons(cur, map)
        };
        for &(k, v) in chunk_pairs.iter().rev() {
            acc = ctx.heap.alloc_tuple(&[k, v, acc]);
        }
        return BifRet::ok(BifVal::from_raw_unchecked_call(acc));
    }

    let Some(pos_i64) = pos_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos_i64 < 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let len = pairs.len();
    if pos_i64 as usize > len {
        return BifRet::err(BifErr::BadArg);
    }
    // OTP returns a whole flatmap at once, whatever valid position it is given.
    let pos = if is_map_word(&ctx.heap, map)
        && ctx
            .heap
            .object_tail(map, TAG_BOXED)
            .and_then(|t| t.first())
            .is_some_and(|h| h.0 & HDR_SUBTAG_MASK == HDR_FLATMAP)
    {
        0
    } else {
        pos_i64 as usize
    };

    if is_list_mode {
        if pos == len {
            return BifRet::ok(action_val);
        }
        // OTP walks the map backward in list mode, so prepending each pair builds the
        // list in iteration order; `pos` counts the pairs already taken from the end.
        let end = (pos + MAP_NEXT_CHUNK_SIZE).min(len);
        let mut acc = action_raw;
        if let Some(chunk) = pairs.get(len - end..len - pos) {
            for &(k, v) in chunk.iter().rev() {
                let tup = ctx.heap.alloc_tuple2(k, v);
                acc = ctx.heap.alloc_cons(tup, acc);
            }
        }
        if end < len {
            acc = ctx.heap.alloc_cons(map, acc);
            acc = ctx.heap.alloc_cons(RawWord::small(end as i64), acc);
        }
        return BifRet::ok(BifVal::from_raw_unchecked_call(acc));
    }

    if pos == len {
        return BifRet::ok(BifVal::atom(none_atom_id));
    }

    let end = (pos + MAP_NEXT_CHUNK_SIZE).min(len);
    let mut acc = if end == len {
        RawWord::atom(none_atom_id)
    } else {
        ctx.heap.alloc_cons(RawWord::small(end as i64), map)
    };
    if let Some(chunk) = pairs.get(pos..end) {
        for &(k, v) in chunk.iter().rev() {
            acc = ctx.heap.alloc_tuple(&[k, v, acc]);
        }
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

/// `erts_internal:map_next/3` over a hash trie, from OTP's integer path
/// (`erts_internal_map_next_3`): each level's slot in 4 bits, lowest level
/// first, counted from the end of each node in list mode, which walks the
/// trie backward so that prepending builds the list in iteration order.
fn trie_map_next<'call>(
    ctx: &mut BifCtx<'call>,
    pos: RawWord,
    map: RawWord,
    is_iter_mode: bool,
    acc_in: RawWord,
    none_atom_id: u32,
) -> BifRet<'call> {
    use dreamvm_core_heap::hamt::HamtWalk;
    let Some(path) = otp_map_path(&ctx.heap, pos) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(mut walk) = HamtWalk::at_otp_path(&ctx.heap, map, path, !is_iter_mode) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut pairs = Vec::with_capacity(MAP_NEXT_CHUNK_SIZE);
    if walk
        .next_leaves(&ctx.heap, map, MAP_NEXT_CHUNK_SIZE, |k, v| {
            pairs.push((k, v))
        })
        .and_then(|_| walk.settle(&ctx.heap, map))
        .is_err()
    {
        return BifRet::err(BifErr::BadMap);
    }
    let next = if walk.is_done() {
        None
    } else {
        let Some(path) = walk.otp_path() else {
            return BifRet::err(BifErr::SystemLimit);
        };
        Some(dreamvm_core_heap::bigint::from_u128(&mut ctx.heap, path))
    };
    if is_iter_mode {
        let mut acc = match next {
            Some(path) => ctx.heap.alloc_cons(path, map),
            None => RawWord::atom(none_atom_id),
        };
        for &(k, v) in pairs.iter().rev() {
            acc = ctx.heap.alloc_tuple(&[k, v, acc]);
        }
        return BifRet::ok(BifVal::from_raw_unchecked_call(acc));
    }
    let mut acc = acc_in;
    for &(k, v) in &pairs {
        let tup = ctx.heap.alloc_tuple2(k, v);
        acc = ctx.heap.alloc_cons(tup, acc);
    }
    if let Some(path) = next {
        acc = ctx.heap.alloc_cons(map, acc);
        acc = ctx.heap.alloc_cons(path, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

/// The non-negative integer `pos` as a `map_next` path; a trie is never so
/// deep that its path needs more than the low 128 bits.
fn otp_map_path(heap: &HeapMut<'_>, pos: RawWord) -> Option<u128> {
    if let Some(small) = pos.as_small() {
        return u128::try_from(small).ok();
    }
    let tail = heap.object_tail(pos, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT || RawWord::big_int_is_negative(hdr) {
        return None;
    }
    let limbs = tail.get(1..1 + RawWord::header_payload(hdr))?;
    let low = u128::from(limbs.first()?.0);
    let high = limbs.get(1).map_or(0, |w| u128::from(w.0));
    Some(low | (high << 64))
}

// ============================================================================
// `CoreBifEnv` Registry Adapters (Panic-Free Slice Destructuring)
// ============================================================================

fn cbif_erlang_integer_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_integer_to_binary_10(env.ctx, a0)
}

fn cbif_erlang_integer_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_integer_to_binary(env.ctx, a0, a1)
}

fn cbif_erlang_binary_to_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_binary_to_integer(env.ctx, a0)
}

fn cbif_erlang_binary_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_binary_to_integer_base(env.ctx, a0, a1)
}

fn cbif_erlang_integer_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_integer_to_list_10(env.ctx, a0)
}

fn cbif_erlang_integer_to_list_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_integer_to_list(env.ctx, a0, a1)
}

fn cbif_erlang_list_to_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_list_to_integer(env.ctx, a0)
}

fn cbif_erlang_list_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_list_to_integer_base(env.ctx, a0, a1)
}

fn cbif_erlang_tuple_to_list<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_tuple_to_list(env.ctx, a0)
}

fn cbif_erlang_list_to_tuple<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_list_to_tuple(env.ctx, a0)
}

fn cbif_erlang_binary_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let len = binary_len(env, a0.raw());
    if let Some(len) = len {
        match crate::yielding_lists::binary_to_list_inline_reductions(len) {
            Some(r) => crate::registry::charge_reductions(1 + r),
            None => return crate::yielding_lists::binary_to_list_in_slices(a0.raw(), 0, len),
        }
    }
    bif_binary_to_list(env.ctx, a0)
}

/// The byte size of the binary `w`, if it is a whole-byte binary.
fn binary_len(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<usize> {
    let read = env.turn_read();
    dreamvm_core_heap::binary::read_binary(&read, read.brand(w)).map(|v| v.as_slice().len())
}

fn cbif_erlang_binary_to_list_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, a2, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if let (Some(len), Some(start), Some(stop)) =
        (binary_len(env, a0.raw()), a1.as_small(), a2.as_small())
        && start >= 1
        && stop >= start
        && (stop as usize) <= len
    {
        let (lo, hi) = (start as usize - 1, stop as usize);
        match crate::yielding_lists::binary_to_list_inline_reductions(hi - lo) {
            Some(r) => crate::registry::charge_reductions(1 + r),
            None => return crate::yielding_lists::binary_to_list_in_slices(a0.raw(), lo, hi),
        }
    }
    bif_binary_to_list_range(env.ctx, a0, a1, a2)
}

fn cbif_erlang_iolist_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_iolist_size(env.ctx, a0)
}

fn cbif_lists_append_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_lists_append(env.ctx, a0, a1)
}

fn cbif_lists_flatten_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    bif_lists_flatten(env.ctx, a0)
}

fn cbif_maps_keys_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if crate::yielding_maps::is_hamt(&env.ctx.heap, a0.raw()) {
        return crate::yielding_maps::MapList::start(a0.raw(), false);
    }
    let ret = bif_maps_keys(env.ctx, a0);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = a0.raw();
    }
    ret
}

fn cbif_maps_values_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if crate::yielding_maps::is_hamt(&env.ctx.heap, a0.raw()) {
        return crate::yielding_maps::MapList::start(a0.raw(), true);
    }
    let ret = bif_maps_values(env.ctx, a0);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = a0.raw();
    }
    ret
}

fn cbif_maps_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if !is_map_word(&env.ctx.heap, a0.raw()) {
        return maps_iterator_to_list(env, a0);
    }
    let ret = bif_maps_to_list(env.ctx, a0);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = a0.raw();
    }
    ret
}

/// `maps:to_list(Iterator)` (`maps.erl`): the pairs `maps:next/1` yields until `none`.
/// Any argument that is not a valid iterator raises `{badmap, Iterator}`.
fn maps_iterator_to_list<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    iter_val: BifVal<'call>,
) -> BifRet<'call> {
    let iterator_atom = env.atoms.intern("iterator");
    let none_atom = env.atoms.intern("none");
    let mut pairs = Vec::new();
    let mut iter = iter_val.raw();
    loop {
        if iter.as_atom() == Some(none_atom) {
            break;
        }
        if let Some(&[hdr, k, v, next]) = env
            .ctx
            .heap
            .object_tail(iter, TAG_TUPLE)
            .and_then(|t| t.get(..4))
            && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
            && RawWord::header_payload(hdr.0) == 3
        {
            // `{Key, Value, NextIterator}`
            pairs.push((k, v));
            iter = next;
            continue;
        }
        // `[Path | Map]`: one `erts_internal:map_next/3` step.
        let Some(&[path, map]) = env
            .ctx
            .heap
            .object_tail(iter, TAG_CONS)
            .and_then(|c| c.get(..2))
        else {
            env.bad_culprit = iter_val.raw();
            return BifRet::err(BifErr::BadMap);
        };
        let path_ok = path.as_small().is_some() || path.is_nil() || is_cons_word(path);
        if !path_ok || !is_map_word(&env.ctx.heap, map) {
            env.bad_culprit = iter_val.raw();
            return BifRet::err(BifErr::BadMap);
        }
        let step = bif_erts_internal_map_next(
            env.ctx,
            BifVal::from_raw_unchecked_call(path),
            BifVal::from_raw_unchecked_call(map),
            BifVal::atom(iterator_atom),
            iterator_atom,
            none_atom,
        );
        match step.into_result() {
            Ok(next) => iter = next.raw(),
            Err(_) => {
                env.bad_culprit = iter_val.raw();
                return BifRet::err(BifErr::BadMap);
            }
        }
    }
    let mut acc = RawWord::nil();
    for &(k, v) in pairs.iter().rev() {
        let tup = env.ctx.heap.alloc_tuple2(k, v);
        acc = env.ctx.heap.alloc_cons(tup, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

fn is_map_word(heap: &HeapMut<'_>, w: RawWord) -> bool {
    heap.object_tail(w, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

fn cbif_maps_from_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if crate::yielding_maps::list_builds_in_slices(&env.ctx.heap, a0.raw()) {
        return crate::yielding_maps::FromList::start(a0.raw());
    }
    bif_maps_from_list(env.ctx, Some(env.atoms), a0)
}

fn cbif_erts_internal_map_next_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, a1, a2, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let iterator_atom = env.atoms.intern("iterator");
    let none_atom = env.atoms.intern("none");
    bif_erts_internal_map_next(env.ctx, a0, a1, a2, iterator_atom, none_atom)
}

/// `erts_internal:term_type/1` (`erl_map.c`): the name of a term's OTP storage class, as
/// `erts_debug:size/1` and `erts_debug:df` read it. A bitstring of at most
/// `ERL_ONHEAP_BITS_LIMIT` bits is a `heap_binary`, as OTP stores every such bitstring on
/// the heap; a larger one is a `sub_binary` over its off-heap reference. A collision node is
/// a `hashmap_node` here: OTP stores it as a tuple, but DREAM's is a trie node, and either
/// way `erts_debug:size/1` counts a header and its leaves.
fn cbif_erts_internal_term_type_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(name) = otp_term_type(&env.ctx.heap, a0.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::atom(env.atoms.intern(name)))
}

fn otp_term_type(heap: &HeapMut<'_>, w: RawWord) -> Option<&'static str> {
    if w.as_small().is_some() {
        return Some("fixnum");
    }
    if w.is_atom() {
        return Some("atom");
    }
    if w.is_nil() {
        return Some("nil");
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return Some("tuple");
    }
    match w.0 & TAG_MASK {
        TAG_CONS => return Some("list"),
        TAG_TUPLE => return Some("tuple"),
        _ => {}
    }
    if w.0 & IMM_BYTE_MASK == IMM_PID_TAG {
        return Some("pid");
    }
    if w.0 & IMM_BYTE_MASK == IMM_PORT_TAG {
        return Some("port");
    }
    let tail = heap.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let name = match hdr & HDR_SUBTAG_MASK {
        HDR_TUPLE => "tuple",
        HDR_FLATMAP => "flatmap",
        HDR_HAMT_NODE if RawWord::is_hamt_head(hdr) => "hashmap",
        HDR_HAMT_NODE => "hashmap_node",
        HDR_BIG_INT => "bignum",
        HDR_FLOAT => "hfloat",
        HDR_LOCAL_REF | dreamvm_core_word::HDR_COLD_HANDLE => "reference",
        HDR_CLOSURE => {
            if HeaderWord(hdr).flags() & dreamvm_core_word::CLOSURE_FLAG_EXT_FUN != 0 {
                "export"
            } else {
                "fun"
            }
        }
        dreamvm_core_word::HDR_EXTERNAL_ID => match HeaderWord(hdr).flags() & 0b11 {
            dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID => "external_pid",
            dreamvm_core_word::erly_bridge::EXT_ID_KIND_PORT => "external_port",
            _ => "external_reference",
        },
        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
            let bits = match hdr & HDR_SUBTAG_MASK {
                HDR_SUB_BIN => {
                    let bytes = tail.get(3)?.0;
                    let (rem, _) = RawWord::sub_bin_rem_bits(hdr);
                    bytes * 8 + u64::from(rem)
                }
                _ => RawWord::header_payload(hdr) as u64 * 8,
            };
            if bits <= 8 * ON_HEAP_BIN_LIMIT as u64 {
                "heap_binary"
            } else {
                "sub_binary"
            }
        }
        _ => return None,
    };
    Some(name)
}

/// `erts_internal:map_to_tuple_keys/1` (`erl_map.c`): a flatmap's own keys tuple, as on
/// OTP. Map versions that share a key set share this tuple, so `erts_debug:same/2` can
/// observe it. A large (hash) map has no keys tuple and raises `badarg`.
fn cbif_erts_internal_map_to_tuple_keys_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let tail = env.ctx.heap.object_tail(a0.raw(), TAG_BOXED);
    match tail.and_then(|t| Some((t.first()?.0, t.get(1).copied()))) {
        Some((hdr, Some(keys))) if hdr & HDR_SUBTAG_MASK == HDR_FLATMAP => {
            BifRet::ok(BifVal::from_raw_unchecked_call(keys))
        }
        Some((hdr, _)) if hdr & HDR_SUBTAG_MASK == HDR_HAMT_NODE => BifRet::err(BifErr::BadArg),
        _ => {
            env.bad_culprit = a0.raw();
            BifRet::err(BifErr::BadMap)
        }
    }
}

/// `erts_internal:map_hashmap_children/1` (`erl_map.c`): a trie node's children, last slot
/// first, for `erts_debug:size/1`. The inner nodes it returns must not escape into maps.
fn cbif_erts_internal_map_hashmap_children_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[a0, ..] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let children = {
        let Some(tail) = env.ctx.heap.object_tail(a0.raw(), TAG_BOXED) else {
            env.bad_culprit = a0.raw();
            return BifRet::err(BifErr::BadMap);
        };
        let hdr = tail.first().map_or(0, |w| w.0);
        match hdr & HDR_SUBTAG_MASK {
            HDR_FLATMAP => return BifRet::err(BifErr::BadArg),
            HDR_HAMT_NODE => {
                let range = RawWord::hamt_children_offset(hdr)..RawWord::hamt_node_words(hdr);
                let Some(children) = tail.get(range) else {
                    return BifRet::err(BifErr::BadArg);
                };
                children.to_vec()
            }
            _ => {
                env.bad_culprit = a0.raw();
                return BifRet::err(BifErr::BadMap);
            }
        }
    };
    let mut acc = RawWord::nil();
    for child in children {
        acc = env.ctx.heap.alloc_cons(child, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

// ============================================================================
// Internal Heap Inspection, Zero-Copy Binary Views, & Iterative Key Comparison
// ============================================================================

enum BinBytes<'a> {
    Borrowed(&'a [u8]),
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: u8,
    },
    Owned(Vec<u8>),
}

impl<'a> BinBytes<'a> {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Inline { buf, len } => buf.get(..(*len as usize)).unwrap_or(&[]),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn read_aligned_bin_in_heap<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<BinBytes<'a>> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let (orig_tail, byte_off, byte_len) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (tail, 0usize, RawWord::header_payload(hdr)),
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 {
                return None;
            }
            let orig = sub[1];
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let orig_tail = heap.object_tail(orig, TAG_BOXED)?;
            if bit_off_rem != 0 {
                let bit_off = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
                return extract_unaligned_byte_subbin(orig_tail, heap, bit_off, byte_len);
            }
            (orig_tail, byte_off, byte_len)
        }
        _ => return None,
    };
    extract_aligned_from_root(orig_tail, heap, byte_off, byte_len)
}

fn extract_aligned_from_root<'a>(
    orig_tail: &'a [RawWord],
    heap: &'a HeapMut<'_>,
    byte_off: usize,
    byte_len: usize,
) -> Option<BinBytes<'a>> {
    let hdr = orig_tail.first()?.0;
    let end = byte_off.checked_add(byte_len)?;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            if end > total {
                return None;
            }
            let bin_id = orig_tail.get(1)?.0 as u32;
            let slice = heap.bins.get_slice(bin_id, total)?;
            let sub = slice.get(byte_off..end)?;
            Some(BinBytes::Borrowed(sub))
        }
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(hdr);
            if end > total {
                return None;
            }
            let data_words = total.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            if byte_len <= ON_HEAP_BIN_LIMIT {
                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                if let Some(dst_sub) = buf.get_mut(..byte_len) {
                    for (i, dst) in dst_sub.iter_mut().enumerate() {
                        let abs = byte_off + i;
                        let w = words.get(abs >> 3).map_or(0, |rw| rw.0);
                        *dst = ((w >> ((abs & 7) * 8)) & 0xFF) as u8;
                    }
                }
                Some(BinBytes::Inline {
                    buf,
                    len: byte_len as u8,
                })
            } else {
                let mut out = Vec::with_capacity(byte_len);
                for abs in byte_off..end {
                    let w = words.get(abs >> 3).map_or(0, |rw| rw.0);
                    out.push(((w >> ((abs & 7) * 8)) & 0xFF) as u8);
                }
                Some(BinBytes::Owned(out))
            }
        }
        _ => None,
    }
}

fn extract_unaligned_byte_subbin<'a>(
    orig_tail: &'a [RawWord],
    heap: &'a HeapMut<'_>,
    bit_off: usize,
    byte_len: usize,
) -> Option<BinBytes<'a>> {
    let hdr = orig_tail.first()?.0;
    let total_bits = RawWord::header_payload(hdr).checked_mul(8)?;
    let need_bits = byte_len.checked_mul(8)?;
    if bit_off.checked_add(need_bits)? > total_bits {
        return None;
    }
    let shift = bit_off & 7;
    let start_byte = bit_off >> 3;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            let bin_id = orig_tail.get(1)?.0 as u32;
            let slice = heap.bins.get_slice(bin_id, total)?;
            let win = slice.get(start_byte..start_byte.checked_add(byte_len + 1)?)?;
            if byte_len <= ON_HEAP_BIN_LIMIT {
                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                for (dst, pair) in buf.iter_mut().zip(win.array_windows::<2>()) {
                    *dst = (pair[0] << shift) | (pair[1] >> (8 - shift));
                }
                Some(BinBytes::Inline {
                    buf,
                    len: byte_len as u8,
                })
            } else {
                let mut out = Vec::with_capacity(byte_len);
                for pair in win.array_windows::<2>() {
                    out.push((pair[0] << shift) | (pair[1] >> (8 - shift)));
                }
                Some(BinBytes::Owned(out))
            }
        }
        HDR_HEAP_BIN => {
            let data_words = RawWord::header_payload(hdr).div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            let read_byte = |idx: usize| -> u8 {
                let w = words.get(idx >> 3).map_or(0, |rw| rw.0);
                ((w >> ((idx & 7) * 8)) & 0xFF) as u8
            };
            if byte_len <= ON_HEAP_BIN_LIMIT {
                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                if let Some(dst_sub) = buf.get_mut(..byte_len) {
                    for (i, dst) in dst_sub.iter_mut().enumerate() {
                        let b0 = read_byte(start_byte + i);
                        let b1 = read_byte(start_byte + i + 1);
                        *dst = (b0 << shift) | (b1 >> (8 - shift));
                    }
                }
                Some(BinBytes::Inline {
                    buf,
                    len: byte_len as u8,
                })
            } else {
                let mut out = Vec::with_capacity(byte_len);
                for i in 0..byte_len {
                    let b0 = read_byte(start_byte + i);
                    let b1 = read_byte(start_byte + i + 1);
                    out.push((b0 << shift) | (b1 >> (8 - shift)));
                }
                Some(BinBytes::Owned(out))
            }
        }
        _ => None,
    }
}

fn validate_root_bin_len(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let byte_len = RawWord::header_payload(hdr);
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let _ = tail.get(1..1 + byte_len.div_ceil(8))?;
            Some(byte_len)
        }
        HDR_REFC_BIN => {
            let bin_id = tail.get(1)?.0 as u32;
            let _ = heap.bins.get_slice(bin_id, byte_len)?;
            Some(byte_len)
        }
        _ => None,
    }
}

fn aligned_binary_byte_len(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => validate_root_bin_len(heap, raw),
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 {
                return None;
            }
            let orig_bytes = validate_root_bin_len(heap, sub[1])?;
            let orig_bits = orig_bytes.checked_mul(8)?;
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let base_bit = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
            let sub_bits = byte_len.checked_mul(8)?;
            if base_bit.checked_add(sub_bits)? > orig_bits {
                return None;
            }
            Some(byte_len)
        }
        _ => None,
    }
}

#[inline(always)]
fn build_byte_list_raw(heap: &mut HeapMut<'_>, bytes: &[u8]) -> RawWord {
    if bytes.is_empty() {
        return RawWord::nil();
    }
    if let Some((_, young_free, top_ref)) = heap.split_young_for_write()
        && let Some(need) = bytes.len().checked_mul(2)
        && let Some(dst) = young_free.get_mut(..need)
    {
        let top = *top_ref;
        let n = bytes.len();
        for (i, (cell, &b)) in dst
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(bytes.iter())
            .enumerate()
        {
            cell[0] = RawWord::small(i64::from(b));
            cell[1] = if i + 1 < n {
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
            } else {
                RawWord::nil()
            };
        }
        *top_ref = top + need;
        return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
    }

    cold_path();
    let mut acc = RawWord::nil();
    for &b in bytes.iter().rev() {
        acc = heap.alloc_cons(RawWord::small(i64::from(b)), acc);
    }
    acc
}

fn build_word_list_raw(heap: &mut HeapMut<'_>, elems: &[RawWord], tail: RawWord) -> RawWord {
    if elems.is_empty() {
        return tail;
    }
    let any_overflow = (tail.0 & TAG_MASK) == TAG_OVERFLOW
        || elems.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    if !any_overflow
        && let Some((_, young_free, top_ref)) = heap.split_young_for_write()
        && let Some(need) = elems.len().checked_mul(2)
        && let Some(dst) = young_free.get_mut(..need)
    {
        let top = *top_ref;
        let n = elems.len();
        for (i, (cell, &e)) in dst
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(elems.iter())
            .enumerate()
        {
            cell[0] = e;
            cell[1] = if i + 1 < n {
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
            } else {
                tail
            };
        }
        *top_ref = top + need;
        return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
    }

    cold_path();
    let mut acc = tail;
    for &e in elems.iter().rev() {
        acc = heap.alloc_cons(e, acc);
    }
    acc
}

pub(crate) fn collect_map_pairs_in_heap(
    heap: &HeapMut<'_>,
    map: RawWord,
) -> Result<Vec<(RawWord, RawWord)>, BifErr> {
    // OTP's iteration order, shared with every other map reader.
    dreamvm_core_heap::etf_wire::collect_map_pairs_iter(heap, map).ok_or(BifErr::BadMap)
}

#[derive(Clone, Copy)]
struct BitstringCursor {
    root_bin: RawWord,
    base_bit_off: usize,
    total_bits: usize,
}

fn inspect_bitstring_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<BitstringCursor> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let bytes = validate_root_bin_len(heap, raw)?;
            Some(BitstringCursor {
                root_bin: raw,
                base_bit_off: 0,
                total_bits: bytes.checked_mul(8)?,
            })
        }
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig_bytes = validate_root_bin_len(heap, sub[1])?;
            let orig_bits = orig_bytes.checked_mul(8)?;
            let base_bit_off = (sub[2].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_off_rem as usize)?;
            let total_bits = (sub[3].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_len_rem as usize)?;
            if base_bit_off.checked_add(total_bits)? > orig_bits {
                return None;
            }
            Some(BitstringCursor {
                root_bin: sub[1],
                base_bit_off,
                total_bits,
            })
        }
        _ => None,
    }
}

fn read_root_bit_chunk(
    heap: &HeapMut<'_>,
    root_bin: RawWord,
    bit_off: usize,
    n_bits: usize,
) -> u64 {
    let Some(tail) = heap.object_tail(root_bin, TAG_BOXED) else {
        return 0;
    };
    let Some(&hdr_w) = tail.first() else {
        return 0;
    };
    let hdr = hdr_w.0;
    let total = RawWord::header_payload(hdr);
    let read_byte = |b_idx: usize| -> u8 {
        match hdr & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => tail
                .get(1)
                .and_then(|id| heap.bins.get_slice(id.0 as u32, total))
                .and_then(|s| s.get(b_idx))
                .copied()
                .unwrap_or(0),
            HDR_HEAP_BIN => {
                let w = tail.get(1 + (b_idx >> 3)).map_or(0, |rw| rw.0);
                ((w >> ((b_idx & 7) * 8)) & 0xFF) as u8
            }
            _ => 0,
        }
    };
    let mut acc = 0u64;
    let mut cur = bit_off;
    let mut rem = n_bits;
    while rem > 0 {
        let b_idx = cur >> 3;
        let b_off = cur & 7;
        let avail = 8 - b_off;
        let take = rem.min(avail);
        let byte = read_byte(b_idx);
        let shifted = (byte >> (avail - take)) & ((1u16 << take) - 1) as u8;
        acc = (acc.unbounded_shl(take as u32)) | u64::from(shifted);
        cur += take;
        rem -= take;
    }
    acc
}

fn cmp_bitstrings_in_heap(heap: &HeapMut<'_>, a: BitstringCursor, b: BitstringCursor) -> Ordering {
    let common = a.total_bits.min(b.total_bits);
    let mut pos = 0usize;
    while pos < common {
        let take = (common - pos).min(64);
        let wa = read_root_bit_chunk(heap, a.root_bin, a.base_bit_off + pos, take);
        let wb = read_root_bit_chunk(heap, b.root_bin, b.base_bit_off + pos, take);
        if wa != wb {
            return wa.cmp(&wb);
        }
        pos += take;
    }
    a.total_bits.cmp(&b.total_bits)
}

fn read_float_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<f64> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
        return None;
    }
    Some(f64::from_bits(pair[1].0))
}

#[derive(Clone, Copy)]
enum IntKeyView<'a> {
    Small(i64),
    Big { neg: bool, limbs: &'a [RawWord] },
}

fn as_int_key<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<IntKeyView<'a>> {
    if let Some(i) = raw.as_small() {
        return Some(IntKeyView::Small(i));
    }
    let (neg, limbs) = read_bigint_in_heap(heap, raw)?;
    Some(IntKeyView::Big { neg, limbs })
}

fn cmp_mag_slices(a: &[RawWord], b: &[RawWord]) -> Ordering {
    let mut na = a.len();
    while na > 0 && a.get(na - 1).is_some_and(|w| w.0 == 0) {
        na -= 1;
    }
    let mut nb = b.len();
    while nb > 0 && b.get(nb - 1).is_some_and(|w| w.0 == 0) {
        nb -= 1;
    }
    if na != nb {
        return na.cmp(&nb);
    }
    for i in (0..na).rev() {
        let wa = a.get(i).map_or(0, |w| w.0);
        let wb = b.get(i).map_or(0, |w| w.0);
        if wa != wb {
            return wa.cmp(&wb);
        }
    }
    Ordering::Equal
}

fn cmp_int_keys(a: IntKeyView<'_>, b: IntKeyView<'_>) -> Ordering {
    match (a, b) {
        (IntKeyView::Small(ia), IntKeyView::Small(ib)) => ia.cmp(&ib),
        (IntKeyView::Small(ia), IntKeyView::Big { neg, limbs }) => {
            let sa = [RawWord(ia.unsigned_abs())];
            let a_neg = ia < 0;
            if a_neg != neg {
                return if a_neg {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            let mc = cmp_mag_slices(if ia == 0 { &[] } else { &sa }, limbs);
            if a_neg { mc.reverse() } else { mc }
        }
        (IntKeyView::Big { neg, limbs }, IntKeyView::Small(ib)) => {
            cmp_int_keys(IntKeyView::Small(ib), IntKeyView::Big { neg, limbs }).reverse()
        }
        (IntKeyView::Big { neg: na, limbs: la }, IntKeyView::Big { neg: nb, limbs: lb }) => {
            if na != nb {
                return if na {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            let mc = cmp_mag_slices(la, lb);
            if na { mc.reverse() } else { mc }
        }
    }
}

/// Exact structural equality (`=:=`) over `&HeapMut<'_>` supporting `TAG_OVERFLOW`, `+0.0 =/= -0.0`,
/// `HDR_BIG_INT`, `SubBin` bitstrings, `Tuple`, `Cons`, `FlatMap`/`HAMT`, `Closure`, and `LocalRef`
/// with an explicit work-stack (`0` Rust call-stack recursion).
fn heap_term_eq_exact(heap: &HeapMut<'_>, a_root: RawWord, b_root: RawWord) -> bool {
    if a_root == b_root {
        return true;
    }
    let mut stack: Vec<(RawWord, RawWord)> = vec![(a_root, b_root)];
    while let Some((mut a, mut b)) = stack.pop() {
        while is_cons_word(a) && is_cons_word(b) {
            if a == b {
                break;
            }
            let (Some(pa), Some(pb)) = (
                heap.object_tail(a, TAG_CONS).and_then(|s| s.get(..2)),
                heap.object_tail(b, TAG_CONS).and_then(|s| s.get(..2)),
            ) else {
                return false;
            };
            if pa[0] != pb[0] {
                stack.push((pa[0], pb[0]));
            }
            a = pa[1];
            b = pb[1];
        }
        if a == b {
            continue;
        }
        if is_tuple_word(a) && is_tuple_word(b) {
            let (Some(ta), Some(tb)) = (
                heap.object_tail(a, TAG_TUPLE),
                heap.object_tail(b, TAG_TUPLE),
            ) else {
                return false;
            };
            let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                return false;
            };
            if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                return false;
            }
            let arity = RawWord::header_payload(ha.0);
            let (Some(ea), Some(eb)) = (ta.get(1..1 + arity), tb.get(1..1 + arity)) else {
                return false;
            };
            for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                if x != y {
                    stack.push((x, y));
                }
            }
            continue;
        }
        if let (Some(fa), Some(fb)) = (read_float_in_heap(heap, a), read_float_in_heap(heap, b)) {
            if fa.to_bits() != fb.to_bits() {
                return false;
            }
            continue;
        }
        if let (Some(ia), Some(ib)) = (as_int_key(heap, a), as_int_key(heap, b)) {
            if cmp_int_keys(ia, ib) != Ordering::Equal {
                return false;
            }
            continue;
        }
        if let (Some(ba), Some(bb)) = (
            inspect_bitstring_in_heap(heap, a),
            inspect_bitstring_in_heap(heap, b),
        ) {
            if a.total_bits_eq_check(&ba, &bb)
                && cmp_bitstrings_in_heap(heap, ba, bb) == Ordering::Equal
            {
                continue;
            }
            return false;
        }
        if is_boxed_word(a)
            && is_boxed_word(b)
            && let (Some(ta), Some(tb)) = (
                heap.object_tail(a, TAG_BOXED),
                heap.object_tail(b, TAG_BOXED),
            )
            && let (Some(&ha), Some(&hb)) = (ta.first(), tb.first())
        {
            let sa = ha.0 & HDR_SUBTAG_MASK;
            let sb = hb.0 & HDR_SUBTAG_MASK;
            if matches!(sa, HDR_FLATMAP | HDR_HAMT_NODE)
                && matches!(sb, HDR_FLATMAP | HDR_HAMT_NODE)
            {
                let (Ok(mut pa), Ok(mut pb)) = (
                    collect_map_pairs_in_heap(heap, a),
                    collect_map_pairs_in_heap(heap, b),
                ) else {
                    return false;
                };
                if pa.len() != pb.len() {
                    return false;
                }
                pa.sort_by(|(ka, _), (kb, _)| heap_map_key_cmp_inner(heap, None, *ka, *kb, false));
                pb.sort_by(|(ka, _), (kb, _)| heap_map_key_cmp_inner(heap, None, *ka, *kb, false));
                for ((ka_i, va_i), (kb_i, vb_i)) in pa.into_iter().zip(pb).rev() {
                    stack.push((va_i, vb_i));
                    stack.push((ka_i, kb_i));
                }
                continue;
            }
            if sa == sb && sa == HDR_LOCAL_REF {
                if ta.get(1) == tb.get(1) {
                    continue;
                }
                return false;
            }
            if sa == sb && sa == HDR_CLOSURE && ha == hb {
                let env_len = RawWord::header_payload(ha.0);
                if ta.get(1) == tb.get(1)
                    && let (Some(ea), Some(eb)) = (ta.get(2..2 + env_len), tb.get(2..2 + env_len))
                {
                    for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                        stack.push((x, y));
                    }
                    continue;
                }
                return false;
            }
        }
        return false;
    }
    true
}

trait BitLenEqExt {
    fn total_bits_eq_check(self, a: &BitstringCursor, b: &BitstringCursor) -> bool;
}

impl BitLenEqExt for RawWord {
    #[inline(always)]
    fn total_bits_eq_check(self, a: &BitstringCursor, b: &BitstringCursor) -> bool {
        a.total_bits == b.total_bits
    }
}

fn heap_key_rank(heap: &HeapMut<'_>, w: RawWord) -> u8 {
    if w.as_small().is_some() {
        return 0;
    }
    if w.0 == NIL_RAW {
        return 9;
    }
    if w.0 == EMPTY_TUPLE_RAW || is_tuple_word(w) {
        return 7;
    }
    if is_cons_word(w) {
        return 10;
    }
    match w.0 & IMM_BYTE_MASK {
        IMM_ATOM_TAG => return 2,
        IMM_PORT_TAG => return 5,
        IMM_PID_TAG => return 6,
        _ => {}
    }
    if let Some(tail) = heap.object_tail(w, TAG_BOXED)
        && let Some(&hdr) = tail.first()
    {
        return match hdr.0 & HDR_SUBTAG_MASK {
            HDR_BIG_INT => 0,
            HDR_FLOAT => 1,
            HDR_LOCAL_REF => 3,
            HDR_CLOSURE => 4,
            HDR_FLATMAP | HDR_HAMT_NODE => 8,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 11,
            _ => 12,
        };
    }
    12
}

/// OTP 29 `FlatMap` key ordering (`erl_map.c:map_key_compare` -> `erts_cmp_compound`):
/// - At `top_level = true`, atoms sort by `atom_idx` (`immediate_key_cmp`), matching both OTP 29
///   `maps:keys/1` and `flatmap.rs` `immediate_key_cmp` lookup!
/// - At `top_level = false` (nested inside compound keys `{a, 1}` vs `{z, 1}`), atoms sort by
///   UTF-8 codepoint string via `atoms` when provided, and numbers maintain `Integer < Float`
///   (`-0.0 < +0.0`), matching OTP 29 `erts_cmp_atoms` compound comparison!
fn heap_flatmap_key_cmp(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    match (a.as_atom(), b.as_atom()) {
        // OTP's flat-map key order (`erts_cmp_flatmap_keys`): atoms by atom index.
        (Some(ia), Some(ib)) => ia.cmp(&ib),
        _ => heap_map_key_cmp_inner(heap, atoms, a, b, true),
    }
}

#[derive(Clone, Copy)]
enum CmpFrame {
    Pair(RawWord, RawWord, bool),
}

fn heap_map_key_cmp_inner(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a_root: RawWord,
    b_root: RawWord,
    top_level_root: bool,
) -> Ordering {
    if a_root == b_root {
        return Ordering::Equal;
    }
    let mut stack: Vec<CmpFrame> = vec![CmpFrame::Pair(a_root, b_root, top_level_root)];
    while let Some(CmpFrame::Pair(mut a, mut b, mut top_level)) = stack.pop() {
        while is_cons_word(a) && is_cons_word(b) {
            if a == b {
                break;
            }
            let (Some(pa), Some(pb)) = (
                heap.object_tail(a, TAG_CONS).and_then(|s| s.get(..2)),
                heap.object_tail(b, TAG_CONS).and_then(|s| s.get(..2)),
            ) else {
                return a.0.cmp(&b.0);
            };
            stack.push(CmpFrame::Pair(pa[1], pb[1], false));
            a = pa[0];
            b = pb[0];
            top_level = false;
        }
        if a == b {
            continue;
        }
        let ra = heap_key_rank(heap, a);
        let rb = heap_key_rank(heap, b);
        if ra != rb {
            return ra.cmp(&rb);
        }
        match ra {
            0 => {
                if let (Some(ia), Some(ib)) = (as_int_key(heap, a), as_int_key(heap, b)) {
                    let c = cmp_int_keys(ia, ib);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
            }
            1 => {
                let fa = read_float_in_heap(heap, a).unwrap_or(0.0);
                let fb = read_float_in_heap(heap, b).unwrap_or(0.0);
                let c = fa.total_cmp(&fb);
                if c != Ordering::Equal {
                    return c;
                }
            }
            2 => {
                let ia = a.as_atom().unwrap_or(0);
                let ib = b.as_atom().unwrap_or(0);
                let c = if !top_level
                    && let Some(tbl) = atoms
                    && let (Some(sa), Some(sb)) = (tbl.resolve(ia), tbl.resolve(ib))
                {
                    sa.cmp(&sb)
                } else {
                    ia.cmp(&ib)
                };
                if c != Ordering::Equal {
                    return c;
                }
            }
            3 => {
                let va = heap
                    .object_tail(a, TAG_BOXED)
                    .and_then(|t| t.get(1))
                    .map_or(0, |w| w.0);
                let vb = heap
                    .object_tail(b, TAG_BOXED)
                    .and_then(|t| t.get(1))
                    .map_or(0, |w| w.0);
                let c = va.cmp(&vb);
                if c != Ordering::Equal {
                    return c;
                }
            }
            4..=6 => {
                let c = a.0.cmp(&b.0);
                if c != Ordering::Equal {
                    return c;
                }
            }
            7 => {
                if a.0 == EMPTY_TUPLE_RAW {
                    return Ordering::Less;
                }
                if b.0 == EMPTY_TUPLE_RAW {
                    return Ordering::Greater;
                }
                let (Some(ta), Some(tb)) = (
                    heap.object_tail(a, TAG_TUPLE),
                    heap.object_tail(b, TAG_TUPLE),
                ) else {
                    return a.0.cmp(&b.0);
                };
                let aa = ta.first().map_or(0, |h| RawWord::header_payload(h.0));
                let ab = tb.first().map_or(0, |h| RawWord::header_payload(h.0));
                if aa != ab {
                    return aa.cmp(&ab);
                }
                if let (Some(ea), Some(eb)) = (ta.get(1..1 + aa), tb.get(1..1 + ab)) {
                    for (&x, &y) in ea.iter().zip(eb.iter()).rev() {
                        if x != y {
                            stack.push(CmpFrame::Pair(x, y, false));
                        }
                    }
                }
            }
            8 => {
                let (Ok(mut pa), Ok(mut pb)) = (
                    collect_map_pairs_in_heap(heap, a),
                    collect_map_pairs_in_heap(heap, b),
                ) else {
                    return a.0.cmp(&b.0);
                };
                if pa.len() != pb.len() {
                    return pa.len().cmp(&pb.len());
                }
                pa.sort_by(|(ka, _), (kb, _)| heap_map_key_cmp_inner(heap, atoms, *ka, *kb, false));
                pb.sort_by(|(ka, _), (kb, _)| heap_map_key_cmp_inner(heap, atoms, *ka, *kb, false));
                for ((_, va_i), (_, vb_i)) in pa.iter().zip(pb.iter()).rev() {
                    if va_i != vb_i {
                        stack.push(CmpFrame::Pair(*va_i, *vb_i, false));
                    }
                }
                for ((ka_i, _), (kb_i, _)) in pa.iter().zip(pb.iter()).rev() {
                    if ka_i != kb_i {
                        stack.push(CmpFrame::Pair(*ka_i, *kb_i, false));
                    }
                }
            }
            9 => {}
            11 => {
                if let (Some(ba), Some(bb)) = (
                    inspect_bitstring_in_heap(heap, a),
                    inspect_bitstring_in_heap(heap, b),
                ) {
                    let c = cmp_bitstrings_in_heap(heap, ba, bb);
                    if c != Ordering::Equal {
                        return c;
                    }
                } else {
                    return a.0.cmp(&b.0);
                }
            }
            _ => {
                let c = a.0.cmp(&b.0);
                if c != Ordering::Equal {
                    return c;
                }
            }
        }
    }
    Ordering::Equal
}
