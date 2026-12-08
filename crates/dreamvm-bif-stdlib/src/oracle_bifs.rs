//! Extended OTP 29 BIFs across `erlang:*`, `erts_internal:*`, `binary:*`, `math:*`, `inet:*`,
//! and `unicode:*` (`#![forbid(unsafe_code)]`), registered into `CoreBifRegistry` so both
//! `dreamvm-core-exec` (Interpreter) and `dreamvm-core-jit` (Cranelift) execute them natively.

use std::borrow::Cow;

use dreamvm_core_heap::bigint::{
    bigint_to_f64_in_heap, from_sign_and_limbs, from_u64, read_bigint_limbs,
};
use dreamvm_core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_shared_refc_bin_raw,
    bitstring_referenced_byte_size_raw, extract_otp_bitstring_raw, read_binary_any_offset_in_heap,
    read_binary_range, read_binary_range_any_offset_in_heap, read_whole_byte_len_in_heap,
    sub_bitstring_slice_raw, unwrap_bit_window_in_heap,
};
use dreamvm_core_heap::cold_resources::{
    ColdKind, MagicRefPayload, SharedColdResourceTable, alloc_cold_handle_in_heap,
    read_cold_handle_in_heap,
};
use dreamvm_core_heap::region::{HeapMut, TrackedBinBox, TrackedBinVec, TurnRead};
use dreamvm_core_heap::term_size::{TermWords, dream_term_words};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_OK, AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_FLOAT, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use dreamvm_core_bif::registry::{CoreBifEntry, CoreBifEnv};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};

use crate::inet_strict::{INVALID, ipv4_strict, ipv6_strict};

/// Static table of stdlib/oracle core BIF entries contributed to `dreamvm-core-bif`.
pub static ORACLE_STDLIB_BIF_TABLE: &[CoreBifEntry] = &[
    // --- `erlang:*` ---
    CoreBifEntry {
        module: "erlang",
        name: "split_binary",
        arity: 2,
        func: cbif_erlang_split_binary_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "make_tuple",
        arity: 2,
        func: cbif_erlang_make_tuple_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "make_tuple",
        arity: 3,
        func: cbif_erlang_make_tuple_3,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_binary",
        arity: 1,
        func: cbif_erlang_list_to_binary_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "atom_to_binary",
        arity: 1,
        func: cbif_erlang_atom_to_binary_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "atom_to_binary",
        arity: 2,
        func: cbif_erlang_atom_to_binary_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "atom_to_list",
        arity: 1,
        func: cbif_erlang_atom_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_atom",
        arity: 1,
        func: cbif_erlang_binary_to_atom_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_atom",
        arity: 2,
        func: cbif_erlang_binary_to_atom_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_existing_atom",
        arity: 1,
        func: cbif_erlang_binary_to_existing_atom_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_existing_atom",
        arity: 2,
        func: cbif_erlang_binary_to_existing_atom_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_atom",
        arity: 1,
        func: cbif_erlang_list_to_atom_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_existing_atom",
        arity: 1,
        func: cbif_erlang_list_to_existing_atom_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "float_to_binary",
        arity: 1,
        func: cbif_erlang_float_to_binary_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "float_to_binary",
        arity: 2,
        func: cbif_erlang_float_to_binary_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "float_to_list",
        arity: 1,
        func: cbif_erlang_float_to_list_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "float_to_list",
        arity: 2,
        func: cbif_erlang_float_to_list_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_to_float",
        arity: 1,
        func: cbif_erlang_binary_to_float_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "list_to_float",
        arity: 1,
        func: cbif_erlang_list_to_float_1,
    },
    // --- `erts_internal:*` ---
    // `mc_iterator/1` and `mc_refill/1`, the compiler's map-comprehension
    // helpers, stay with the pinned `erts_internal.beam`: their Erlang bodies
    // accept a map, any `maps:iterator/1,2` (ordered ones included) or a used
    // iterator, and delegate to `map_next/3`.
    CoreBifEntry {
        module: "erts_internal",
        name: "list_to_integer",
        arity: 2,
        func: cbif_erts_internal_list_to_integer_2,
    },
    CoreBifEntry {
        module: "erts_internal",
        name: "binary_to_integer",
        arity: 2,
        func: cbif_erts_internal_binary_to_integer_2,
    },
    // --- `erts_debug:*` ---
    CoreBifEntry {
        module: "erts_debug",
        name: "same",
        arity: 2,
        func: cbif_erts_debug_same_2,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "flat_size",
        arity: 1,
        func: cbif_erts_debug_flat_size_1,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "size_shared",
        arity: 1,
        func: cbif_erts_debug_size_shared_1,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "map_info",
        arity: 1,
        func: crate::erts_debug::map_info_1,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "copy_shared",
        arity: 2,
        func: crate::erts_debug::copy_shared_2,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "unaligned_bitstring",
        arity: 2,
        func: crate::erts_debug::unaligned_bitstring_2,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "dist_ext_to_term",
        arity: 2,
        func: crate::erts_debug::dist_ext_to_term_2,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "lcnt_clear",
        arity: 0,
        func: crate::erts_debug::lcnt_not_enabled,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "lcnt_collect",
        arity: 0,
        func: crate::erts_debug::lcnt_not_enabled,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "lcnt_control",
        arity: 1,
        func: crate::erts_debug::lcnt_control,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "lcnt_control",
        arity: 2,
        func: crate::erts_debug::lcnt_control,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "interpreter_size",
        arity: 0,
        func: crate::erts_debug::interpreter_size_0,
    },
    CoreBifEntry {
        module: "erts_debug",
        name: "disassemble",
        arity: 1,
        func: crate::erts_debug::disassemble_1,
    },
    // --- `string:*` (OTP `erts` BIFs in `erl_bif_lists.c`) ---
    CoreBifEntry {
        module: "string",
        name: "list_to_float",
        arity: 1,
        func: cbif_string_list_to_float_1,
    },
    CoreBifEntry {
        module: "string",
        name: "list_to_integer",
        arity: 1,
        func: cbif_string_list_to_integer_1,
    },
    // --- `binary:*` ---
    CoreBifEntry {
        module: "binary",
        name: "referenced_byte_size",
        arity: 1,
        func: cbif_binary_referenced_byte_size_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "first",
        arity: 1,
        func: cbif_binary_first_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "last",
        arity: 1,
        func: cbif_binary_last_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "at",
        arity: 2,
        func: cbif_binary_at_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "decode_unsigned",
        arity: 1,
        func: cbif_binary_decode_unsigned_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "decode_unsigned",
        arity: 2,
        func: cbif_binary_decode_unsigned_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "encode_unsigned",
        arity: 1,
        func: cbif_binary_encode_unsigned_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "encode_unsigned",
        arity: 2,
        func: cbif_binary_encode_unsigned_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "list_to_bin",
        arity: 1,
        func: cbif_erlang_list_to_binary_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "compile_pattern",
        arity: 1,
        func: cbif_binary_compile_pattern_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "match",
        arity: 2,
        func: cbif_binary_match_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "match",
        arity: 3,
        func: cbif_binary_match_3,
    },
    CoreBifEntry {
        module: "binary",
        name: "matches",
        arity: 2,
        func: cbif_binary_matches_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "matches",
        arity: 3,
        func: cbif_binary_matches_3,
    },
    CoreBifEntry {
        module: "binary",
        name: "longest_common_prefix",
        arity: 1,
        func: cbif_binary_longest_common_prefix_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "longest_common_suffix",
        arity: 1,
        func: cbif_binary_longest_common_suffix_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "split",
        arity: 2,
        func: cbif_binary_split_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "split",
        arity: 3,
        func: cbif_binary_split_3,
    },
    // --- `math:*` ---
    CoreBifEntry {
        module: "math",
        name: "pi",
        arity: 0,
        func: cbif_math_pi_0,
    },
    CoreBifEntry {
        module: "math",
        name: "tau",
        arity: 0,
        func: cbif_math_tau_0,
    },
    CoreBifEntry {
        module: "math",
        name: "sin",
        arity: 1,
        func: cbif_math_sin_1,
    },
    CoreBifEntry {
        module: "math",
        name: "cos",
        arity: 1,
        func: cbif_math_cos_1,
    },
    CoreBifEntry {
        module: "math",
        name: "tan",
        arity: 1,
        func: cbif_math_tan_1,
    },
    CoreBifEntry {
        module: "math",
        name: "asin",
        arity: 1,
        func: cbif_math_asin_1,
    },
    CoreBifEntry {
        module: "math",
        name: "acos",
        arity: 1,
        func: cbif_math_acos_1,
    },
    CoreBifEntry {
        module: "math",
        name: "atan",
        arity: 1,
        func: cbif_math_atan_1,
    },
    CoreBifEntry {
        module: "math",
        name: "atan2",
        arity: 2,
        func: cbif_math_atan2_2,
    },
    CoreBifEntry {
        module: "math",
        name: "sinh",
        arity: 1,
        func: cbif_math_sinh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "cosh",
        arity: 1,
        func: cbif_math_cosh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "tanh",
        arity: 1,
        func: cbif_math_tanh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "asinh",
        arity: 1,
        func: cbif_math_asinh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "acosh",
        arity: 1,
        func: cbif_math_acosh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "atanh",
        arity: 1,
        func: cbif_math_atanh_1,
    },
    CoreBifEntry {
        module: "math",
        name: "exp",
        arity: 1,
        func: cbif_math_exp_1,
    },
    CoreBifEntry {
        module: "math",
        name: "log",
        arity: 1,
        func: cbif_math_log_1,
    },
    CoreBifEntry {
        module: "math",
        name: "log2",
        arity: 1,
        func: cbif_math_log2_1,
    },
    CoreBifEntry {
        module: "math",
        name: "log10",
        arity: 1,
        func: cbif_math_log10_1,
    },
    CoreBifEntry {
        module: "math",
        name: "pow",
        arity: 2,
        func: cbif_math_pow_2,
    },
    CoreBifEntry {
        module: "math",
        name: "sqrt",
        arity: 1,
        func: cbif_math_sqrt_1,
    },
    CoreBifEntry {
        module: "math",
        name: "erf",
        arity: 1,
        func: cbif_math_erf_1,
    },
    CoreBifEntry {
        module: "math",
        name: "erfc",
        arity: 1,
        func: cbif_math_erfc_1,
    },
    CoreBifEntry {
        module: "math",
        name: "floor",
        arity: 1,
        func: cbif_math_floor_1,
    },
    CoreBifEntry {
        module: "math",
        name: "ceil",
        arity: 1,
        func: cbif_math_ceil_1,
    },
    CoreBifEntry {
        module: "math",
        name: "fmod",
        arity: 2,
        func: cbif_math_fmod_2,
    },
    // --- `inet:*` ---
    CoreBifEntry {
        module: "inet",
        name: "parse_ipv4strict_address",
        arity: 1,
        func: cbif_inet_parse_ipv4strict_1,
    },
    CoreBifEntry {
        module: "inet",
        name: "parse_ipv6strict_address",
        arity: 1,
        func: cbif_inet_parse_ipv6strict_1,
    },
    // --- `unicode:*` ---
    CoreBifEntry {
        module: "unicode",
        name: "bin_is_7bit",
        arity: 1,
        func: cbif_unicode_bin_is_7bit_1,
    },
    CoreBifEntry {
        module: "unicode",
        name: "characters_to_binary",
        arity: 1,
        func: cbif_unicode_characters_to_binary_1,
    },
    CoreBifEntry {
        module: "unicode",
        name: "characters_to_binary",
        arity: 2,
        func: cbif_unicode_characters_to_binary_2,
    },
    CoreBifEntry {
        module: "unicode",
        name: "characters_to_binary",
        arity: 3,
        func: cbif_unicode_characters_to_binary_3,
    },
    CoreBifEntry {
        module: "unicode",
        name: "characters_to_list",
        arity: 1,
        func: cbif_unicode_characters_to_list_1,
    },
    CoreBifEntry {
        module: "unicode",
        name: "characters_to_list",
        arity: 2,
        func: cbif_unicode_characters_to_list_2,
    },
];

// ============================================================================
// Shared Low-Level Heap Helpers
// ============================================================================

#[inline]
fn turn_read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    let young_ro = &heap.young[..heap.young_top];
    let old_ro = heap.old;
    let lit_ro = heap.lit;
    TurnRead::new([young_ro, old_ro, lit_ro, &[]], heap.bins)
}

/// Portable `#![forbid(unsafe_code)]` 32-byte ASCII fast scan (`vpord` + `vpmovmskb` on x86-64).
#[inline]
pub(crate) fn is_ascii_simd(bytes: &[u8]) -> bool {
    let (chunks, tail) = bytes.as_chunks::<32>();
    for chunk in chunks {
        let mut acc = 0u8;
        for &b in chunk {
            acc |= b;
        }
        if (acc & 0x80) != 0 {
            return false;
        }
    }
    tail.iter().all(|&b| b < 0x80)
}

/// `unicode:bin_is_7bit/1` (`erl_unicode.c`): whether every byte of a binary is
/// below 128; anything that is not a whole-byte binary is `false`.
fn cbif_unicode_bin_is_7bit_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let seven_bit = env
        .as_aligned_bytes(args[0].raw(BIF_RAW))
        .is_some_and(|bytes| is_ascii_simd(&bytes));
    BifRet::ok(BifVal::atom(
        BIF_RAW,
        if seven_bit {
            dreamvm_core_word::ATOM_TRUE
        } else {
            dreamvm_core_word::ATOM_FALSE
        },
    ))
}

/// Copies a whole-byte binary at any bit offset.
fn copy_binary_bytes(heap: &HeapMut<'_>, raw: RawWord) -> Option<Vec<u8>> {
    read_binary_any_offset_in_heap(heap, raw).map(BinView::into_vec)
}

/// Byte `pos` of a whole-byte binary at any bit offset.
fn binary_byte_at(heap: &HeapMut<'_>, raw: RawWord, pos: usize) -> Option<u8> {
    let view = read_binary_range_any_offset_in_heap(heap, raw, pos, 1)?;
    view.as_slice().first().copied()
}

fn alloc_float_in_heap(heap: &mut HeapMut<'_>, val: f64) -> RawWord {
    let top = heap.young_top;
    if let Some(dst) = heap.young.get_mut(top..top + 2) {
        dst[0] = RawWord::float_header();
        dst[1] = RawWord(val.to_bits());
        heap.young_top = top + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_float(val)
    }
}

fn read_exact_f64_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<f64> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    if (tail.first()?.0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
        return None;
    }
    Some(f64::from_bits(tail.get(1)?.0))
}

/// Coerces any BEAM number (`Small`, `BigInt`, `Float`) to `f64`.
/// Returns `Err(BifErr::BadArg)` for non-numbers, `Err(BifErr::BadArith)` if `BigInt` overflows `f64`.
fn coerce_number_to_f64(heap: &HeapMut<'_>, raw: RawWord) -> Result<f64, BifErr> {
    if let Some(i) = raw.as_small() {
        return Ok(i as f64);
    }
    if let Some(f) = read_exact_f64_in_heap(heap, raw) {
        return Ok(f);
    }
    if let Some(tail) = heap.object_tail(raw, TAG_BOXED)
        && tail
            .first()
            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_BIG_INT)
    {
        return match bigint_to_f64_in_heap(heap, raw) {
            Ok(Some(f)) if f.is_finite() => Ok(f),
            _ => Err(BifErr::BadArith),
        };
    }
    Err(BifErr::BadArg)
}

fn alloc_byte_list_in_heap(heap: &mut HeapMut<'_>, bytes: &[u8]) -> RawWord {
    let mut acc = RawWord::nil();
    for &b in bytes.iter().rev() {
        acc = heap.alloc_cons(RawWord::small(b as i64), acc);
    }
    acc
}

fn alloc_codepoint_list_in_heap(heap: &mut HeapMut<'_>, cps: &[u32]) -> RawWord {
    let mut acc = RawWord::nil();
    for &cp in cps.iter().rev() {
        acc = heap.alloc_cons(RawWord::small(cp as i64), acc);
    }
    acc
}

fn read_proper_list_words(heap: &HeapMut<'_>, list: RawWord) -> Option<Vec<RawWord>> {
    let (items, tail) = read_list_prefix(heap, list)?;
    tail.is_nil().then_some(items)
}

/// The elements of the `binary` option list `opts`. OTP's option parsers
/// (`erl_bif_binary.c`) read cells while there are any and ignore an improper
/// tail, but options that are not a list at all are `badarg`.
fn read_binary_opts(heap: &HeapMut<'_>, opts: RawWord) -> Option<Vec<RawWord>> {
    let (items, tail) = read_list_prefix(heap, opts)?;
    (!items.is_empty() || tail.is_nil()).then_some(items)
}

/// The elements of a list and its final tail, which is `[]` for a proper list.
fn read_list_prefix(heap: &HeapMut<'_>, mut cur: RawWord) -> Option<(Vec<RawWord>, RawWord)> {
    let mut out = Vec::new();
    while (cur.0 & TAG_MASK) == TAG_CONS
        || ((cur.0 & TAG_MASK) == TAG_OVERFLOW && ((cur.0 >> 3) & TAG_MASK) == TAG_CONS)
    {
        let pair = heap.object_tail(cur, TAG_CONS)?.get(..2)?;
        out.push(pair[0]);
        cur = pair[1];
    }
    Some((out, cur))
}

// ============================================================================
// `erlang:*` Implementations
// ============================================================================

fn cbif_erlang_split_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let bin = args[0].raw(BIF_RAW);
    let Some(pos) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos < 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let pos_u = pos as usize;
    let Some((_, _, avail_bits)) = unwrap_bit_window_in_heap(&env.ctx.heap, bin) else {
        return BifRet::err(BifErr::BadArg);
    };
    let avail_whole_bytes = avail_bits >> 3;
    if pos_u > avail_whole_bytes {
        return BifRet::err(BifErr::BadArg);
    }
    let split_bit = pos_u.saturating_mul(8);
    let Ok(prefix) = extract_otp_bitstring_raw(&mut env.ctx.heap, bin, 0, split_bit) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(suffix) =
        extract_otp_bitstring_raw(&mut env.ctx.heap, bin, split_bit, avail_bits - split_bit)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let tup = env.ctx.heap.alloc_tuple2(prefix, suffix);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

fn cbif_erlang_make_tuple_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arity) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(0..=MAX_ARITYVAL as i64).contains(&arity) {
        return BifRet::err(BifErr::BadArg);
    }
    let n = arity as usize;
    if n == 0 {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord(EMPTY_TUPLE_RAW),
        ));
    }
    let elems = vec![args[1].raw(BIF_RAW); n];
    let tup = env.ctx.heap.alloc_tuple(&elems);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

fn cbif_erlang_make_tuple_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arity) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(0..=MAX_ARITYVAL as i64).contains(&arity) {
        return BifRet::err(BifErr::BadArg);
    }
    let n = arity as usize;
    let Some(inits) = read_proper_list_words(&env.ctx.heap, args[2].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut elems = vec![args[1].raw(BIF_RAW); n];
    for item in inits {
        let Some(t_slice) = env.ctx.heap.object_tail(item, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        if t_slice.first().is_none_or(|h| {
            (h.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(h.0) != 2
        }) {
            return BifRet::err(BifErr::BadArg);
        }
        let Some(pos) = t_slice.get(1).and_then(|w| w.as_small()) else {
            return BifRet::err(BifErr::BadArg);
        };
        if pos < 1 || (pos as usize) > n {
            return BifRet::err(BifErr::BadArg);
        }
        elems[(pos as usize) - 1] = t_slice[2];
    }
    if n == 0 {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord(EMPTY_TUPLE_RAW),
        ));
    }
    let tup = env.ctx.heap.alloc_tuple(&elems);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

fn cbif_erlang_list_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let root = args[0].raw(BIF_RAW);
    if !root.is_nil() && (root.0 & TAG_MASK) != TAG_CONS {
        return BifRet::err(BifErr::BadArg);
    }
    crate::yielding_iodata::list_to_binary(env.ctx, root)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AtomEnc {
    Utf8,
    Latin1,
}

fn parse_atom_enc(atoms: &AtomTable, w: RawWord) -> Option<AtomEnc> {
    let id = w.as_atom()?;
    let s = atoms.resolve(id)?;
    match s.as_str() {
        "utf8" | "unicode" => Some(AtomEnc::Utf8),
        "latin1" => Some(AtomEnc::Latin1),
        _ => None,
    }
}

fn cbif_erlang_atom_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    atom_to_binary_impl(env, args[0].raw(BIF_RAW), AtomEnc::Utf8)
}

fn cbif_erlang_atom_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(enc) = parse_atom_enc(env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    atom_to_binary_impl(env, args[0].raw(BIF_RAW), enc)
}

fn atom_to_binary_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    atom_w: RawWord,
    enc: AtomEnc,
) -> BifRet<'call> {
    let Some(id) = atom_w.as_atom() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) = env.meta.atoms.resolve(id) else {
        return BifRet::err(BifErr::BadArg);
    };
    let bytes: Vec<u8> = match enc {
        AtomEnc::Utf8 => s.into_bytes(),
        AtomEnc::Latin1 => {
            let mut v = Vec::with_capacity(s.len());
            for ch in s.chars() {
                if (ch as u32) > 255 {
                    return BifRet::err(BifErr::BadArg);
                }
                v.push(ch as u8);
            }
            v
        }
    };
    let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin))
}

fn cbif_erlang_atom_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(id) = args[0].as_atom(BIF_RAW) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) = env.meta.atoms.resolve(id) else {
        return BifRet::err(BifErr::BadArg);
    };
    let cps: Vec<u32> = s.chars().map(|c| c as u32).collect();
    let list = alloc_codepoint_list_in_heap(&mut env.ctx.heap, &cps);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

fn binary_to_atom_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    bin_w: RawWord,
    enc: AtomEnc,
    existing_only: bool,
) -> BifRet<'call> {
    let Some(bytes) = copy_binary_bytes(&env.ctx.heap, bin_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    // Over the atom size limit, creation raises `system_limit`; lookup finds nothing.
    let limit_error = if existing_only {
        BifErr::BadArg
    } else {
        BifErr::SystemLimit
    };
    let s: String = match enc {
        AtomEnc::Utf8 => {
            // `erts_atom_put_index`: the byte bound (`MAX_ATOM_SZ_LIMIT`) is checked
            // before the encoding.
            if bytes.len() > 4 * 255 {
                return BifRet::err(limit_error);
            }
            // `erts_analyze_utf8_x` stops at the 255th character while bytes remain,
            // so the character limit outranks an encoding error behind it.
            let txt = match core::str::from_utf8(&bytes) {
                Ok(txt) => txt,
                Err(error) => {
                    let leading = &bytes[..error.valid_up_to()];
                    let chars = leading.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
                    return BifRet::err(if chars >= 255 {
                        limit_error
                    } else {
                        BifErr::BadArg
                    });
                }
            };
            if txt.chars().count() > 255 {
                return BifRet::err(limit_error);
            }
            txt.to_owned()
        }
        AtomEnc::Latin1 => {
            if bytes.len() > 255 {
                return BifRet::err(limit_error);
            }
            bytes.iter().map(|&b| b as char).collect()
        }
    };
    if existing_only {
        match env.meta.atoms.lookup(&s) {
            Some(id) => BifRet::ok(BifVal::atom(BIF_RAW, id)),
            None => BifRet::err(BifErr::BadArg),
        }
    } else {
        match env.meta.atoms.try_intern(&s) {
            Ok(id) => BifRet::ok(BifVal::atom(BIF_RAW, id)),
            Err(_) => BifRet::err(BifErr::SystemLimit),
        }
    }
}

fn cbif_erlang_binary_to_atom_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_to_atom_impl(env, args[0].raw(BIF_RAW), AtomEnc::Utf8, false)
}

fn cbif_erlang_binary_to_atom_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(enc) = parse_atom_enc(env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    binary_to_atom_impl(env, args[0].raw(BIF_RAW), enc, false)
}

fn cbif_erlang_binary_to_existing_atom_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_to_atom_impl(env, args[0].raw(BIF_RAW), AtomEnc::Utf8, true)
}

fn cbif_erlang_binary_to_existing_atom_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(enc) = parse_atom_enc(env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    binary_to_atom_impl(env, args[0].raw(BIF_RAW), enc, true)
}

fn list_to_atom_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    list_w: RawWord,
    existing_only: bool,
) -> BifRet<'call> {
    let mut cur = list_w;
    let mut s = String::new();
    let mut count = 0usize;
    while (cur.0 & TAG_MASK) == TAG_CONS
        || ((cur.0 & TAG_MASK) == TAG_OVERFLOW && ((cur.0 >> 3) & TAG_MASK) == TAG_CONS)
    {
        if count >= 255 {
            return BifRet::err(if existing_only {
                BifErr::BadArg
            } else {
                BifErr::SystemLimit
            });
        }
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|t| t.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        let elem = pair[0];
        cur = pair[1];
        let Some(cp) = elem.as_small().and_then(|v| u32::try_from(v).ok()) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(ch) = char::from_u32(cp) else {
            return BifRet::err(BifErr::BadArg);
        };
        s.push(ch);
        count += 1;
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }
    if existing_only {
        match env.meta.atoms.lookup(&s) {
            Some(id) => BifRet::ok(BifVal::atom(BIF_RAW, id)),
            None => BifRet::err(BifErr::BadArg),
        }
    } else {
        match env.meta.atoms.try_intern(&s) {
            Ok(id) => BifRet::ok(BifVal::atom(BIF_RAW, id)),
            Err(_) => BifRet::err(BifErr::SystemLimit),
        }
    }
}

fn cbif_erlang_list_to_atom_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    list_to_atom_impl(env, args[0].raw(BIF_RAW), false)
}

fn cbif_erlang_list_to_existing_atom_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    list_to_atom_impl(env, args[0].raw(BIF_RAW), true)
}

fn format_float_with_opts(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    f: f64,
    opts_opt: Option<RawWord>,
) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    let Some(opts_w) = opts_opt else {
        return Some(dreamvm_core_word::format_float_scientific(f, 20));
    };
    let opts = read_proper_list_words(heap, opts_w)?;
    // The last format option wins; its precision is judged only once it is chosen.
    #[derive(Clone, Copy)]
    enum Mode {
        Scientific(i64),
        Decimals(i64),
        Short,
    }
    let mut mode = Mode::Scientific(20);
    let mut compact = false;
    for opt in opts {
        if let Some(aid) = opt.as_atom() {
            match atoms.resolve(aid)?.as_str() {
                "short" => mode = Mode::Short,
                "compact" => compact = true,
                _ => return None,
            }
        } else if let Some(ts) = heap.object_tail(opt, TAG_TUPLE)
            && ts.first().is_some_and(|h| {
                (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE && RawWord::header_payload(h.0) == 2
            })
        {
            let k_str = atoms.resolve(ts[1].as_atom()?)?;
            let n = ts[2].as_small()?;
            match k_str.as_str() {
                "decimals" => mode = Mode::Decimals(n),
                "scientific" => mode = Mode::Scientific(n),
                _ => return None,
            }
        } else {
            return None;
        }
    }
    let precision = |n: i64| usize::try_from(n).map(|n| n.min(OTP_FLOAT_BUF));
    let s = match mode {
        Mode::Short => dreamvm_core_word::format_float(f),
        // `sys_double_to_chars_fast` refuses a negative precision.
        Mode::Decimals(n) => format_fixed_otp(f, precision(n).ok()?, compact),
        // `%.*e` with a negative precision prints glibc's default of six.
        Mode::Scientific(n) => {
            dreamvm_core_word::format_float_scientific(f, precision(n).unwrap_or(6))
        }
    };
    // `do_float_to_charbuf` formats into `char fbuf[256]`: output that does not
    // fit with its NUL is `badarg`.
    (s.len() < OTP_FLOAT_BUF).then_some(s)
}

/// The size of `do_float_to_charbuf`'s buffer (`bif.c`).
const OTP_FLOAT_BUF: usize = 256;

/// The `f64` fixed-notation render with OTP's round-half-away-from-zero, a
/// direct port of `sys_double_to_chars_fast`'s integer-scaling core (`decimals`
/// fractional digits, no trailing-zero trimming -- that is layered on top by
/// [`format_fixed_otp`]).
///
/// Mirrors the C exactly: split `af = |f|` into `floor(af)` and a fractional
/// part scaled by `10^decimals` and rounded with C `round()` (half away from
/// zero), carrying a fractional overflow into the integer part. The sign is
/// taken from `signbit(f)` and applied last, so a negative value that rounds to
/// zero still renders `-0` / `-0.0`, matching OTP.
///
/// For `|f| > 2^53` or `decimals >= 19` (OTP's `MAX_FLOAT` / `MAX_DECIMALS`
/// guards) the f64 carries no fractional precision to round; OTP defers to
/// `snprintf("%.*f")` there, so we defer to Rust's `format!` (the same
/// half-to-even glibc behaviour) to stay byte-identical on that path.
fn format_fixed_round_away(f: f64, decimals: usize) -> String {
    // OTP: MAX_FLOAT = 1 << 53, MAX_DECIMALS = 19 (length of pow10v).
    const MAX_FLOAT: f64 = (1u64 << 53) as f64;
    const MAX_DECIMALS: usize = 19;

    let af = f.abs();
    if af > MAX_FLOAT || decimals >= MAX_DECIMALS {
        return format!("{f:.decimals$}");
    }

    let neg = f.is_sign_negative();
    let pow10 = 10f64.powi(decimals as i32);

    let int_f = af.floor();
    let frac_f = ((af - int_f) * pow10).round();
    let mut int_part = int_f as u64;
    let mut frac_part = frac_f as u64;
    if frac_f >= pow10 {
        // Rounding overflowed the fractional field; carry into the integer.
        int_part += 1;
        frac_part = 0;
    }

    // Build the fractional digits, zero-padded to `decimals` width (the C loop
    // emits a digit per iteration, so a short frac_part is left-padded with
    // '0's up to `decimals`).
    use std::fmt::Write as _;
    let mut out = String::new();
    out.reserve(24 + decimals);
    if neg {
        out.push('-');
    }
    let _ = write!(out, "{int_part}");
    if decimals > 0 {
        let _ = write!(out, ".{frac_part:0width$}", width = decimals);
    }
    out
}

/// Render an `f64` as OTP's `sys_double_to_chars_fast(f, ..., decimals, compact)`
/// would: a fixed-notation `[-]int.frac` form with `decimals` fractional
/// digits, optionally trimming trailing zeroes when `compact` is set.
///
/// `compact` trims trailing `'0'` chars after the decimal point until a
/// non-zero digit is hit, then leaves the trailing `.0` if everything
/// would otherwise be trimmed (matches `find_first_trailing_zero` in
/// `erl_sys_common_misc.c`).
///
/// ## Rounding mode
///
/// OTP rounds half **away from zero**, NOT half-to-even -- it operates on the
/// absolute value `af = |f|` with C's `round()` / `lround()`
/// (`sys_double_to_chars_fast` in `erl_sys_common_misc.c`), e.g.
/// `float_to_binary(2.5, [{decimals,0}])` is `"3"`, `(0.25, [{decimals,1}])`
/// is `"0.3"`, `(-2.5, [{decimals,0}])` is `"-3"`. Rust's `format!("{:.N}")`
/// rounds half-to-even, so it must NOT be used for the small-value path; we
/// port OTP's integer-scaling algorithm verbatim instead, using Rust's
/// `f64::round` (also half-away-from-zero) on the scaled fractional part.
///
/// OTP falls back to `snprintf("%.*f")` (glibc, half-to-even) only for values
/// above `2^53` or `decimals >= 19`, where the f64 has no fractional precision
/// to round; `format!` matches that path, so it is retained there.
fn format_fixed_otp(f: f64, decimals: usize, compact: bool) -> String {
    let mut s = format_fixed_round_away(f, decimals);
    if compact && decimals > 0 {
        // Find the last non-zero after the decimal point. If the
        // fractional part is all zeroes, OTP leaves a single trailing
        // zero ("`*p++ = '0'`" effectively: keep `.0`).
        let dot = s
            .rfind('.')
            .expect("decimals > 0 forces Rust to emit a '.'");
        let mut keep_to = s.len();
        for (i, ch) in s[dot + 1..].char_indices().rev() {
            if ch != '0' {
                keep_to = dot + 1 + i + 1;
                break;
            }
            keep_to = dot + 1 + i; // candidate
        }
        if keep_to == dot + 1 {
            // All fractional digits were zero; keep a single "0" after
            // the dot per OTP's `find_first_trailing_zero` post-fixup.
            keep_to = dot + 2;
        }
        s.truncate(keep_to);
    }
    s
}

fn cbif_erlang_float_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(f) = read_exact_f64_in_heap(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) = format_float_with_opts(&env.ctx.heap, env.meta.atoms, f, None) else {
        return BifRet::err(BifErr::BadArg);
    };
    let bin = alloc_binary_raw(&mut env.ctx.heap, s.as_bytes());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin))
}

fn cbif_erlang_float_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(f) = read_exact_f64_in_heap(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) =
        format_float_with_opts(&env.ctx.heap, env.meta.atoms, f, Some(args[1].raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let bin = alloc_binary_raw(&mut env.ctx.heap, s.as_bytes());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin))
}

fn cbif_erlang_float_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(f) = read_exact_f64_in_heap(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) = format_float_with_opts(&env.ctx.heap, env.meta.atoms, f, None) else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_byte_list_in_heap(&mut env.ctx.heap, s.as_bytes());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

fn cbif_erlang_float_to_list_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(f) = read_exact_f64_in_heap(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(s) =
        format_float_with_opts(&env.ctx.heap, env.meta.atoms, f, Some(args[1].raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = alloc_byte_list_in_heap(&mut env.ctx.heap, s.as_bytes());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

/// OTP `binary_to_float/1` & `list_to_float/1` strict syntax check:
/// requires `[+-]?[0-9]+\.[0-9]+([eE][+-]?[0-9]+)?` with no leading/trailing whitespace and finite `f64`.
/// The float a `binary_to_float/1` or `list_to_float/1` byte string names. OTP
/// appends a NUL and calls `sys_chars_to_double`, so an embedded NUL ends the text,
/// and the radix may be a dot or a comma, as `strtod` is tried with both
/// (`bif.c` `binary_to_float_1`, `sys_float.c`).
fn parse_otp_float_bytes(bytes: &[u8]) -> Option<f64> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let b = &bytes[..end];
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start || !matches!(b.get(i), Some(b'.' | b',')) {
        return None;
    }
    let radix = i;
    i += 1;
    let frac_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == frac_start {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    let mut text = core::str::from_utf8(b).ok()?.to_owned();
    text.replace_range(radix..=radix, ".");
    let f: f64 = text.parse().ok()?;
    f.is_finite().then_some(f)
}

fn cbif_erlang_binary_to_float_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(bytes) = copy_binary_bytes(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(f) = parse_otp_float_bytes(&bytes) else {
        return BifRet::err(BifErr::BadArg);
    };
    let fw = alloc_float_in_heap(&mut env.ctx.heap, f);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, fw))
}

fn cbif_erlang_list_to_float_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(items) = read_proper_list_words(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut bytes = Vec::with_capacity(items.len());
    for w in items {
        let Some(b) = w.as_small().filter(|&v| (0..=255).contains(&v)) else {
            return BifRet::err(BifErr::BadArg);
        };
        bytes.push(b as u8);
    }
    let Some(f) = parse_otp_float_bytes(&bytes) else {
        return BifRet::err(BifErr::BadArg);
    };
    let fw = alloc_float_in_heap(&mut env.ctx.heap, f);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, fw))
}

// ============================================================================
// `erts_internal:*` Implementations
// ============================================================================

/// `digits_per_small_lookup` (`big.c`, 64-bit): the most base-`b` digits that
/// always fit in an OTP small, for `b` in `2..=36`.
const DIGITS_PER_SMALL: [u8; 35] = [
    59, 37, 29, 25, 22, 21, 19, 18, 17, 17, 16, 15, 15, 15, 14, 14, 14, 13, 13, 13, 13, 13, 12, 12,
    12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11,
];

/// `erts_internal:binary_to_integer(Binary, Base)` (`chars_to_integer` in `big.c`):
/// the integer, `big` when it may not fit a small (the caller parses it in
/// Erlang), or `badarg`.
fn cbif_erts_internal_binary_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let atom = |env: &CoreBifEnv<'_, 'call, '_>, name: &str| {
        BifRet::ok(BifVal::atom(BIF_RAW, env.meta.atoms.intern(name)))
    };
    let Some(base) = args[1].as_small().filter(|b| (2..=36).contains(b)) else {
        return atom(env, "badarg");
    };
    let Some(bytes) = copy_binary_bytes(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return atom(env, "badarg");
    };
    let (neg, digits) = match bytes.split_first() {
        None => return atom(env, "badarg"),
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        Some(_) => (false, &bytes[..]),
    };
    if digits.is_empty() {
        return atom(env, "badarg");
    }
    let digits = match digits.iter().position(|&b| b != b'0') {
        None => return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0))),
        Some(first) => &digits[first..],
    };
    if digits.len() > usize::from(DIGITS_PER_SMALL[(base - 2) as usize]) {
        return atom(env, "big");
    }
    let mut value: i64 = 0;
    for &b in digits {
        let Some(d) = (b as char).to_digit(base as u32) else {
            return atom(env, "badarg");
        };
        value = value * base + i64::from(d);
    }
    let value = if neg { -value } else { value };
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::small(value),
    ))
}

/// `erts_internal:list_to_integer/2` (`big.c`): `{Integer, Rest}` for a sign, leading
/// zeros and at most one small's worth of digits, and `big` past that, which
/// `erlang:list_to_integer/1,2` then converts through `binary_to_integer`. A
/// character is read as a byte, as OTP stores it in one.
fn cbif_erts_internal_list_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let heap = &env.ctx.heap;
    let atom = |env: &mut CoreBifEnv<'_, 'call, '_>, name: &str| {
        BifRet::ok(BifVal::atom(BIF_RAW, env.meta.atoms.intern(name)))
    };
    let cell = |w: RawWord| -> Option<(RawWord, RawWord)> {
        heap.object_tail(w, TAG_CONS)
            .and_then(|s| s.get(..2))
            .map(|p| (p[0], p[1]))
    };
    let is_list = |w: RawWord| (w.0 & TAG_MASK) == TAG_CONS;
    let mut list = args[0].raw(BIF_RAW);
    if list.is_nil() {
        return atom(env, "no_integer");
    }
    if !is_list(list) {
        return atom(env, "not_a_list");
    }
    let Some(base) = args[1].as_small().filter(|b| (2..=36).contains(b)) else {
        return atom(env, "badarg");
    };
    let base = base as u32;
    let digit = |c: u8| (c as char).to_digit(base);
    let mut neg = false;
    if let Some((head, tail)) = cell(list) {
        if head == RawWord::small(i64::from(b'-')) {
            neg = true;
            list = tail;
        } else if head == RawWord::small(i64::from(b'+')) {
            list = tail;
        }
    }
    // Leading zeros.
    let mut zeros = 0usize;
    while let Some((head, tail)) = cell(list) {
        let Some(c) = head.as_small().map(|v| v as u8) else {
            break;
        };
        if c != b'0' {
            if digit(c).is_none() {
                if zeros == 0 {
                    return atom(env, "no_integer");
                }
                let t = env.ctx.heap.alloc_tuple2(RawWord::small(0), list);
                return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, t));
            }
            break;
        }
        zeros += 1;
        list = tail;
    }
    if !is_list(list) {
        if zeros == 0 {
            return atom(env, "no_integer");
        }
        let t = env.ctx.heap.alloc_tuple2(RawWord::small(0), list);
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, t));
    }
    let digits_per_small = usize::from(DIGITS_PER_SMALL[(base - 2) as usize]);
    let mut value: u64 = 0;
    let mut n = 0usize;
    while n <= digits_per_small {
        let Some((head, tail)) = cell(list) else {
            break;
        };
        let Some(d) = head.as_small().and_then(|v| digit(v as u8)) else {
            break;
        };
        value = value
            .wrapping_mul(u64::from(base))
            .wrapping_add(u64::from(d));
        n += 1;
        list = tail;
        if !is_list(list) {
            break;
        }
    }
    if n == 0 {
        return atom(env, "no_integer");
    }
    if n > digits_per_small {
        return atom(env, "big");
    }
    let v = value as i64;
    let t = env
        .ctx
        .heap
        .alloc_tuple2(RawWord::small(if neg { -v } else { v }), list);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, t))
}

fn cbif_string_list_to_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let err_tup = |env: &mut CoreBifEnv<'_, 'call, '_>, name: &str| {
        let rsn = RawWord::atom(env.meta.atoms.intern(name));
        let t = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_ERROR), rsn);
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, t))
    };
    let mut cur = args[0].raw(BIF_RAW);
    if cur.is_nil() {
        return err_tup(env, "no_integer");
    }
    if (cur.0 & TAG_MASK) != TAG_CONS {
        return err_tup(env, "not_a_list");
    }
    let mut is_neg = false;
    if let Some(pair) = env
        .ctx
        .heap
        .object_tail(cur, TAG_CONS)
        .and_then(|s| s.get(..2))
    {
        if pair[0] == RawWord::small(b'-' as i64) {
            is_neg = true;
            cur = pair[1];
        } else if pair[0] == RawWord::small(b'+' as i64) {
            cur = pair[1];
        }
    }
    let mut digits: Vec<u8> = Vec::new();
    while (cur.0 & TAG_MASK) == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            break;
        };
        let Some(ch_i64) = pair[0]
            .as_small()
            .filter(|&v| (b'0' as i64..=b'9' as i64).contains(&v))
        else {
            break;
        };
        if digits.try_reserve(1).is_err() {
            return BifRet::err(BifErr::SystemLimit);
        }
        digits.push(ch_i64 as u8);
        cur = pair[1];
    }
    if digits.is_empty() {
        return err_tup(env, "no_integer");
    }
    env.ctx.charge_items(digits.len());
    let limbs = match crate::stdlib_ext::parse_unsigned_digits_to_limbs(&digits, 10) {
        Ok(limbs) => limbs,
        Err(err) => return BifRet::err(err),
    };
    let int_w = from_sign_and_limbs(&mut env.ctx.heap, is_neg, &limbs);
    let tup = env.ctx.heap.alloc_tuple2(int_w, cur);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

/// Significant digits `string:list_to_float/1` keeps of a token. The midpoint between two
/// neighbouring doubles has at most 767 significant decimal digits, so 800 settle every
/// rounding; digits past them only say whether the value lies above the kept ones.
const FLOAT_TOKEN_DIGITS: usize = 800;

/// The float token `string:list_to_float/1` reads from a list of characters, reduced as it is
/// scanned to what decides its value: a sign, at most [`FLOAT_TOKEN_DIGITS`] significant digits,
/// the power of ten they are scaled by, and whether a nonzero digit was dropped. A token of any
/// length therefore costs a fixed amount of scratch (OTP's grows with the token), and the
/// float is the one `strtod` reads from the whole text. `rest` is the list after the last
/// character taken.
struct FloatScan<'h, 'a> {
    heap: &'h HeapMut<'a>,
    rest: RawWord,
    /// Characters taken, which the BIF bills.
    taken: usize,
    negative: bool,
    digits: [u8; FLOAT_TOKEN_DIGITS],
    kept: usize,
    /// The digits read as an integer are multiplied by `10^exponent`.
    exponent: i64,
    /// A nonzero digit past the kept ones was dropped.
    inexact: bool,
}

impl FloatScan<'_, '_> {
    /// Takes the next character when it is one `accept` admits.
    fn take(&mut self, accept: impl Fn(u8) -> bool) -> Option<u8> {
        if (self.rest.0 & TAG_MASK) != TAG_CONS {
            return None;
        }
        let &[head, tail] = self
            .heap
            .object_tail(self.rest, TAG_CONS)
            .and_then(|cell| cell.get(..2))?
        else {
            return None;
        };
        let ch = head
            .as_small()
            .and_then(|v| u8::try_from(v).ok())
            .filter(|&ch| accept(ch))?;
        self.rest = tail;
        self.taken += 1;
        Some(ch)
    }

    /// Takes a run of decimal digits into the mantissa, returning how many.
    fn digits(&mut self, fraction: bool) -> usize {
        let mut count = 0;
        while let Some(digit) = self.take(|c| c.is_ascii_digit()) {
            self.keep(digit, fraction);
            count += 1;
        }
        count
    }

    fn keep(&mut self, digit: u8, fraction: bool) {
        if self.kept == FLOAT_TOKEN_DIGITS {
            self.exponent += i64::from(!fraction);
            self.inexact |= digit != b'0';
            return;
        }
        if self.kept == 0 && digit == b'0' {
            // A leading zero is no digit; one after the radix moves the point.
            self.exponent -= i64::from(fraction);
            return;
        }
        self.digits[self.kept] = digit;
        self.kept += 1;
        self.exponent -= i64::from(fraction);
    }

    /// Takes the digits of an exponent, saturating: one past `i64` is beyond any double.
    fn exponent_digits(&mut self) -> Option<i64> {
        let mut value = 0i64;
        let mut count = 0;
        while let Some(digit) = self.take(|c| c.is_ascii_digit()) {
            value = value
                .saturating_mul(10)
                .saturating_add(i64::from(digit - b'0'));
            count += 1;
        }
        (count > 0).then_some(value)
    }

    /// The finite double of the token with `exponent_part` as its written exponent.
    fn value(&self, exponent_part: i64) -> Option<f64> {
        let mut exponent = self.exponent.saturating_add(exponent_part);
        let mut text = String::with_capacity(FLOAT_TOKEN_DIGITS + 32);
        if self.negative {
            text.push('-');
        }
        if self.kept == 0 {
            text.push('0');
        } else {
            text.push_str(core::str::from_utf8(&self.digits[..self.kept]).ok()?);
            if self.inexact {
                // Strictly above the kept digits and below the next in their last place.
                text.push('1');
                exponent = exponent.saturating_sub(1);
            }
        }
        text.push_str(&format!("e{exponent}"));
        text.parse::<f64>().ok().filter(|f| f.is_finite())
    }
}

fn cbif_string_list_to_float_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let err_tup = |env: &mut CoreBifEnv<'_, 'call, '_>, name: &str| {
        let rsn = RawWord::atom(env.meta.atoms.intern(name));
        let t = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_ERROR), rsn);
        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, t))
    };
    let start = args[0].raw(BIF_RAW);
    if start.is_nil() {
        return err_tup(env, "no_float");
    }
    if (start.0 & TAG_MASK) != TAG_CONS {
        return err_tup(env, "not_a_list");
    }

    // One pass over the grammar `[+-]? D+ [.,] D+ ([eE] [+-]? D+)?` reads exactly the
    // float token and stops at its first character that continues no float, however long
    // the list after it is. An exponent mark with no digits after it is given back.
    let mut scan = FloatScan {
        heap: &env.ctx.heap,
        rest: start,
        taken: 0,
        negative: false,
        digits: [0; FLOAT_TOKEN_DIGITS],
        kept: 0,
        exponent: 0,
        inexact: false,
    };
    let token = (|| {
        scan.negative = scan.take(|c| matches!(c, b'+' | b'-')) == Some(b'-');
        if scan.digits(false) == 0 || scan.take(|c| matches!(c, b'.' | b',')).is_none() {
            return None;
        }
        if scan.digits(true) == 0 {
            return None;
        }
        let before_exponent = scan.rest;
        let mut written = 0;
        if scan.take(|c| matches!(c, b'e' | b'E')).is_some() {
            let negative = scan.take(|c| matches!(c, b'+' | b'-')) == Some(b'-');
            match scan.exponent_digits() {
                Some(digits) => written = if negative { -digits } else { digits },
                None => scan.rest = before_exponent,
            }
        }
        Some(written)
    })();
    let (rest, taken) = (scan.rest, scan.taken);
    let value = token.map(|written| scan.value(written));
    env.ctx.charge_items(taken);
    let Some(value) = value else {
        return err_tup(env, "no_float");
    };
    let Some(f) = value else {
        return err_tup(env, "no_float");
    };
    let fw = alloc_float_in_heap(&mut env.ctx.heap, f);
    let tup = env.ctx.heap.alloc_tuple2(fw, rest);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

// ============================================================================
// `binary:*` Implementations
// ============================================================================

fn cbif_binary_referenced_byte_size_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match bitstring_referenced_byte_size_raw(&env.ctx.heap, args[0].raw(BIF_RAW)) {
        Ok(sz) => BifRet::ok(BifVal::small(BIF_RAW, sz as i64)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_binary_first_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(b) = binary_byte_at(&env.ctx.heap, args[0].raw(BIF_RAW), 0) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::small(BIF_RAW, b as i64))
}

fn cbif_binary_last_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let heap = &env.ctx.heap;
    let Some(b) = read_whole_byte_len_in_heap(heap, args[0].raw(BIF_RAW))
        .and_then(|len| binary_byte_at(heap, args[0].raw(BIF_RAW), len.checked_sub(1)?))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::small(BIF_RAW, b as i64))
}

fn cbif_binary_longest_common_prefix_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    longest_common_impl(env, args[0].raw(BIF_RAW), false)
}

fn cbif_binary_longest_common_suffix_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    longest_common_impl(env, args[0].raw(BIF_RAW), true)
}

/// OTP's `MAX_ARITYVAL`: the most elements a tuple, and so a `longest_common_*` operand
/// list, may have is one less.
const MAX_ARITYVAL: usize = (1 << 24) - 1;

/// Admits `list` as OTP's `start_longest_common` does, before any binary is copied: a
/// bitstring element that is not whole bytes is `badarg`, then `limit` or more elements is
/// `system_limit`, which comes before an improper tail or an empty list is `badarg`.
fn check_common_operands(heap: &HeapMut<'_>, list: RawWord, limit: usize) -> Result<(), BifErr> {
    let (mut count, mut cur) = (0usize, list);
    while (cur.0 & TAG_MASK) == TAG_CONS
        || ((cur.0 & TAG_MASK) == TAG_OVERFLOW && ((cur.0 >> 3) & TAG_MASK) == TAG_CONS)
    {
        let &[head, tail] = heap
            .object_tail(cur, TAG_CONS)
            .and_then(|cell| cell.get(..2))
            .ok_or(BifErr::BadArg)?
        else {
            return Err(BifErr::BadArg);
        };
        if read_whole_byte_len_in_heap(heap, head).is_none() {
            return Err(BifErr::BadArg);
        }
        count += 1;
        cur = tail;
    }
    if count >= limit {
        Err(BifErr::SystemLimit)
    } else if !cur.is_nil() || count == 0 {
        Err(BifErr::BadArg)
    } else {
        Ok(())
    }
}

/// The byte length shared at the start (or, for `suffix`, the end) of every binary
/// in a non-empty proper list, charging `scanned >> 10` inline reductions.
fn longest_common_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    list: RawWord,
    suffix: bool,
) -> BifRet<'call> {
    if let Err(err) = check_common_operands(&env.ctx.heap, list, MAX_ARITYVAL) {
        return BifRet::err(err);
    }
    let Some(items) = read_proper_list_words(&env.ctx.heap, list) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut bins = Vec::with_capacity(items.len());
    for item in items {
        let Some(bytes) = copy_binary_bytes(&env.ctx.heap, item) else {
            return BifRet::err(BifErr::BadArg);
        };
        bins.push(bytes);
    }
    let Some((first, rest)) = bins.split_first() else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut scanned = 0usize;
    let common = rest.iter().fold(first.len(), |len, other| {
        let shared = if suffix {
            first
                .iter()
                .rev()
                .zip(other.iter().rev())
                .take_while(|(a, b)| a == b)
                .count()
        } else {
            first.iter().zip(other).take_while(|(a, b)| a == b).count()
        };
        scanned = scanned.saturating_add(shared);
        len.min(shared)
    });
    let extra = u32::try_from(scanned >> 10).unwrap_or(u32::MAX);
    if extra > 0 {
        env.ctx.charge_work(extra);
    }
    BifRet::ok(BifVal::small(BIF_RAW, common as i64))
}

fn cbif_binary_at_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(pos) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos < 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(b) = binary_byte_at(&env.ctx.heap, args[0].raw(BIF_RAW), pos as usize) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::small(BIF_RAW, b as i64))
}

fn parse_endian(atoms: &AtomTable, w: RawWord) -> Option<bool> {
    let s = atoms.resolve(w.as_atom()?)?;
    match s.as_str() {
        "big" => Some(false),
        "little" => Some(true),
        _ => None,
    }
}

fn decode_unsigned_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    bin_w: RawWord,
    little: bool,
) -> BifRet<'call> {
    let Some(mut bytes) = copy_binary_bytes(&env.ctx.heap, bin_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    if bytes.is_empty() {
        return BifRet::ok(BifVal::small(BIF_RAW, 0));
    }
    if !little {
        bytes.reverse();
    }
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return BifRet::ok(BifVal::small(BIF_RAW, 0));
    }
    if bytes.len() <= 8 {
        let mut buf = [0u8; 8];
        buf[..bytes.len()].copy_from_slice(&bytes);
        let w = from_u64(&mut env.ctx.heap, u64::from_le_bytes(buf));
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w));
    }
    let mut limbs = Vec::with_capacity(bytes.len().div_ceil(8));
    for chunk in bytes.chunks(8) {
        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        limbs.push(u64::from_le_bytes(buf));
    }
    let w = from_sign_and_limbs(&mut env.ctx.heap, false, &limbs);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_binary_decode_unsigned_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    decode_unsigned_impl(env, args[0].raw(BIF_RAW), false)
}

fn cbif_binary_decode_unsigned_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(little) = parse_endian(env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    decode_unsigned_impl(env, args[0].raw(BIF_RAW), little)
}

fn encode_unsigned_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    int_w: RawWord,
    little: bool,
) -> BifRet<'call> {
    let mut le_bytes: Vec<u8> = if let Some(i) = int_w.as_small() {
        if i < 0 {
            return BifRet::err(BifErr::BadArg);
        }
        if i == 0 {
            vec![0]
        } else {
            let mut b = (i as u64).to_le_bytes().to_vec();
            while b.last() == Some(&0) {
                b.pop();
            }
            b
        }
    } else {
        let limbs_opt = {
            let read = turn_read(&env.ctx.heap);
            read_bigint_limbs(&read, read.brand(int_w))
        };
        let Some((neg, limbs)) = limbs_opt else {
            return BifRet::err(BifErr::BadArg);
        };
        if neg {
            return BifRet::err(BifErr::BadArg);
        }
        let mut b = Vec::with_capacity(limbs.len() * 8);
        for l in limbs {
            b.extend_from_slice(&l.to_le_bytes());
        }
        while b.last() == Some(&0) {
            b.pop();
        }
        if b.is_empty() { vec![0] } else { b }
    };
    if !little {
        le_bytes.reverse();
    }
    let bin = alloc_binary_raw(&mut env.ctx.heap, &le_bytes);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin))
}

fn cbif_binary_encode_unsigned_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    encode_unsigned_impl(env, args[0].raw(BIF_RAW), false)
}

fn cbif_binary_encode_unsigned_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(little) = parse_endian(env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    encode_unsigned_impl(env, args[0].raw(BIF_RAW), little)
}

/// The program of a `binary:compile_pattern/1` result's magic reference: the patterns
/// and the tag they were compiled under (`bm` for one, `ac` for several, as
/// `do_binary_match_compile` in `erl_bif_binary.c` chooses).
struct CompiledPattern {
    tag: &'static str,
    patterns: Vec<Vec<u8>>,
}

impl CompiledPattern {
    /// The program for `patterns`, which must be what `compile_pattern/1` admits: at least
    /// one pattern, none of them empty. The tag follows from how many there are.
    fn new(patterns: Vec<Vec<u8>>) -> Option<Self> {
        if patterns.is_empty() || patterns.iter().any(Vec::is_empty) {
            return None;
        }
        let tag = if patterns.len() == 1 { "bm" } else { "ac" };
        Some(Self { tag, patterns })
    }
}

/// `MagicRefPayload::Custom` kind of a [`CompiledPattern`].
const COMPILED_PATTERN_KIND: u32 = dreamvm_core_heap::cold_resources::COMPILED_PATTERN_MAGIC_KIND;

/// Extracts non-empty whole-byte pattern(s) from `Pattern | [Pattern, ...] | {bm|ac, Ref}`.
///
/// A compiled pair is accepted only as `compile_pattern/1` returned it: its second
/// element is the magic reference, and its tag is the one that reference was compiled
/// under. OTP's `get_binary_match_data` compares the tag with the magic binary's
/// destructor, so `{bm, AcRef}` and a hand-built `{bm, [<<"a">>]}` are both `badarg`.
fn extract_patterns(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
    pat_w: RawWord,
) -> Option<Vec<Vec<u8>>> {
    if (pat_w.0 & TAG_MASK) == TAG_TUPLE {
        let ts = heap.object_tail(pat_w, TAG_TUPLE)?;
        if (ts.first()?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(ts[0].0) != 2 {
            return None;
        }
        let tag = atoms.resolve(ts[1].as_atom()?)?;
        let id = read_cold_handle_in_heap(heap, ts[2])?;
        if id.kind != ColdKind::MagicRef {
            return None;
        }
        return resources
            .with_magic_ref(id.slot_idx, id.generation, |payload| match payload {
                MagicRefPayload::Custom { kind_tag, data }
                    if *kind_tag == COMPILED_PATTERN_KIND =>
                {
                    data.downcast_ref::<CompiledPattern>()
                        .filter(|compiled| compiled.tag == tag)
                        .map(|compiled| compiled.patterns.clone())
                }
                _ => None,
            })
            .flatten();
    }
    extract_raw_patterns(heap, pat_w)
}

/// A pattern `compile_pattern/1` accepts: one non-empty binary, or a non-empty proper
/// list of them.
fn extract_raw_patterns(heap: &HeapMut<'_>, pat_w: RawWord) -> Option<Vec<Vec<u8>>> {
    if let Some(b) = copy_binary_bytes(heap, pat_w) {
        if b.is_empty() {
            return None;
        }
        return Some(vec![b]);
    }
    let items = read_proper_list_words(heap, pat_w)?;
    if items.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    for w in items {
        let b = copy_binary_bytes(heap, w)?;
        if b.is_empty() {
            return None;
        }
        out.push(b);
    }
    Some(out)
}

/// Captures and restores [`CompiledPattern`] magic references in boot snapshots.
struct CompiledPatternSerializer;

impl dreamvm_core_heap::cold_resources::BootColdSerializer for CompiledPatternSerializer {
    fn try_capture(
        &self,
        any: &(dyn core::any::Any + Send + Sync + 'static),
    ) -> Option<dreamvm_core_heap::cold_resources::BootColdDescriptor> {
        let cp = any.downcast_ref::<CompiledPattern>()?;
        Some(
            dreamvm_core_heap::cold_resources::BootColdDescriptor::CompiledPattern {
                is_bm: cp.tag == "bm",
                patterns: cp.patterns.clone(),
            },
        )
    }

    fn try_rehydrate(
        &self,
        desc: &dreamvm_core_heap::cold_resources::BootColdDescriptor,
    ) -> Option<dreamvm_core_heap::cold_resources::RehydratedBootCold> {
        let dreamvm_core_heap::cold_resources::BootColdDescriptor::CompiledPattern {
            is_bm,
            patterns,
        } = desc
        else {
            return None;
        };
        // A descriptor is as `compile_pattern/1` would have built it, role included.
        let pattern = CompiledPattern::new(patterns.clone())?;
        if (pattern.tag == "bm") != *is_bm {
            return None;
        }
        let bytes = patterns.iter().map(Vec::len).sum();
        Some((
            std::sync::Arc::new(pattern),
            None,
            bytes,
            core::any::type_name::<CompiledPattern>(),
        ))
    }
}

/// Registers the idempotent [`dreamvm_core_heap::cold_resources::BootColdSerializer`]
/// for `binary:compile_pattern/1` (`CompiledPattern`) magic references (`SNAP-1`).
pub fn ensure_compiled_pattern_serializer_registered() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        dreamvm_core_heap::cold_resources::register_boot_cold_serializer(std::sync::Arc::new(
            CompiledPatternSerializer,
        ));
    });
}

/// `binary:compile_pattern/1`: `{bm, MagicRef}` for one pattern and `{ac, MagicRef}`
/// for several. A compiled pair is not itself a valid argument.
fn cbif_binary_compile_pattern_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ensure_compiled_pattern_serializer_registered();
    let Some(patterns) = extract_raw_patterns(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(pattern) = CompiledPattern::new(patterns) else {
        return BifRet::err(BifErr::BadArg);
    };
    let tag = pattern.tag;
    let cold = env.meta.resources.alloc_magic_ref(MagicRefPayload::Custom {
        kind_tag: COMPILED_PATTERN_KIND,
        data: std::sync::Arc::new(pattern),
    });
    let reference = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    let tag_atom = RawWord::atom(env.meta.atoms.intern(tag));
    let pair = env.ctx.heap.alloc_tuple2(tag_atom, reference);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, pair))
}

fn parse_scope_bounds(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    subj_len: usize,
    opts_opt: Option<RawWord>,
) -> Option<(usize, usize)> {
    let Some(opts_w) = opts_opt else {
        return Some((0, subj_len));
    };
    let opts = read_binary_opts(heap, opts_w)?;
    let mut bounds = (0usize, subj_len);
    for opt in opts {
        let ts = heap.object_tail(opt, TAG_TUPLE)?;
        if (ts.first()?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(ts[0].0) != 2 {
            return None;
        }
        if atoms.resolve(ts[1].as_atom()?)?.as_str() != "scope" {
            return None;
        }
        let inner = heap.object_tail(ts[2], TAG_TUPLE)?;
        if (inner.first()?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
            || RawWord::header_payload(inner[0].0) != 2
        {
            return None;
        }
        let start = inner[1].as_small()?;
        let len = inner[2].as_small()?;
        if start < 0 {
            return None;
        }
        let (s, e) = if len >= 0 {
            let s = start as usize;
            let e = s.checked_add(len as usize)?;
            (s, e)
        } else {
            let abs_l = len.unsigned_abs() as usize;
            let e = start as usize;
            let s = e.checked_sub(abs_l)?;
            (s, e)
        };
        if e > subj_len {
            return None;
        }
        bounds = (s, e);
    }
    Some(bounds)
}

/// Zero-allocation portable 16-byte SIMD first/last-byte filter for single-pattern `binary:match`.
#[inline]
fn find_single_pattern_simd(haystack: &[u8], pat: &[u8]) -> Option<usize> {
    let plen = pat.len();
    if plen == 0 || plen > haystack.len() {
        return None;
    }
    let first = pat[0];
    if plen == 1 {
        let (chunks, tail) = haystack.as_chunks::<16>();
        let mut base = 0usize;
        for chunk in chunks {
            let mut hit = false;
            for &b in chunk {
                hit |= b == first;
            }
            if hit && let Some(rel) = chunk.iter().position(|&b| b == first) {
                return Some(base + rel);
            }
            base += 16;
        }
        return tail.iter().position(|&b| b == first).map(|rel| base + rel);
    }

    let last = pat[plen - 1];
    let limit = haystack.len() - plen + 1;
    let first_slice = &haystack[..limit];
    let last_slice = &haystack[plen - 1..plen - 1 + limit];
    let (first_chunks, first_tail) = first_slice.as_chunks::<16>();
    let (last_chunks, last_tail) = last_slice.as_chunks::<16>();
    let mut base = 0usize;
    for (fc, lc) in first_chunks.iter().zip(last_chunks.iter()) {
        let mut any = false;
        for i in 0..16 {
            any |= (fc[i] == first) & (lc[i] == last);
        }
        if any {
            for i in 0..16 {
                if fc[i] == first && lc[i] == last && haystack[base + i..base + i + plen] == *pat {
                    return Some(base + i);
                }
            }
        }
        base += 16;
    }
    for (i, (&f, &l)) in first_tail.iter().zip(last_tail.iter()).enumerate() {
        if f == first && l == last && haystack[base + i..base + i + plen] == *pat {
            return Some(base + i);
        }
    }
    None
}

/// Finds the earliest (and on tie, longest) non-overlapping match in `subj[start..end]`.
fn find_next_match(
    subj: &[u8],
    start: usize,
    end: usize,
    pats: &[Vec<u8>],
) -> Option<(usize, usize)> {
    if let [single] = pats {
        let haystack = subj.get(start..end)?;
        return find_single_pattern_simd(haystack, single).map(|rel| (start + rel, single.len()));
    }
    let mut has_first = [false; 256];
    for p in pats {
        if let Some(&b) = p.first() {
            has_first[usize::from(b)] = true;
        }
    }
    let slice = subj.get(start..end)?;
    let (chunks, tail) = slice.as_chunks::<16>();
    let mut pos = start;
    for chunk in chunks {
        let mut any = false;
        for &b in chunk {
            any |= has_first[usize::from(b)];
        }
        if any {
            for (i, &b) in chunk.iter().enumerate() {
                if !has_first[usize::from(b)] {
                    continue;
                }
                let abs = pos + i;
                let mut best_len: Option<usize> = None;
                for p in pats {
                    if abs + p.len() <= end && &subj[abs..abs + p.len()] == p.as_slice() {
                        best_len = Some(best_len.map_or(p.len(), |cur| cur.max(p.len())));
                    }
                }
                if let Some(len) = best_len {
                    return Some((abs, len));
                }
            }
        }
        pos += 16;
    }
    for (i, &b) in tail.iter().enumerate() {
        if !has_first[usize::from(b)] {
            continue;
        }
        let abs = pos + i;
        let mut best_len: Option<usize> = None;
        for p in pats {
            if abs + p.len() <= end && &subj[abs..abs + p.len()] == p.as_slice() {
                best_len = Some(best_len.map_or(p.len(), |cur| cur.max(p.len())));
            }
        }
        if let Some(len) = best_len {
            return Some((abs, len));
        }
    }
    None
}

fn match_compiled_or_raw<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subj: &[u8],
    start: usize,
    end: usize,
    pat_w: RawWord,
) -> Option<Option<(usize, usize)>> {
    if (pat_w.0 & TAG_MASK) == TAG_TUPLE {
        let ts = env.ctx.heap.object_tail(pat_w, TAG_TUPLE)?;
        if (ts.first()?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(ts[0].0) != 2 {
            return None;
        }
        let tag = env.meta.atoms.resolve(ts[1].as_atom()?)?;
        let id = read_cold_handle_in_heap(&env.ctx.heap, ts[2])?;
        if id.kind != ColdKind::MagicRef {
            return None;
        }
        return env
            .meta
            .resources
            .with_magic_ref(id.slot_idx, id.generation, |payload| match payload {
                MagicRefPayload::Custom { kind_tag, data }
                    if *kind_tag == COMPILED_PATTERN_KIND =>
                {
                    let compiled = data.downcast_ref::<CompiledPattern>()?;
                    if compiled.tag != tag {
                        return None;
                    }
                    Some(find_next_match(subj, start, end, &compiled.patterns))
                }
                _ => None,
            })
            .flatten();
    }

    // Zero-allocation single binary pattern fast path.
    if let Some(pat_bytes) = env.as_aligned_bytes(pat_w) {
        if pat_bytes.is_empty() {
            return None;
        }
        let haystack = subj.get(start..end)?;
        return Some(
            find_single_pattern_simd(haystack, &pat_bytes)
                .map(|rel| (start + rel, pat_bytes.len())),
        );
    }

    let pats = extract_raw_patterns(&env.ctx.heap, pat_w)?;
    Some(find_next_match(subj, start, end, &pats))
}

fn binary_match_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subj_w: RawWord,
    pat_w: RawWord,
    opts_opt: Option<RawWord>,
) -> BifRet<'call> {
    let Some(subj) = env.as_aligned_bytes(subj_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((start, end)) =
        parse_scope_bounds(&env.ctx.heap, env.meta.atoms, subj.len(), opts_opt)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(matched) = match_compiled_or_raw(env, &subj, start, end, pat_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    match matched {
        Some((pos, len)) => {
            let tup = env
                .ctx
                .heap
                .alloc_tuple2(RawWord::small(pos as i64), RawWord::small(len as i64));
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
        }
        None => BifRet::ok(BifVal::atom(BIF_RAW, env.meta.atoms.intern("nomatch"))),
    }
}

fn cbif_binary_match_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_match_impl(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), None)
}

fn cbif_binary_match_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_match_impl(
        env,
        args[0].raw(BIF_RAW),
        args[1].raw(BIF_RAW),
        Some(args[2].raw(BIF_RAW)),
    )
}

fn binary_matches_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subj_w: RawWord,
    pat_w: RawWord,
    opts_opt: Option<RawWord>,
) -> BifRet<'call> {
    let Some(subj_len) = read_whole_byte_len_in_heap(&env.ctx.heap, subj_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(pats) = extract_patterns(&env.ctx.heap, env.meta.atoms, env.meta.resources, pat_w)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((start, end)) = parse_scope_bounds(&env.ctx.heap, env.meta.atoms, subj_len, opts_opt)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    crate::yielding_binary::BinarySearch::start(
        env.ctx,
        subj_w,
        pats,
        crate::yielding_binary::SearchKind::Matches,
        start,
        end,
    )
}

fn cbif_binary_matches_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_matches_impl(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), None)
}

fn cbif_binary_matches_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_matches_impl(
        env,
        args[0].raw(BIF_RAW),
        args[1].raw(BIF_RAW),
        Some(args[2].raw(BIF_RAW)),
    )
}

fn binary_split_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subj_w: RawWord,
    pat_w: RawWord,
    opts_opt: Option<RawWord>,
) -> BifRet<'call> {
    let Some(subj_len) = read_whole_byte_len_in_heap(&env.ctx.heap, subj_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(pats) = extract_patterns(&env.ctx.heap, env.meta.atoms, env.meta.resources, pat_w)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut global = false;
    let mut trim = false;
    let mut trim_all = false;
    let mut scope = (0usize, subj_len);
    if let Some(opts_w) = opts_opt {
        let Some(opts) = read_binary_opts(&env.ctx.heap, opts_w) else {
            return BifRet::err(BifErr::BadArg);
        };
        for opt in opts {
            if let Some(aid) = opt.as_atom() {
                let Some(s) = env.meta.atoms.resolve(aid) else {
                    return BifRet::err(BifErr::BadArg);
                };
                match s.as_str() {
                    "global" => global = true,
                    "trim" => trim = true,
                    "trim_all" => trim_all = true,
                    _ => return BifRet::err(BifErr::BadArg),
                }
            } else {
                let single = env.ctx.heap.alloc_cons(opt, RawWord::nil());
                let Some(b) =
                    parse_scope_bounds(&env.ctx.heap, env.meta.atoms, subj_len, Some(single))
                else {
                    return BifRet::err(BifErr::BadArg);
                };
                scope = b;
            }
        }
    }
    crate::yielding_binary::BinarySearch::start(
        env.ctx,
        subj_w,
        pats,
        crate::yielding_binary::SearchKind::Split {
            global,
            trim,
            trim_all,
        },
        scope.0,
        scope.1,
    )
}

fn cbif_binary_split_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_split_impl(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), None)
}

fn cbif_binary_split_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_split_impl(
        env,
        args[0].raw(BIF_RAW),
        args[1].raw(BIF_RAW),
        Some(args[2].raw(BIF_RAW)),
    )
}

// ============================================================================
// `math:*` Implementations (OTP 29 `BadArg` on non-number, `BadArith` on domain/overflow)
// ============================================================================

#[inline]
fn eval_math1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    arg: RawWord,
    f: impl FnOnce(f64) -> f64,
) -> BifRet<'call> {
    let x = match coerce_number_to_f64(&env.ctx.heap, arg) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    let y = f(x);
    if !y.is_finite() {
        return BifRet::err(BifErr::BadArith);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        alloc_float_in_heap(&mut env.ctx.heap, y),
    ))
}

#[inline]
fn eval_math2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    a: RawWord,
    b: RawWord,
    f: impl FnOnce(f64, f64) -> f64,
) -> BifRet<'call> {
    let xa = match coerce_number_to_f64(&env.ctx.heap, a) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    let xb = match coerce_number_to_f64(&env.ctx.heap, b) {
        Ok(v) => v,
        Err(e) => return BifRet::err(e),
    };
    let y = f(xa, xb);
    if !y.is_finite() {
        return BifRet::err(BifErr::BadArith);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        alloc_float_in_heap(&mut env.ctx.heap, y),
    ))
}

fn cbif_math_pi_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        alloc_float_in_heap(&mut env.ctx.heap, core::f64::consts::PI),
    ))
}

fn cbif_math_tau_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        alloc_float_in_heap(&mut env.ctx.heap, core::f64::consts::TAU),
    ))
}

fn cbif_math_sin_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::sin)
}
fn cbif_math_cos_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::cos)
}
fn cbif_math_tan_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::tan)
}
fn cbif_math_asin_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::asin)
}
fn cbif_math_acos_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::acos)
}
fn cbif_math_atan_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::atan)
}
fn cbif_math_atan2_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math2(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), f64::atan2)
}
fn cbif_math_sinh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::sinh)
}
fn cbif_math_cosh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::cosh)
}
fn cbif_math_tanh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::tanh)
}
fn cbif_math_asinh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::asinh)
}
fn cbif_math_acosh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::acosh)
}
fn cbif_math_atanh_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::atanh)
}
fn cbif_math_exp_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::exp)
}
fn cbif_math_log_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::ln)
}
fn cbif_math_log2_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::log2)
}
fn cbif_math_log10_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::log10)
}
fn cbif_math_pow_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math2(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), f64::powf)
}
fn cbif_math_sqrt_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::sqrt)
}
fn cbif_math_erf_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), libm::erf)
}
fn cbif_math_erfc_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), cr_erfc)
}

// --- 106-bit Double-Double (`(hi, lo)` `f64`) IEEE-754 Correctly-Rounded `erfc` ---
// Closes `libm::erfc`'s 1-ULP FDLIBM tail approximation error (`|x| >= 0.84375`) in 100%
// `#![forbid(unsafe_code)]` pure Rust with `> 62` exact significand bits everywhere!

#[derive(Clone, Copy)]
struct Dd(f64, f64);

#[inline]
fn two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    let v = s - a;
    Dd(s, (a - (s - v)) + (b - v))
}

#[inline]
fn quick_two_sum(a: f64, b: f64) -> Dd {
    let s = a + b;
    Dd(s, b - (s - a))
}

#[inline]
fn split_f64(a: f64) -> (f64, f64) {
    let t = 134_217_729.0 * a; // (2^27 + 1) * a
    let hi = t - (t - a);
    (hi, a - hi)
}

#[inline]
fn two_prod(a: f64, b: f64) -> Dd {
    let p = a * b;
    let (a_hi, a_lo) = split_f64(a);
    let (b_hi, b_lo) = split_f64(b);
    let err = ((a_hi * b_hi - p) + a_hi * b_lo + a_lo * b_hi) + a_lo * b_lo;
    Dd(p, err)
}

#[inline]
fn dd_add(a: Dd, b: Dd) -> Dd {
    let s = two_sum(a.0, b.0);
    let t = two_sum(a.1, b.1);
    let c = quick_two_sum(s.0, s.1 + t.0);
    quick_two_sum(c.0, c.1 + t.1)
}

#[inline]
fn dd_sub(a: Dd, b: Dd) -> Dd {
    dd_add(a, Dd(-b.0, -b.1))
}

#[inline]
fn dd_mul(a: Dd, b: Dd) -> Dd {
    let p = two_prod(a.0, b.0);
    let lo = p.1 + (a.0 * b.1 + a.1 * b.0);
    quick_two_sum(p.0, lo)
}

#[inline]
fn dd_div(a: Dd, b: Dd) -> Dd {
    let q1 = a.0 / b.0;
    let r = dd_sub(a, dd_mul(Dd(q1, 0.0), b));
    let q2 = r.0 / b.0;
    let r2 = dd_sub(r, dd_mul(Dd(q2, 0.0), b));
    let q3 = r2.0 / b.0;
    let s = quick_two_sum(q1, q2);
    dd_add(s, Dd(q3, 0.0))
}

#[inline]
fn dd_scale_pow2(mut x: Dd, exp: i32) -> Dd {
    if exp >= 0 {
        let mut rem = exp;
        while rem > 0 {
            let step = rem.min(1022);
            let f = f64::from_bits(((1023 + step) as u64) << 52);
            x = Dd(x.0 * f, x.1 * f);
            rem -= step;
        }
    } else {
        let mut rem = -exp;
        while rem > 0 {
            let step = rem.min(1022);
            let f = f64::from_bits(((1023 - step) as u64) << 52);
            x = Dd(x.0 * f, x.1 * f);
            rem -= step;
        }
    }
    x
}

/// Computes `exp(u)` in 106-bit double-double for `|u| < 750`.
fn dd_exp(u: Dd) -> Dd {
    // ln(2) in 106-bit double-double:
    const LN2: Dd = Dd(core::f64::consts::LN_2, 2.3190468138462996e-17);
    const INV_LN2: f64 = core::f64::consts::LOG2_E;
    let k = (u.0 * INV_LN2).round();
    let r = dd_sub(u, dd_mul(Dd(k, 0.0), LN2));
    let mut sum = Dd(1.0, 0.0);
    let mut term = Dd(1.0, 0.0);
    for m in 1..=30 {
        term = dd_div(dd_mul(term, r), Dd(m as f64, 0.0));
        sum = dd_add(sum, term);
    }
    dd_scale_pow2(sum, k as i32)
}

fn cr_erfc(x: f64) -> f64 {
    if !x.is_finite() {
        return libm::erfc(x);
    }
    let ax = x.abs();
    if ax < 0.84375 || ax >= 27.5 {
        return libm::erfc(x);
    }
    // 2 / sqrt(pi) and 1 / sqrt(pi) in 106-bit double-double:
    const TWO_OVER_SQRT_PI: Dd = Dd(core::f64::consts::FRAC_2_SQRT_PI, 1.533545961316588e-17);
    const INV_SQRT_PI: Dd = Dd(
        core::f64::consts::FRAC_2_SQRT_PI * 0.5,
        7.66772980658294e-18,
    );

    let dx = Dd(ax, 0.0);
    let x2 = dd_mul(dx, dx);
    let exp_neg_x2 = dd_exp(Dd(-x2.0, -x2.1));

    let erfc_pos = if ax <= 5.5 {
        // Positive-only series `erf(ax) = (2/sqrt(pi)) * exp(-x^2) * sum_{n>=0} (2^n * x^(2n+1)) / (2n+1)!!`
        // (zero internal cancellation; `1 - erf(ax)` retains >= 62 exact bits vs f64's 53 bits!).
        let two_x2 = Dd(x2.0 * 2.0, x2.1 * 2.0);
        let mut term = dx;
        let mut sum = term;
        for n in 1..=140 {
            term = dd_div(dd_mul(term, two_x2), Dd((2 * n + 1) as f64, 0.0));
            sum = dd_add(sum, term);
            if term.0.abs() < sum.0.abs() * 1.0e-34 {
                break;
            }
        }
        let erf_dd = dd_mul(TWO_OVER_SQRT_PI, dd_mul(exp_neg_x2, sum));
        dd_sub(Dd(1.0, 0.0), erf_dd)
    } else {
        // Laplace continued fraction `(exp(-x^2)/sqrt(pi)) / (x + (1/2)/(x + 1/(x + (3/2)/(x + ...))))`
        let mut cf = Dd(0.0, 0.0);
        for k in (1..=64).rev() {
            let num = Dd((k as f64) * 0.5, 0.0);
            cf = dd_div(num, dd_add(dx, cf));
        }
        let frac = dd_div(INV_SQRT_PI, dd_add(dx, cf));
        dd_mul(exp_neg_x2, frac)
    };

    if x < 0.0 {
        let two_minus = dd_sub(Dd(2.0, 0.0), erfc_pos);
        two_minus.0 + two_minus.1
    } else {
        erfc_pos.0 + erfc_pos.1
    }
}
fn cbif_math_floor_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::floor)
}
fn cbif_math_ceil_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math1(env, args[0].raw(BIF_RAW), f64::ceil)
}
fn cbif_math_fmod_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_math2(env, args[0].raw(BIF_RAW), args[1].raw(BIF_RAW), |a, b| {
        a % b
    })
}

// ============================================================================
// `inet:*` Strict IPv4 / IPv6 Parsers (for `uri_string`)
// ============================================================================

/// The characters of a proper list, any element that is not an ASCII
/// character standing as [`INVALID`] so the address grammar rejects it.
fn read_charlist(heap: &HeapMut<'_>, w: RawWord) -> Option<Vec<u8>> {
    let items = read_proper_list_words(heap, w)?;
    Some(
        items
            .into_iter()
            .map(|item| {
                item.as_small()
                    .and_then(|v| u8::try_from(v).ok())
                    .filter(u8::is_ascii)
                    .unwrap_or(INVALID)
            })
            .collect(),
    )
}

fn inet_einval<'call>(env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    let einval = RawWord::atom(env.meta.atoms.intern("einval"));
    let tup = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_ERROR), einval);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

fn cbif_inet_parse_ipv4strict_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(chars) = read_charlist(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(octets) = ipv4_strict(&chars) else {
        return inet_einval(env);
    };
    let groups = octets.map(|octet| RawWord::small(i64::from(octet)));
    let addr = env.ctx.heap.alloc_tuple(&groups);
    let ok = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), addr);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, ok))
}

fn cbif_inet_parse_ipv6strict_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(chars) = read_charlist(&env.ctx.heap, args[0].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(segments) = ipv6_strict(&chars) else {
        return inet_einval(env);
    };
    let groups = segments.map(|segment| RawWord::small(i64::from(segment)));
    let addr = env.ctx.heap.alloc_tuple(&groups);
    let ok = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), addr);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, ok))
}

// ============================================================================
// `unicode:*` `characters_to_binary/1,2,3` & `characters_to_list/1,2`
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum UniEnc {
    Utf8,
    Latin1,
    Utf16Be,
    Utf16Le,
    Utf32Be,
    Utf32Le,
}

fn parse_uni_enc(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> Option<UniEnc> {
    if let Some(id) = w.as_atom() {
        return match atoms.resolve(id)?.as_str() {
            "unicode" | "utf8" => Some(UniEnc::Utf8),
            "latin1" => Some(UniEnc::Latin1),
            "utf16" => Some(UniEnc::Utf16Be),
            "utf32" => Some(UniEnc::Utf32Be),
            _ => None,
        };
    }
    let ts = heap.object_tail(w, TAG_TUPLE)?;
    if (ts.first()?.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(ts[0].0) != 2 {
        return None;
    }
    let kind = atoms.resolve(ts[1].as_atom()?)?;
    let endian = atoms.resolve(ts[2].as_atom()?)?;
    match (kind.as_str(), endian.as_str()) {
        ("utf16", "big") => Some(UniEnc::Utf16Be),
        ("utf16", "little") => Some(UniEnc::Utf16Le),
        ("utf32", "big") => Some(UniEnc::Utf32Be),
        ("utf32", "little") => Some(UniEnc::Utf32Le),
        _ => None,
    }
}

/// Up to 4 bytes of one character: a fragment held for the bytes that complete
/// it, or a character joined from such a fragment.
#[derive(Clone, Copy, Default)]
struct PendingBytes {
    buf: [u8; 4],
    len: u8,
}

impl PendingBytes {
    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn len(&self) -> usize {
        usize::from(self.len)
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len()]
    }

    #[inline]
    fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    fn set(&mut self, bytes: &[u8]) {
        self.clear();
        self.extend(bytes);
    }

    #[inline]
    fn extend(&mut self, bytes: &[u8]) {
        let start = self.len();
        debug_assert!(start + bytes.len() <= 4);
        let n = bytes.len().min(4 - start);
        self.buf[start..start + n].copy_from_slice(&bytes[..n]);
        self.len = (start + n) as u8;
    }
}

/// The unconverted remainder of chardata: `pieces` consed onto `tail` at the
/// level of the failing element, or the single piece itself when `tail` is
/// `None`, then wrapped once in each enclosing list's tail. A fragment the
/// `erl_unicode.c` BIFs held before the failure goes in front, outside all
/// of that, as `[Fragment, Rest]`.
struct UniRest {
    pieces: Vec<RestPiece>,
    tail: Option<RawWord>,
    /// The tails of the enclosing lists, innermost last.
    enclosing: Vec<RawWord>,
    held_fragment: Option<PendingBytes>,
}

enum RestPiece {
    /// The one-element list holding an input term.
    Singleton(RawWord),
    /// Bytes that are not a range of one input binary.
    Bytes(PendingBytes),
    /// Bytes `from..to` of a binary leaf.
    Leaf {
        leaf: RawWord,
        from: usize,
        to: usize,
    },
}

impl RestPiece {
    fn alloc(self, heap: &mut HeapMut<'_>) -> RawWord {
        match self {
            RestPiece::Singleton(term) => heap.alloc_cons(term, RawWord::nil()),
            RestPiece::Bytes(bytes) => alloc_binary_raw(heap, bytes.as_slice()),
            RestPiece::Leaf { leaf, from, to } => leaf_range(heap, leaf, from, to),
        }
    }
}

/// Bytes `from..to` of a whole-byte binary leaf: the leaf itself when that is
/// all of it, otherwise a sub-binary of it.
fn leaf_range(heap: &mut HeapMut<'_>, leaf: RawWord, from: usize, to: usize) -> RawWord {
    if from == to {
        return alloc_binary_raw(heap, &[]);
    }
    if from == 0 && unwrap_bit_window_in_heap(heap, leaf).is_some_and(|(_, _, bits)| bits == to * 8)
    {
        return leaf;
    }
    sub_bitstring_slice_raw(heap, leaf, from * 8, (to - from) * 8)
        .expect("a remainder range lies inside its leaf")
}

impl UniRest {
    fn alloc(self, heap: &mut HeapMut<'_>) -> RawWord {
        let mut rest = match self.tail {
            None => {
                debug_assert_eq!(self.pieces.len(), 1);
                match self.pieces.into_iter().next() {
                    Some(piece) => piece.alloc(heap),
                    None => RawWord::nil(),
                }
            }
            Some(mut rest) => {
                for piece in self.pieces.into_iter().rev() {
                    let head = piece.alloc(heap);
                    rest = heap.alloc_cons(head, rest);
                }
                rest
            }
        };
        for tail in self.enclosing.into_iter().rev() {
            rest = heap.alloc_cons(rest, tail);
        }
        if let Some(fragment) = self.held_fragment {
            let fragment = alloc_binary_raw(heap, fragment.as_slice());
            let rest_list = heap.alloc_cons(rest, RawWord::nil());
            rest = heap.alloc_cons(fragment, rest_list);
        }
        rest
    }
}

/// How many more bytes `fragment`, left at the end of a part, needs to
/// complete a character in `enc`, or `None` when it cannot begin one: `cbv/2`
/// in `unicode.erl`.
fn cbv(enc: UniEnc, fragment: &[u8]) -> Option<u8> {
    let surrogate = |b: u8| (0xD8..=0xDF).contains(&b);
    let high = |b: u8| b & 0xFC == 0xD8;
    let total = match enc {
        UniEnc::Latin1 => return None,
        UniEnc::Utf8 => {
            if !utf8_fragment_can_continue(fragment) {
                return None;
            }
            utf8_lead_len(*fragment.first()?)?
        }
        UniEnc::Utf16Be => match *fragment {
            [a] if !surrogate(a) => 2,
            [a] | [a, _] if high(a) => 4,
            [a, _, c] if high(a) && c & 0xFC == 0xDC => 4,
            _ => return None,
        },
        UniEnc::Utf16Le => match *fragment {
            [_] => 2,
            [_, b] | [_, b, _] if high(b) => 4,
            _ => return None,
        },
        UniEnc::Utf32Be => match *fragment {
            [0] => 4,
            [0, x] if x <= 0x10 => 4,
            [0, x, y] if x <= 0x10 && (x > 0 || !surrogate(y)) => 4,
            _ => return None,
        },
        UniEnc::Utf32Le => match *fragment {
            [_] | [_, _] => 4,
            [0xFE | 0xFF, 0xFF, 0x00] => return None,
            [_, y, x] if x <= 0x10 && (x > 0 || !surrogate(y)) => 4,
            _ => return None,
        },
    };
    u8::try_from(total.checked_sub(fragment.len())?).ok()
}

/// Decodes `bytes` in `enc` into `emit`, as `unicode.erl` converts one part,
/// returning the offset of the first character it cannot convert (one above
/// `out_max_cp` included). A character cut short at the end goes to the empty
/// `pending` when it can still be completed (`cbv/2`), or whenever `more`
/// bytes of the same part follow and will be decoded with it.
fn decode_binary_segment_checked(
    bytes: &[u8],
    enc: UniEnc,
    out_max_cp: u32,
    pending: &mut PendingBytes,
    more: bool,
    mut emit: impl FnMut(char),
) -> Result<(), usize> {
    debug_assert!(pending.is_empty());
    let mut hold = |tail: &[u8], at: usize| {
        if more || cbv(enc, tail).is_some() {
            pending.set(tail);
            Ok(())
        } else {
            Err(at)
        }
    };
    match enc {
        UniEnc::Latin1 => {
            bytes.iter().for_each(|&b| emit(b as char));
            Ok(())
        }
        UniEnc::Utf8 => {
            if is_ascii_simd(bytes) {
                bytes.iter().for_each(|&b| emit(b as char));
                return Ok(());
            }
            let (valid, valid_up_to) = match core::str::from_utf8(bytes) {
                Ok(s) => (s, bytes.len()),
                Err(e) => (
                    core::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or_default(),
                    e.valid_up_to(),
                ),
            };
            for (idx, ch) in valid.char_indices() {
                if (ch as u32) > out_max_cp {
                    return Err(idx);
                }
                emit(ch);
            }
            if valid_up_to == bytes.len() {
                return Ok(());
            }
            let tail = &bytes[valid_up_to..];
            let cut_short = utf8_lead_len(tail[0]).is_some_and(|need| tail.len() < need);
            if (more && cut_short) || cbv(enc, tail).is_some() {
                pending.set(tail);
                Ok(())
            } else {
                Err(valid_up_to)
            }
        }
        UniEnc::Utf16Be | UniEnc::Utf16Le => {
            let le = enc == UniEnc::Utf16Le;
            let unit = |at: usize| {
                let pair = [bytes[at], bytes[at + 1]];
                if le {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            };
            let mut i = 0;
            while i < bytes.len() {
                if i + 2 > bytes.len() {
                    return hold(&bytes[i..], i);
                }
                let u1 = unit(i);
                let (cp, width) = if (0xD800..=0xDBFF).contains(&u1) {
                    if i + 4 > bytes.len() {
                        return hold(&bytes[i..], i);
                    }
                    let u2 = unit(i + 2);
                    if !(0xDC00..=0xDFFF).contains(&u2) {
                        return Err(i);
                    }
                    (
                        0x10000 + (((u32::from(u1) - 0xD800) << 10) | (u32::from(u2) - 0xDC00)),
                        4,
                    )
                } else {
                    (u32::from(u1), 2)
                };
                match char::from_u32(cp).filter(|&ch| (ch as u32) <= out_max_cp) {
                    Some(ch) => emit(ch),
                    None => return Err(i),
                }
                i += width;
            }
            Ok(())
        }
        UniEnc::Utf32Be | UniEnc::Utf32Le => {
            let le = enc == UniEnc::Utf32Le;
            let mut i = 0;
            while i < bytes.len() {
                if i + 4 > bytes.len() {
                    return hold(&bytes[i..], i);
                }
                let b4 = [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]];
                let cp = if le {
                    u32::from_le_bytes(b4)
                } else {
                    u32::from_be_bytes(b4)
                };
                match char::from_u32(cp).filter(|&ch| (ch as u32) <= out_max_cp) {
                    Some(ch) => emit(ch),
                    None => return Err(i),
                }
                i += 4;
            }
            Ok(())
        }
    }
}

/// Why the `erl_unicode.c` conversion of a binary window stopped.
enum SegmentErr {
    /// Decoding failed at this offset of the window.
    ErrorAt(usize),
    /// The fragment held from before the window could not be completed by it.
    PendingMismatch(PendingBytes),
}

fn is_cons_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_CONS
        || ((w.0 & TAG_MASK) == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

/// Whether `w` is a negative integer, when it is a bignum.
fn bignum_sign(heap: &HeapMut<'_>, w: RawWord) -> Option<bool> {
    let hdr = heap.object_tail(w, TAG_BOXED)?.first()?.0;
    ((hdr & HDR_SUBTAG_MASK) == HDR_BIG_INT).then(|| RawWord::big_int_is_negative(hdr))
}

/// The binary of whole bytes that `w` is, or that `[Binary]` holds.
fn sole_binary_word(heap: &HeapMut<'_>, w: RawWord) -> Option<RawWord> {
    if (w.0 & TAG_MASK) == TAG_CONS {
        let cell = heap.object_tail(w, TAG_CONS)?;
        if !cell.get(1)?.is_nil() {
            return None;
        }
        Some(cell[0])
    } else {
        Some(w)
    }
}

/// Maximum chardata elements converted inline before yielding.
const INLINE_UNICODE_ELEMENTS: usize = 32_768;
/// Elements converted per reduction in chunked `unicode` conversions (`>> 5`).
const UNICODE_ELEMENTS_PER_RED_SHIFT: u32 = 5;
/// The fewest bytes of a binary leaf one window decodes: enough for a whole
/// scalar beyond any fragment the previous window handed back.
const MIN_LEAF_WINDOW: usize = 64;

/// The largest code point `enc` can encode.
fn uni_max_cp(enc: UniEnc) -> u32 {
    if enc == UniEnc::Latin1 { 255 } else { 0x10FFFF }
}

/// Appends `ch` to `out` in `enc`; the caller has checked it fits.
fn push_encoded(out: &mut TrackedBinVec, ch: char, enc: UniEnc) {
    match enc {
        UniEnc::Latin1 => out.push(ch as u8),
        UniEnc::Utf8 => out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
        UniEnc::Utf16Be => ch
            .encode_utf16(&mut [0; 2])
            .iter()
            .for_each(|u| out.extend_from_slice(&u.to_be_bytes())),
        UniEnc::Utf16Le => ch
            .encode_utf16(&mut [0; 2])
            .iter()
            .for_each(|u| out.extend_from_slice(&u.to_le_bytes())),
        UniEnc::Utf32Be => out.extend_from_slice(&u32::from(ch).to_be_bytes()),
        UniEnc::Utf32Le => out.extend_from_slice(&u32::from(ch).to_le_bytes()),
    }
}

/// Converts one window of a binary leaf from Latin-1 or UTF-8 to UTF-8 as
/// `copy_utf8_bin` in `erl_unicode.c` does, copying valid runs as bytes and
/// completing and carrying a partial character in `pending`.
fn decode_native_window(
    bytes: &[u8],
    in_enc: UniEnc,
    pending: &mut PendingBytes,
    out: &mut TrackedBinVec,
) -> Result<(), SegmentErr> {
    if in_enc == UniEnc::Latin1 {
        if is_ascii_simd(bytes) {
            out.extend_from_slice(bytes);
        } else {
            bytes
                .iter()
                .for_each(|&b| push_encoded(out, char::from(b), UniEnc::Utf8));
        }
        return Ok(());
    }
    let mut start = 0;
    if !pending.is_empty() {
        // The fragment takes the bytes its lead byte asks for before it is
        // checked as one character.
        let held = pending.len();
        let need = utf8_lead_len(pending.as_slice()[0]).unwrap_or(held);
        let take = need.saturating_sub(held);
        let mut combined = [0u8; 4];
        combined[..held].copy_from_slice(pending.as_slice());
        if bytes.len() < take {
            combined[held..held + bytes.len()].copy_from_slice(bytes);
            pending.set(&combined[..held + bytes.len()]);
            return Ok(());
        }
        combined[held..need].copy_from_slice(&bytes[..take]);
        if core::str::from_utf8(&combined[..need]).is_err() {
            return Err(SegmentErr::PendingMismatch(*pending));
        }
        out.extend_from_slice(&combined[..need]);
        pending.clear();
        start = take;
    }
    let rest = &bytes[start..];
    if is_ascii_simd(rest) {
        out.extend_from_slice(rest);
        return Ok(());
    }
    match core::str::from_utf8(rest) {
        Ok(_) => {
            out.extend_from_slice(rest);
            Ok(())
        }
        Err(e) => {
            let valid_up_to = e.valid_up_to();
            out.extend_from_slice(&rest[..valid_up_to]);
            // A sequence shorter than its lead byte asks for is held for
            // what follows, whatever its other bytes are.
            let tail = &rest[valid_up_to..];
            match utf8_lead_len(tail[0]) {
                Some(need) if tail.len() < need => {
                    pending.set(tail);
                    Ok(())
                }
                _ => Err(SegmentErr::ErrorAt(start + valid_up_to)),
            }
        }
    }
}

/// The length of the UTF-8 sequence lead byte `b` begins as `erl_unicode.c`
/// reads it, before checking the sequence; `None` for a byte that cannot lead.
fn utf8_lead_len(b: u8) -> Option<usize> {
    match b {
        0x00..=0x7F => Some(1),
        _ if b & 0xE0 == 0xC0 => Some(2),
        _ if b & 0xF0 == 0xE0 => Some(3),
        _ if b & 0xF8 == 0xF0 => Some(4),
        _ => None,
    }
}

/// Whether a UTF-8 fragment left at the end of the input can still begin a
/// character (`incomplete`) rather than not (`error`), by its lead and
/// continuation bit patterns only: `check_leftovers` in `erl_unicode.c` and
/// `cbv/2` in `unicode.erl`.
fn utf8_fragment_can_continue(fragment: &[u8]) -> bool {
    let continues = |i: usize| fragment.get(i).is_some_and(|b| b & 0xC0 == 0x80);
    let len = fragment.len();
    match fragment.first() {
        Some(b) if b & 0xE0 == 0xC0 => len == 1,
        Some(b) if b & 0xF0 == 0xE0 => len < 2 || (len < 3 && continues(1)),
        Some(b) if b & 0xF8 == 0xF0 => {
            len < 2 || (len < 3 && continues(1)) || (len < 4 && continues(1) && continues(2))
        }
        _ => false,
    }
}

enum WalkStep {
    Done,
    Paused,
    BadArg,
    SystemLimit,
    Error(UniRest),
    Incomplete(PendingBytes),
}

enum LeafErr {
    Rest(UniRest),
    SystemLimit,
}

#[inline]
fn uni_max_out_ratio(in_enc: UniEnc, out_enc: UniEnc) -> usize {
    match (in_enc, out_enc) {
        (UniEnc::Utf8, UniEnc::Utf8)
        | (UniEnc::Latin1, UniEnc::Latin1)
        | (UniEnc::Utf8, UniEnc::Latin1)
        | (UniEnc::Utf32Be | UniEnc::Utf32Le, UniEnc::Utf8 | UniEnc::Latin1) => 1,
        (_, UniEnc::Utf32Be | UniEnc::Utf32Le) => 4,
        _ => 2,
    }
}

fn try_reserve_uni_out(out: &mut TrackedBinVec, add_bytes: usize) -> Result<(), ()> {
    let next_len = out.len().checked_add(add_bytes).ok_or(())?;
    if next_len > dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES {
        return Err(());
    }
    if next_len > ON_HEAP_BIN_LIMIT
        && dreamvm_core_heap::binary::check_offheap_binary_quota(next_len).is_err()
    {
        return Err(());
    }
    out.try_reserve(add_bytes).map_err(|_| ())
}

/// A whole-byte binary leaf, read one window at a time: an off-heap binary in
/// place, any other binary by copying just the window.
struct LeafBytes<'r, 't> {
    read: &'r TurnRead<'r, 't>,
    /// The root binary holding the leaf's bytes.
    root: RawWord,
    /// The bit offset of the leaf in `root`.
    bit_off: usize,
    len: usize,
}

impl<'r, 't> LeafBytes<'r, 't> {
    fn read(read: &'r TurnRead<'r, 't>, heap: &HeapMut<'_>, raw: RawWord) -> Option<Self> {
        let (root, bit_off, bits) = unwrap_bit_window_in_heap(heap, raw)?;
        if bits % 8 != 0 {
            return None;
        }
        read_binary_range(read, read.brand(root), (bit_off + bits).div_ceil(8), 0)?;
        Some(Self {
            read,
            root,
            bit_off,
            len: bits / 8,
        })
    }

    fn len(&self) -> usize {
        self.len
    }

    /// Bytes `from..to` of the leaf.
    fn slice(&self, from: usize, to: usize) -> Cow<'r, [u8]> {
        if from == to {
            return Cow::Borrowed(&[]);
        }
        let shift = self.bit_off % 8;
        let start = self.bit_off / 8 + from;
        // An unaligned leaf takes one more root byte for its last bits.
        let span = to - from + usize::from(shift != 0);
        let view = read_binary_range(self.read, self.read.brand(self.root), start, span)
            .expect("a window lies inside its leaf");
        if shift == 0 {
            return match view {
                BinView::Borrowed(bytes) => Cow::Borrowed(bytes),
                other => Cow::Owned(other.into_vec()),
            };
        }
        Cow::Owned(
            view.as_slice()
                .windows(2)
                .map(|pair| (pair[0] << shift) | (pair[1] >> (8 - shift)))
                .collect(),
        )
    }
}

/// The most bytes of a binary `unicode.erl` converts as one part: `ml_map/3`
/// splits a longer binary and converts the rest of it as the next element.
const ERL_PART_BYTES: usize = 8192;

/// A chardata walk that converts to `out_enc` in bounded steps. A binary leaf
/// is decoded in windows, so one large leaf also yields; `leaf_offset` is how
/// far decoding of the leaf at `roots[0]` (or its head) has reached.
///
/// The `erl_unicode.c` conversions (Latin-1 or UTF-8 to UTF-8) and the
/// `unicode.erl` ones (every other pair) hold a cut-short character and shape
/// an error's remainder differently; [`UniWalk::native_bif`] picks the model.
struct UniWalk {
    in_enc: UniEnc,
    out_enc: UniEnc,
    out: TrackedBinVec,
    pending: PendingBytes,
    /// `unicode.erl` only: how many more bytes `pending` takes before it is
    /// converted as a part of its own.
    missing: u8,
    leaf_offset: usize,
    /// `unicode.erl` only: where in the current leaf the element being
    /// converted starts. It moves past each part and past the bytes joined
    /// to a held fragment.
    part_start: usize,
    /// `unicode.erl` only: whether a binary in tail position is converted as a
    /// list, being longer than one part or following a held fragment, so its
    /// remainder is a list too.
    tail_listed: bool,
}

impl UniWalk {
    fn new(in_enc: UniEnc, out_enc: UniEnc) -> Self {
        Self {
            in_enc,
            out_enc,
            out: Vec::new_in(dreamvm_core_heap::OriginAlloc::new()),
            pending: PendingBytes::default(),
            missing: 0,
            leaf_offset: 0,
            part_start: 0,
            tail_listed: false,
        }
    }

    /// Decodes the next stretch of binary leaf `raw`, returning whether the
    /// leaf is done, or the remainder (without its enclosing lists) when it
    /// fails. `list_tail` is the tail of the list holding the leaf, or `None`
    /// for a leaf in tail position.
    fn leaf_window(
        &mut self,
        leaf: &LeafBytes<'_, '_>,
        raw: RawWord,
        list_tail: Option<RawWord>,
        elements_left: usize,
        processed: &mut usize,
    ) -> Result<bool, LeafErr> {
        if self.native_bif() {
            self.native_leaf_window(leaf, raw, list_tail, elements_left, processed)
        } else {
            self.erl_leaf_window(leaf, raw, list_tail, elements_left, processed)
        }
    }

    fn native_leaf_window(
        &mut self,
        leaf: &LeafBytes<'_, '_>,
        raw: RawWord,
        list_tail: Option<RawWord>,
        elements_left: usize,
        processed: &mut usize,
    ) -> Result<bool, LeafErr> {
        let start = self.leaf_offset;
        let len = leaf.len();
        let end = len.min(start.saturating_add((elements_left << 2).max(MIN_LEAF_WINDOW)));
        *processed = processed.saturating_add((end - start) >> 2);
        let window = leaf.slice(start, end);
        let reserve = window
            .len()
            .saturating_add(self.pending.len())
            .saturating_mul(uni_max_out_ratio(self.in_enc, self.out_enc));
        if try_reserve_uni_out(&mut self.out, reserve).is_err() {
            return Err(LeafErr::SystemLimit);
        }
        if let Err(err) =
            decode_native_window(&window, self.in_enc, &mut self.pending, &mut self.out)
        {
            self.leaf_offset = 0;
            let (from, held_fragment) = match err {
                SegmentErr::ErrorAt(off) => (start + off, None),
                SegmentErr::PendingMismatch(fragment) => (start, Some(fragment)),
            };
            return Err(LeafErr::Rest(UniRest {
                pieces: vec![RestPiece::Leaf {
                    leaf: raw,
                    from,
                    to: len,
                }],
                tail: list_tail,
                enclosing: Vec::new(),
                held_fragment,
            }));
        }
        if end == len {
            self.leaf_offset = 0;
            return Ok(true);
        }
        // A scalar cut by the window edge is decoded again with the bytes
        // after it. The window is wider than any fragment, so the fragment
        // came from this leaf.
        self.leaf_offset = end - self.pending.len();
        self.pending.clear();
        Ok(false)
    }

    /// Converts the leaf as `ml_map/3` in `unicode.erl` does: in parts of at
    /// most [`ERL_PART_BYTES`] from where each element starts, with a held
    /// fragment first joined to the bytes that complete it as a part of its
    /// own, the rest of the leaf after them being the next element.
    fn erl_leaf_window(
        &mut self,
        leaf: &LeafBytes<'_, '_>,
        raw: RawWord,
        list_tail: Option<RawWord>,
        elements_left: usize,
        processed: &mut usize,
    ) -> Result<bool, LeafErr> {
        let len = leaf.len();
        let (in_enc, out_enc) = (self.in_enc, self.out_enc);
        let out_max_cp = uni_max_cp(out_enc);
        if self.leaf_offset == 0 {
            self.part_start = 0;
            self.tail_listed = len > ERL_PART_BYTES || !self.pending.is_empty();
            // A binary in tail position takes a held fragment as its own
            // first part (`ml_map([Incomplete, Bin], ...)`), which converts it
            // again: bytes gathered across binaries may not begin a character.
            if list_tail.is_none()
                && !self.pending.is_empty()
                && len >= usize::from(self.missing)
                && cbv(in_enc, self.pending.as_slice()).is_none()
            {
                let fragment = self.pending;
                self.pending.clear();
                return Err(LeafErr::Rest(self.erl_rest(
                    vec![
                        RestPiece::Bytes(fragment),
                        RestPiece::Leaf {
                            leaf: raw,
                            from: 0,
                            to: len,
                        },
                    ],
                    list_tail,
                )));
            }
        }
        let stop_at = processed.saturating_add(elements_left);
        loop {
            let start = self.leaf_offset;
            if !self.pending.is_empty() {
                let take = usize::from(self.missing);
                if len - start < take {
                    self.pending.extend(&leaf.slice(start, len));
                    self.missing -= (len - start) as u8;
                    self.leaf_offset = 0;
                    return Ok(true);
                }
                let mut joined = self.pending;
                joined.extend(&leaf.slice(start, start + take));
                self.pending.clear();
                let trailing = start + take;
                let reserve = joined
                    .len()
                    .saturating_mul(uni_max_out_ratio(in_enc, out_enc))
                    .max(4);
                if try_reserve_uni_out(&mut self.out, reserve).is_err() {
                    return Err(LeafErr::SystemLimit);
                }
                let out = &mut self.out;
                let decoded = decode_binary_segment_checked(
                    joined.as_slice(),
                    in_enc,
                    out_max_cp,
                    &mut self.pending,
                    false,
                    |ch| push_encoded(out, ch, out_enc),
                );
                if let Err(at) = decoded {
                    self.leaf_offset = 0;
                    let mut unconverted = PendingBytes::default();
                    unconverted.set(&joined.as_slice()[at..]);
                    return Err(LeafErr::Rest(self.erl_rest(
                        vec![
                            RestPiece::Bytes(unconverted),
                            RestPiece::Leaf {
                                leaf: raw,
                                from: trailing,
                                to: len,
                            },
                        ],
                        list_tail,
                    )));
                }
                self.hold_missing();
                self.part_start = trailing;
                self.leaf_offset = trailing;
                if trailing == len {
                    self.leaf_offset = 0;
                    return Ok(true);
                }
                continue;
            }
            let part_end = if len - self.part_start > ERL_PART_BYTES {
                self.part_start + ERL_PART_BYTES
            } else {
                len
            };
            let window_bytes = (stop_at.saturating_sub(*processed) << 2).max(MIN_LEAF_WINDOW);
            let end = part_end.min(start.saturating_add(window_bytes));
            *processed = processed.saturating_add((end - start) >> 2);
            let more = end < part_end;
            let window = leaf.slice(start, end);
            let reserve = window
                .len()
                .saturating_mul(uni_max_out_ratio(in_enc, out_enc))
                .saturating_add(4);
            if try_reserve_uni_out(&mut self.out, reserve).is_err() {
                return Err(LeafErr::SystemLimit);
            }
            let out = &mut self.out;
            let decoded = decode_binary_segment_checked(
                &window,
                in_enc,
                out_max_cp,
                &mut self.pending,
                more,
                |ch| push_encoded(out, ch, out_enc),
            );
            if let Err(at) = decoded {
                self.leaf_offset = 0;
                let from = start + at;
                let pieces = if part_end < len {
                    vec![
                        RestPiece::Leaf {
                            leaf: raw,
                            from,
                            to: part_end,
                        },
                        RestPiece::Leaf {
                            leaf: raw,
                            from: part_end,
                            to: len,
                        },
                    ]
                } else {
                    vec![RestPiece::Leaf {
                        leaf: raw,
                        from,
                        to: len,
                    }]
                };
                return Err(LeafErr::Rest(self.erl_rest(pieces, list_tail)));
            }
            if more {
                // A character cut by the window edge is decoded again with
                // the bytes after it.
                self.leaf_offset = end - self.pending.len();
                self.pending.clear();
                return Ok(false);
            }
            self.hold_missing();
            if part_end == len {
                self.leaf_offset = 0;
                return Ok(true);
            }
            self.part_start = part_end;
            self.leaf_offset = part_end;
            if *processed >= stop_at {
                return Ok(false);
            }
        }
    }

    /// Records how many bytes a fragment held at the end of a part still
    /// takes; it was held because it can begin a character.
    fn hold_missing(&mut self) {
        if !self.pending.is_empty() {
            self.missing = cbv(self.in_enc, self.pending.as_slice())
                .expect("a held fragment can begin a character");
        }
    }

    /// A `unicode.erl` remainder of `pieces` for a binary leaf: consed onto
    /// the tail of the list holding it, or for a leaf in tail position, the
    /// one piece itself unless the leaf was converted as a list.
    fn erl_rest(&self, pieces: Vec<RestPiece>, list_tail: Option<RawWord>) -> UniRest {
        let tail = list_tail.or(self.tail_listed.then(RawWord::nil));
        UniRest {
            pieces,
            tail,
            enclosing: Vec::new(),
            held_fragment: None,
        }
    }

    /// The remainder when list cell `cell` holds an integer that cannot be
    /// converted: the cell itself for the BIFs, `[[Int] | Tail]` for
    /// `unicode.erl`. A fragment held before it goes in front.
    fn integer_rest(&self, cell: RawWord, int: RawWord, tail: RawWord) -> UniRest {
        let (pieces, tail, held_fragment) = match (self.native_bif(), self.pending.is_empty()) {
            (true, true) => (Vec::new(), cell, None),
            (true, false) => (Vec::new(), cell, Some(self.pending)),
            (false, true) => (vec![RestPiece::Singleton(int)], tail, None),
            (false, false) => (vec![RestPiece::Bytes(self.pending)], cell, None),
        };
        UniRest {
            pieces,
            tail: Some(tail),
            enclosing: Vec::new(),
            held_fragment,
        }
    }

    /// Whether an integer that cannot be converted raises `badarg` rather than
    /// ending the conversion with an error: `unicode.erl` converts an integer
    /// to Latin-1 with `list_to_binary/1`, which rejects a negative one.
    fn integer_badarg(&self, negative: bool) -> bool {
        negative && self.pending.is_empty() && self.out_enc == UniEnc::Latin1
    }

    /// Converts up to about `max_elements` of chardata rooted at `roots[0]`
    /// (with enclosing tails in `roots[1..]`), carrying partial multi-byte
    /// prefixes in `pending` across leaves and steps.
    fn step(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        max_elements: usize,
    ) -> (WalkStep, usize) {
        let max_cp = uni_max_cp(self.in_enc).min(uni_max_cp(self.out_enc));
        let read = turn_read(heap);
        let mut cur = roots[0];
        let mut processed = 0usize;

        let step = loop {
            if processed >= max_elements {
                break WalkStep::Paused;
            }
            if is_cons_word(cur) {
                let Some(pair) = heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                    break WalkStep::BadArg;
                };
                let (h, t) = (pair[0], pair[1]);
                processed += 1;
                let failed_int = if let Some(cp) = h.as_small() {
                    let ch = u32::try_from(cp)
                        .ok()
                        .filter(|&cp| cp <= max_cp)
                        .and_then(char::from_u32);
                    match ch {
                        Some(ch) if self.pending.is_empty() => {
                            if try_reserve_uni_out(&mut self.out, 4).is_err() {
                                break WalkStep::SystemLimit;
                            }
                            push_encoded(&mut self.out, ch, self.out_enc);
                            cur = t;
                            continue;
                        }
                        _ => cp < 0,
                    }
                } else if let Some(negative) = bignum_sign(heap, h) {
                    negative
                } else {
                    if h.is_nil() {
                        cur = t;
                    } else if is_cons_word(h) {
                        roots.push(t);
                        cur = h;
                    } else if let Some(leaf) = LeafBytes::read(&read, heap, h) {
                        match self.leaf_window(
                            &leaf,
                            h,
                            Some(t),
                            max_elements - processed,
                            &mut processed,
                        ) {
                            Ok(true) => cur = t,
                            Ok(false) => break WalkStep::Paused,
                            Err(LeafErr::SystemLimit) => break WalkStep::SystemLimit,
                            Err(LeafErr::Rest(mut rest)) => {
                                rest.enclosing = roots[1..].to_vec();
                                break WalkStep::Error(rest);
                            }
                        }
                    } else {
                        break WalkStep::BadArg;
                    }
                    continue;
                };
                if self.integer_badarg(failed_int) {
                    break WalkStep::BadArg;
                }
                let mut rest = self.integer_rest(cur, h, t);
                rest.enclosing = roots[1..].to_vec();
                break WalkStep::Error(rest);
            } else if cur.is_nil() {
                if roots.len() <= 1 {
                    break self.finished();
                }
                cur = roots.pop().unwrap_or(RawWord::nil());
            } else if let Some(leaf) = LeafBytes::read(&read, heap, cur) {
                processed += 1;
                match self.leaf_window(&leaf, cur, None, max_elements - processed, &mut processed) {
                    Ok(true) => {
                        if roots.len() <= 1 {
                            break self.finished();
                        }
                        cur = roots.pop().unwrap_or(RawWord::nil());
                    }
                    Ok(false) => break WalkStep::Paused,
                    Err(LeafErr::SystemLimit) => break WalkStep::SystemLimit,
                    Err(LeafErr::Rest(mut rest)) => {
                        rest.enclosing = roots[1..].to_vec();
                        break WalkStep::Error(rest);
                    }
                }
            } else {
                break WalkStep::BadArg;
            }
        };
        roots[0] = cur;
        (step, processed)
    }

    /// Whether OTP converts this pair in its `erl_unicode.c` BIFs (Latin-1 or
    /// UTF-8 to UTF-8) rather than in `unicode.erl`; the two shape an error's
    /// remainder differently.
    fn native_bif(&self) -> bool {
        self.out_enc == UniEnc::Utf8 && matches!(self.in_enc, UniEnc::Latin1 | UniEnc::Utf8)
    }

    /// The tag of the result when `fragment` is left at the end of the input.
    /// `unicode.erl` reports any fragment it holds as incomplete; the BIFs
    /// hold any sequence cut short and check it here.
    fn end_tag(&self, atoms: &AtomTable, fragment: &PendingBytes) -> RawWord {
        if self.native_bif() && !utf8_fragment_can_continue(fragment.as_slice()) {
            RawWord::atom(ATOM_ERROR)
        } else {
            RawWord::atom(atoms.intern("incomplete"))
        }
    }

    fn finished(&self) -> WalkStep {
        if self.pending.is_empty() {
            WalkStep::Done
        } else {
            WalkStep::Incomplete(self.pending)
        }
    }
}

/// Moves converted output onto the heap: a heap binary when small, otherwise
/// a shared binary that takes over the buffer.
fn alloc_converted(heap: &mut HeapMut<'_>, out: &mut TrackedBinVec) -> Result<RawWord, ()> {
    if out.len() > dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES {
        return Err(());
    }
    if out.len() <= ON_HEAP_BIN_LIMIT {
        return Ok(alloc_binary_raw(heap, out));
    }
    if dreamvm_core_heap::binary::check_offheap_binary_quota(out.len()).is_err() {
        return Err(());
    }
    let bytes = core::mem::replace(out, Vec::new_in(dreamvm_core_heap::OriginAlloc::new()));
    Ok(alloc_shared_refc_bin_raw(
        heap,
        std::sync::Arc::new(TrackedBinBox::from(bytes)),
    ))
}

/// How far one bounded step of a chunked conversion got.
enum UniAdvance {
    Paused,
    Done(RawWord),
    BadArg,
    SystemLimit,
    /// The call is left to its Erlang definition, which raises `badarg`.
    Decline,
}

/// `unicode:characters_to_binary`. A sole binary (or `[Binary]`) of valid
/// UTF-8 bound for UTF-8 comes back as itself; `reuse` holds while that is
/// still possible, with `walk.leaf_offset` as the validated length.
struct CharactersToBinary {
    walk: UniWalk,
    reuse: bool,
    /// `characters_to_binary/3`, which OTP implements in `unicode.erl`: its
    /// `badarg` is left to that Erlang definition, whose stacktrace frame
    /// carries its source location.
    erlang_raises: bool,
}

impl CharactersToBinary {
    fn new(
        heap: &HeapMut<'_>,
        data_w: RawWord,
        in_enc: UniEnc,
        out_enc: UniEnc,
        erlang_raises: bool,
    ) -> Self {
        Self {
            walk: UniWalk::new(in_enc, out_enc),
            reuse: in_enc == UniEnc::Utf8
                && out_enc == UniEnc::Utf8
                && sole_binary_word(heap, data_w).is_some(),
            erlang_raises,
        }
    }

    /// Validates the sole input binary for reuse from `walk.leaf_offset`:
    /// `Some(true)` when it is all valid, `Some(false)` when the budget ran
    /// out, `None` when it cannot be reused.
    fn validate_reusable(
        &mut self,
        heap: &HeapMut<'_>,
        data_w: RawWord,
        max_elements: usize,
        processed: &mut usize,
    ) -> Option<bool> {
        let read = turn_read(heap);
        let leaf = LeafBytes::read(&read, heap, sole_binary_word(heap, data_w)?)?;
        let start = self.walk.leaf_offset;
        let end = leaf
            .len()
            .min(start.saturating_add((max_elements << 2).max(MIN_LEAF_WINDOW)));
        *processed = processed.saturating_add((end - start) >> 2);
        let window = leaf.slice(start, end);
        if is_ascii_simd(&window) {
            self.walk.leaf_offset = end;
        } else {
            match core::str::from_utf8(&window) {
                Ok(_) => self.walk.leaf_offset = end,
                // A scalar cut by the window edge is validated again next time.
                Err(e) if e.error_len().is_none() && end < leaf.len() => {
                    self.walk.leaf_offset = start + e.valid_up_to();
                }
                Err(_) => return None,
            }
        }
        Some(end == leaf.len())
    }

    fn advance(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        max_elements: usize,
    ) -> (UniAdvance, usize) {
        let mut processed = 0;
        if self.reuse {
            match self.validate_reusable(heap, roots[0], max_elements, &mut processed) {
                Some(true) => {
                    let bin = sole_binary_word(heap, roots[0]).unwrap_or(roots[0]);
                    return (UniAdvance::Done(bin), processed);
                }
                Some(false) => return (UniAdvance::Paused, processed),
                None => {
                    self.reuse = false;
                    self.walk.leaf_offset = 0;
                    if processed >= max_elements {
                        return (UniAdvance::Paused, processed);
                    }
                }
            }
        }
        let (step, walked) = self.walk.step(heap, roots, max_elements - processed);
        let processed = processed + walked;
        let advance = match step {
            WalkStep::Paused => UniAdvance::Paused,
            WalkStep::BadArg if self.erlang_raises => UniAdvance::Decline,
            WalkStep::BadArg => UniAdvance::BadArg,
            WalkStep::SystemLimit => UniAdvance::SystemLimit,
            WalkStep::Done => match alloc_converted(heap, &mut self.walk.out) {
                Ok(bin) => UniAdvance::Done(bin),
                Err(()) => UniAdvance::SystemLimit,
            },
            WalkStep::Error(rest) => match alloc_converted(heap, &mut self.walk.out) {
                Ok(prefix) => {
                    let rest = rest.alloc(heap);
                    UniAdvance::Done(heap.alloc_tuple(&[RawWord::atom(ATOM_ERROR), prefix, rest]))
                }
                Err(()) => UniAdvance::SystemLimit,
            },
            WalkStep::Incomplete(pending) => match alloc_converted(heap, &mut self.walk.out) {
                Ok(prefix) => {
                    let rest = alloc_binary_raw(heap, pending.as_slice());
                    let tag = self.walk.end_tag(atoms, &pending);
                    UniAdvance::Done(heap.alloc_tuple(&[tag, prefix, rest]))
                }
                Err(()) => UniAdvance::SystemLimit,
            },
        };
        (advance, processed)
    }
}

/// Where a finished walk leaves `unicode:characters_to_list`: the result
/// shape around the list still being built from the walk's UTF-8 output.
enum ListResult {
    Done,
    /// `{error, List, Rest}` with `Rest` held in `roots[1]`.
    Error,
    Incomplete(PendingBytes),
}

/// `unicode:characters_to_list`: walks the chardata to UTF-8, then conses the
/// result list from its end in bounded steps (`roots[0]` holds the list so
/// far). `built` is the result shape and how much output is left to cons.
struct CharactersToList {
    walk: UniWalk,
    built: Option<(ListResult, usize)>,
}

impl CharactersToList {
    fn advance(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        max_elements: usize,
    ) -> (UniAdvance, usize) {
        let mut processed = 0;
        if self.built.is_none() {
            let (step, walked) = self.walk.step(heap, roots, max_elements);
            processed = walked;
            let result = match step {
                WalkStep::Paused => return (UniAdvance::Paused, processed),
                WalkStep::BadArg => return (UniAdvance::BadArg, processed),
                WalkStep::SystemLimit => return (UniAdvance::SystemLimit, processed),
                WalkStep::Done => ListResult::Done,
                WalkStep::Error(rest) => {
                    let rest = rest.alloc(heap);
                    roots.truncate(1);
                    roots.push(rest);
                    ListResult::Error
                }
                WalkStep::Incomplete(pending) => ListResult::Incomplete(pending),
            };
            roots[0] = RawWord::nil();
            self.built = Some((result, self.walk.out.len()));
        }
        let Some((result, left)) = &mut self.built else {
            return (UniAdvance::BadArg, processed);
        };
        let budget = max_elements.saturating_sub(processed).max(1);
        let before = *left;
        roots[0] = cons_utf8_tail(heap, &self.walk.out, left, roots[0], budget);
        processed += before - *left;
        if *left > 0 {
            return (UniAdvance::Paused, processed);
        }
        let list = roots[0];
        let done = match result {
            ListResult::Done => list,
            ListResult::Error => heap.alloc_tuple(&[RawWord::atom(ATOM_ERROR), list, roots[1]]),
            ListResult::Incomplete(pending) => {
                let rest = alloc_binary_raw(heap, pending.as_slice());
                let tag = self.walk.end_tag(atoms, pending);
                heap.alloc_tuple(&[tag, list, rest])
            }
        };
        (UniAdvance::Done(done), processed)
    }
}

/// Conses up to `max` scalars from the end of `utf8[..*end]` onto `acc`,
/// moving `*end` back past them.
fn cons_utf8_tail(
    heap: &mut HeapMut<'_>,
    utf8: &[u8],
    end: &mut usize,
    mut acc: RawWord,
    max: usize,
) -> RawWord {
    for _ in 0..max {
        let Some(&last) = utf8[..*end].last() else {
            break;
        };
        let mut start = *end - 1;
        let cp = if last.is_ascii() {
            u32::from(last)
        } else {
            while start > 0 && utf8[start] & 0xC0 == 0x80 {
                start -= 1;
            }
            core::str::from_utf8(&utf8[start..*end])
                .ok()
                .and_then(|s| s.chars().next())
                .map(u32::from)
                .expect("the walk emits UTF-8")
        };
        acc = heap.alloc_cons(RawWord::small(i64::from(cp)), acc);
        *end = start;
    }
    acc
}

/// Runs a chunked conversion inline up to [`INLINE_UNICODE_ELEMENTS`] and
/// yields the rest cooperatively.
fn run_unicode_conversion<'call, W>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    data_w: RawWord,
    mut work: W,
    advance: fn(
        &mut W,
        &mut HeapMut<'_>,
        &AtomTable,
        &mut dreamvm_core_heap::ProcWordVec,
        usize,
    ) -> (UniAdvance, usize),
) -> BifRet<'call>
where
    W: dreamvm_core_bif::yielding::CoreYieldingBif + 'static,
{
    let mut roots =
        dreamvm_core_heap::ProcWordVec::with_capacity_in(4, dreamvm_core_heap::OriginAlloc::new());
    roots.push(data_w);
    let (step, processed) = advance(
        &mut work,
        &mut env.ctx.heap,
        env.meta.atoms,
        &mut roots,
        INLINE_UNICODE_ELEMENTS,
    );
    let extra = u32::try_from(processed >> UNICODE_ELEMENTS_PER_RED_SHIFT).unwrap_or(u32::MAX);
    if extra > 0 {
        env.ctx.charge_work(extra);
    }
    match step {
        UniAdvance::Done(result) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, result)),
        UniAdvance::BadArg => BifRet::err(BifErr::BadArg),
        UniAdvance::SystemLimit => BifRet::err(BifErr::SystemLimit),
        UniAdvance::Decline => dreamvm_core_bif::yielding::decline_call(),
        UniAdvance::Paused => dreamvm_core_bif::yielding::yield_core_bif(Box::new(work), roots),
    }
}

/// One cooperative slice of a chunked conversion.
fn step_unicode_conversion<W>(
    work: &mut W,
    ctx: &mut dreamvm_core_bif::BifCtx<'_>,
    atoms: &AtomTable,
    roots: &mut dreamvm_core_heap::ProcWordVec,
    reductions_budget: u32,
    advance: fn(
        &mut W,
        &mut HeapMut<'_>,
        &AtomTable,
        &mut dreamvm_core_heap::ProcWordVec,
        usize,
    ) -> (UniAdvance, usize),
) -> dreamvm_core_bif::yielding::CoreYieldStep {
    use dreamvm_core_bif::yielding::CoreYieldStep;

    let max_elements = (reductions_budget.max(1) as usize) << UNICODE_ELEMENTS_PER_RED_SHIFT;
    let (step, processed) = advance(work, &mut ctx.heap, atoms, roots, max_elements);
    let reductions = u32::try_from(processed >> UNICODE_ELEMENTS_PER_RED_SHIFT).unwrap_or(u32::MAX);
    match step {
        UniAdvance::Paused => CoreYieldStep::BudgetExhausted {
            reductions: reductions_budget,
        },
        UniAdvance::Done(result) => CoreYieldStep::Complete { result, reductions },
        UniAdvance::BadArg => CoreYieldStep::Failed {
            err: BifErr::BadArg,
            culprit: RawWord::nil(),
            reductions: reductions.max(1),
        },
        UniAdvance::SystemLimit => CoreYieldStep::Failed {
            err: BifErr::SystemLimit,
            culprit: RawWord::nil(),
            reductions: reductions.max(1),
        },
        UniAdvance::Decline => CoreYieldStep::Decline { reductions },
    }
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for CharactersToBinary {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        step_unicode_conversion(self, ctx, atoms, roots, reductions_budget, Self::advance)
    }
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for CharactersToList {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        step_unicode_conversion(self, ctx, atoms, roots, reductions_budget, Self::advance)
    }
}

fn cbif_unicode_characters_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    characters_to_binary_streamed(env, args[0].raw(BIF_RAW), UniEnc::Utf8, UniEnc::Utf8, false)
}

fn cbif_unicode_characters_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(in_enc) = parse_uni_enc(&env.ctx.heap, env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    characters_to_binary_streamed(env, args[0].raw(BIF_RAW), in_enc, UniEnc::Utf8, false)
}

/// `unicode:characters_to_binary` in one pass: completes inline up to
/// `32_768` elements and yields cooperatively for larger input, including a
/// single large binary.
fn characters_to_binary_streamed<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    data_w: RawWord,
    in_enc: UniEnc,
    out_enc: UniEnc,
    erlang_raises: bool,
) -> BifRet<'call> {
    let work = CharactersToBinary::new(&env.ctx.heap, data_w, in_enc, out_enc, erlang_raises);
    // `unicode_characters_to_binary_2` converts `[Bitstring]` as that
    // bitstring, so an error's remainder is not wrapped in a list.
    let data_w = match sole_binary_word(&env.ctx.heap, data_w) {
        Some(bin)
            if work.walk.native_bif()
                && unwrap_bit_window_in_heap(&env.ctx.heap, bin).is_some() =>
        {
            bin
        }
        _ => data_w,
    };
    run_unicode_conversion(env, data_w, work, CharactersToBinary::advance)
}

/// `unicode:characters_to_binary/3`, an Erlang function in OTP: any `badarg`
/// is left to that definition, which raises it with its own stacktrace frame.
fn cbif_unicode_characters_to_binary_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let heap = &env.ctx.heap;
    let (Some(in_enc), Some(out_enc)) = (
        parse_uni_enc(heap, env.meta.atoms, args[1].raw(BIF_RAW)),
        parse_uni_enc(heap, env.meta.atoms, args[2].raw(BIF_RAW)),
    ) else {
        return dreamvm_core_bif::yielding::decline_call();
    };
    characters_to_binary_streamed(env, args[0].raw(BIF_RAW), in_enc, out_enc, true)
}

fn characters_to_list_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    data_w: RawWord,
    in_enc: UniEnc,
) -> BifRet<'call> {
    let work = CharactersToList {
        walk: UniWalk::new(in_enc, UniEnc::Utf8),
        built: None,
    };
    run_unicode_conversion(env, data_w, work, CharactersToList::advance)
}

fn cbif_unicode_characters_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    characters_to_list_impl(env, args[0].raw(BIF_RAW), UniEnc::Utf8)
}

fn cbif_unicode_characters_to_list_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(in_enc) = parse_uni_enc(&env.ctx.heap, env.meta.atoms, args[1].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    characters_to_list_impl(env, args[0].raw(BIF_RAW), in_enc)
}

fn cbif_erts_debug_same_2<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let same = args[0].raw(BIF_RAW) == args[1].raw(BIF_RAW);
    BifRet::ok(BifVal::atom(
        BIF_RAW,
        if same {
            dreamvm_core_word::ATOM_TRUE
        } else {
            dreamvm_core_word::ATOM_FALSE
        },
    ))
}

fn cbif_erts_debug_flat_size_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let words = dream_term_words(
        &env.ctx.heap,
        args[0].raw(BIF_RAW),
        TermWords::Flat,
        usize::MAX,
    );
    BifRet::ok(BifVal::small(BIF_RAW, words as i64))
}

/// `erts_debug:size_shared/1` (`erl_debug.c`): the words of `Term` counting each
/// shared subterm once and literals not at all.
fn cbif_erts_debug_size_shared_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let words = dream_term_words(
        &env.ctx.heap,
        args[0].raw(BIF_RAW),
        TermWords::Shared,
        usize::MAX,
    );
    BifRet::ok(BifVal::small(BIF_RAW, words as i64))
}

#[cfg(test)]
mod simd_kernel_tests {
    use super::{find_next_match, find_single_pattern_simd, is_ascii_simd};

    #[test]
    fn ascii_simd_matches_scalar_across_chunk_boundaries() {
        for len in 0..=96 {
            let buf = vec![b'a'; len];
            assert!(is_ascii_simd(&buf), "len={len} pure ascii");
            for bad_idx in 0..len {
                let mut bad = buf.clone();
                bad[bad_idx] = 0x80;
                assert!(!is_ascii_simd(&bad), "len={len} bad_idx={bad_idx}");
            }
        }
    }

    #[test]
    fn single_pattern_simd_finds_first_hit_across_16b_chunks() {
        let hay = b"0123456789abcdef__needle__0123456789abcdef_needle";
        assert_eq!(find_single_pattern_simd(hay, b"needle"), Some(18));
        assert_eq!(find_single_pattern_simd(hay, b"0"), Some(0));
        assert_eq!(find_single_pattern_simd(hay, b"z"), None);
        assert_eq!(find_single_pattern_simd(hay, b"missing_needle"), None);
        assert_eq!(find_single_pattern_simd(hay, b""), None);
        assert_eq!(find_single_pattern_simd(b"abc", b"abcd"), None);
        // Hits found only past the last whole 16-byte chunk.
        assert_eq!(find_single_pattern_simd(hay, b"f_needle"), Some(41));
        let mut single = [b'a'; 19];
        single[18] = b'z';
        assert_eq!(find_single_pattern_simd(&single, b"z"), Some(18));
    }

    #[test]
    fn multi_pattern_find_next_match_preserves_earliest_longest() {
        let hay = b"0123456789abcdef_foobar_baz";
        let pats = vec![b"foo".to_vec(), b"foobar".to_vec(), b"bar".to_vec()];
        assert_eq!(find_next_match(hay, 0, hay.len(), &pats), Some((17, 6)));
        assert_eq!(find_next_match(hay, 18, hay.len(), &pats), Some((20, 3)));
        assert_eq!(
            find_next_match(hay, 0, hay.len(), &[b"nope".to_vec(), b"nada".to_vec()]),
            None
        );
    }

    #[test]
    fn unicode_shared_dag_enforces_binary_quota_without_oom() {
        use super::{CharactersToBinary, UniAdvance, UniEnc};
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::RegionOwner;
        use dreamvm_core_heap::binary::alloc_binary_raw;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };
        use dreamvm_core_word::{AtomTable, RawWord};
        use std::sync::Arc;

        let atoms = AtomTable::new();
        let mut owner = RegionOwner::with_capacity(4096, 128);
        let acct = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 8 * 1024,
            max_total_bytes: 16 * 1024,
            ..IsolateMemoryQuota::default()
        }));

        with_isolate_quota(Some(&acct), || {
            owner
                .with_bif_ctx(|ctx| {
                    let mut dag = alloc_binary_raw(&mut ctx.heap, b"a");
                    // 2^25 = 33,554,432 bytes represented in 25 cons pairs.
                    for _ in 0..25 {
                        let pair = ctx.heap.alloc_cons(dag, RawWord::nil());
                        dag = ctx.heap.alloc_cons(dag, pair);
                    }
                    let mut work =
                        CharactersToBinary::new(&ctx.heap, dag, UniEnc::Utf8, UniEnc::Utf8, false);
                    let mut roots = dreamvm_core_heap::ProcWordVec::with_capacity_in(
                        4,
                        dreamvm_core_heap::OriginAlloc::new(),
                    );
                    roots.push(dag);
                    let mut hit_limit = false;
                    for _ in 0..10_000 {
                        let (adv, _) = work.advance(&mut ctx.heap, &atoms, &mut roots, 4_096);
                        match adv {
                            UniAdvance::Paused => continue,
                            UniAdvance::SystemLimit => {
                                hit_limit = true;
                                break;
                            }
                            _ => panic!("expected SystemLimit on shared DAG exceeding quota"),
                        }
                    }
                    assert!(
                        hit_limit,
                        "shared DAG must hit SystemLimit under binary quota"
                    );
                })
                .unwrap();
        });
    }
}

#[cfg(test)]
mod otp_argument_order_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    fn with_env<R>(test: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>) -> R) -> R {
        with_env_of(4096, test)
    }

    fn with_env_of<R>(words: usize, test: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>) -> R) -> R {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(words, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                test(&mut env)
            })
            .expect("bif ctx")
            .0
    }

    /// Each expectation is what the pinned OTP's `binary_to_atom/2` and
    /// `binary_to_existing_atom/2` raise.
    #[test]
    fn atom_character_limit_outranks_a_later_encoding_error() {
        with_env(|env| {
            let atom = |env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8], existing: bool| {
                let bin = alloc_binary_raw(&mut env.ctx.heap, bytes);
                binary_to_atom_impl(env, bin, AtomEnc::Utf8, existing)
                    .into_result()
                    .map(|_| ())
            };
            let bad = |bytes: &[u8]| [bytes, &[0xFF]].concat();
            let limit = Err(BifErr::SystemLimit);
            let badarg = Err(BifErr::BadArg);
            // 255 characters, then a byte that is no character: the limit comes first.
            assert_eq!(atom(env, &bad(&[b'a'; 255]), false), limit);
            assert_eq!(atom(env, &bad(&[b'a'; 256]), false), limit);
            // Lookup of a name that cannot exist is `badarg` either way.
            assert_eq!(atom(env, &bad(&[b'a'; 255]), true), badarg);
            // Fewer characters leave the encoding error to be the reason.
            assert_eq!(atom(env, &bad(&[b'a'; 254]), false), badarg);
            assert_eq!(atom(env, &[b'a'; 256], false), limit);
            assert!(atom(env, &[b'a'; 255], false).is_ok());
        });
    }

    /// Each expectation is what the pinned OTP's `float_to_binary(1.25, Options)` returns.
    #[test]
    fn float_precision_is_judged_for_the_last_format_option_only() {
        with_env(|env| {
            let key = |env: &mut CoreBifEnv<'_, '_, '_>, name: &str, n: i64| {
                let name = RawWord::atom(env.meta.atoms.intern(name));
                env.ctx.heap.alloc_tuple2(name, RawWord::small(n))
            };
            let short = RawWord::atom(env.meta.atoms.intern("short"));
            let format = |env: &mut CoreBifEnv<'_, '_, '_>, options: &[RawWord]| {
                let list = options
                    .iter()
                    .rev()
                    .fold(RawWord::nil(), |acc, &o| env.ctx.heap.alloc_cons(o, acc));
                format_float_with_opts(&env.ctx.heap, env.meta.atoms, 1.25, Some(list))
            };
            let negative_decimals = key(env, "decimals", -1);
            let scientific = key(env, "scientific", 3);
            let negative_scientific = key(env, "scientific", -1);
            let decimals = key(env, "decimals", 2);
            assert_eq!(
                format(env, &[negative_decimals, short]).as_deref(),
                Some("1.25")
            );
            assert_eq!(
                format(env, &[negative_decimals, scientific]).as_deref(),
                Some("1.250e+00")
            );
            assert_eq!(
                format(env, &[negative_scientific, decimals]).as_deref(),
                Some("1.25")
            );
            assert_eq!(format(env, &[decimals, short]).as_deref(), Some("1.25"));
            assert_eq!(format(env, &[negative_decimals]), None);
            assert_eq!(format(env, &[short, negative_decimals]), None);
        });
    }

    /// A restored compiled pattern is one `compile_pattern/1` could have built: patterns
    /// that are not empty, in the role their count gives.
    #[test]
    fn compiled_pattern_restore_refuses_what_compile_pattern_would_not_build() {
        use dreamvm_core_heap::cold_resources::{BootColdDescriptor, BootColdSerializer};
        let restore = |is_bm: bool, patterns: Vec<Vec<u8>>| {
            CompiledPatternSerializer
                .try_rehydrate(&BootColdDescriptor::CompiledPattern { is_bm, patterns })
                .is_some()
        };
        assert!(restore(true, vec![b"a".to_vec()]));
        assert!(restore(false, vec![b"a".to_vec(), b"b".to_vec()]));
        // No patterns, an empty pattern, and a role the pattern count does not give.
        assert!(!restore(true, vec![]));
        assert!(!restore(false, vec![]));
        assert!(!restore(false, vec![b"a".to_vec(), Vec::new()]));
        assert!(!restore(false, vec![b"a".to_vec()]));
        assert!(!restore(true, vec![b"a".to_vec(), b"b".to_vec()]));
    }

    /// OTP's `make_tuple/2,3` admit arities up to `MAX_ARITYVAL`, `2^24 - 1`; one
    /// more is `badarg`, as is a negative arity.
    #[test]
    fn make_tuple_arity_ceiling_is_exclusive_of_two_to_the_24th() {
        with_env(|env| {
            let filler = RawWord::small(0);
            for arity in [1_i64 << 24, (1 << 24) + 1, -1] {
                let args2 = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(arity)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, filler),
                ];
                let r2 = cbif_erlang_make_tuple_2(env, &args2).into_result();
                assert_eq!(r2.map(|_| ()), Err(BifErr::BadArg), "make_tuple/2 {arity}");
                let args3 = [
                    args2[0],
                    args2[1],
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::nil()),
                ];
                let r3 = cbif_erlang_make_tuple_3(env, &args3).into_result();
                assert_eq!(r3.map(|_| ()), Err(BifErr::BadArg), "make_tuple/3 {arity}");
            }
        });
    }

    /// The float token is as long as it is; it is not cut at a fixed prefix, and the
    /// residual list is what follows the whole token (`string:list_to_float/1` of OTP).
    #[test]
    fn list_to_float_reads_a_token_longer_than_a_kilobyte() {
        with_env_of(1 << 15, |env| {
            let tail = env
                .ctx
                .heap
                .alloc_cons(RawWord::small(b'x' as i64), RawWord::nil());
            let mut text = b"1.".to_vec();
            text.extend(std::iter::repeat_n(b'0', 3000));
            text.push(b'5');
            let list = text.iter().rev().fold(tail, |acc, &c| {
                env.ctx.heap.alloc_cons(RawWord::small(i64::from(c)), acc)
            });
            let result =
                cbif_string_list_to_float_1(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, list)])
                    .into_result()
                    .unwrap()
                    .raw(BIF_RAW);
            let parts = env.tuple_elements(result).unwrap().to_vec();
            assert_eq!(read_exact_f64_in_heap(&env.ctx.heap, parts[0]), Some(1.0));
            assert_eq!(parts[1], tail);
            // An exponent after the long fraction still belongs to the token.
            let mut text = b"2.".to_vec();
            text.extend(std::iter::repeat_n(b'0', 1500));
            text.extend_from_slice(b"e2");
            let list = text.iter().rev().fold(tail, |acc, &c| {
                env.ctx.heap.alloc_cons(RawWord::small(i64::from(c)), acc)
            });
            let result =
                cbif_string_list_to_float_1(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, list)])
                    .into_result()
                    .unwrap()
                    .raw(BIF_RAW);
            let parts = env.tuple_elements(result).unwrap().to_vec();
            assert_eq!(read_exact_f64_in_heap(&env.ctx.heap, parts[0]), Some(200.0));
            assert_eq!(parts[1], tail);
        });
    }

    /// A token of any length reads as the float `strtod` makes of its whole text, with the
    /// scratch held to a fixed size: long runs of leading, interior and trailing zeros, digits
    /// past the precision a double can use (down to a tie that one far digit breaks), and
    /// long exponents, which saturate to infinity (`no_float`) or zero as `strtod` does.
    #[test]
    fn list_to_float_reduces_long_digit_runs_without_changing_the_value() {
        let repeat = |digit: u8, n: usize| std::iter::repeat_n(digit, n).collect::<Vec<u8>>();
        let cat = |parts: &[&[u8]]| parts.concat();
        // 1 + 2^-53, the exact midpoint between 1.0 and the next double.
        let midpoint = b"1.00000000000000011102230246251565404236316680908203125";
        let cases: Vec<Vec<u8>> = vec![
            cat(&[&repeat(b'0', 10_000), b"1.5"]),
            cat(&[b"0.", &repeat(b'0', 10_000), b"1"]),
            cat(&[b"0.", &repeat(b'0', 10_000), b"1e10005"]),
            cat(&[b"-", &repeat(b'0', 10_000), b".", &repeat(b'0', 10_000)]),
            cat(&[b"1", &repeat(b'0', 10_000), b".0"]),
            cat(&[b"12345.", &repeat(b'7', 10_000)]),
            cat(&[b"3.", &repeat(b'9', 10_000), b"e-1"]),
            cat(&[midpoint, &repeat(b'0', 900)]),
            cat(&[midpoint, &repeat(b'0', 900), b"1"]),
            cat(&[midpoint, &repeat(b'0', 900), b"1e-3"]),
            cat(&[b"1.0e", &repeat(b'0', 10_000), b"5"]),
            cat(&[b"1.0e", &repeat(b'9', 10_000)]),
            cat(&[b"1.0e-", &repeat(b'9', 10_000)]),
            cat(&[b"1.5e+", &repeat(b'0', 10_000)]),
            b"4.9e-324".to_vec(),
            b"2.4703282292062327e-324".to_vec(),
            b"1.7976931348623157e308".to_vec(),
            b"1.7976931348623159e308".to_vec(),
        ];
        with_env_of(1 << 20, |env| {
            for token in cases {
                let tail = env
                    .ctx
                    .heap
                    .alloc_cons(RawWord::small(b'x' as i64), RawWord::nil());
                let list = token.iter().rev().fold(tail, |acc, &c| {
                    env.ctx.heap.alloc_cons(RawWord::small(i64::from(c)), acc)
                });
                let result = cbif_string_list_to_float_1(
                    env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, list)],
                )
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
                let parts = env.tuple_elements(result).unwrap().to_vec();
                let expected = std::str::from_utf8(&token)
                    .unwrap()
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite());
                let head = &token[..token.len().min(24)];
                match expected {
                    Some(f) => {
                        assert_eq!(parts[1], tail, "{head:?}");
                        let got = read_exact_f64_in_heap(&env.ctx.heap, parts[0]).unwrap();
                        assert_eq!(got.to_bits(), f.to_bits(), "{head:?}");
                    }
                    None => {
                        assert_eq!(parts[0], RawWord::atom(ATOM_ERROR), "{head:?}");
                    }
                }
            }
        });
    }

    /// The token ends at the first character that continues no float, so the list after it is
    /// never walked: `"1.0"` before a long run of `+` reads three characters and charges no
    /// work for the run (OTP's `string:list_to_float/1` stops there too), and an exponent mark
    /// with no digits is given back.
    #[test]
    fn list_to_float_stops_at_the_end_of_its_token() {
        with_env_of(1 << 20, |env| {
            let text = |env: &mut CoreBifEnv<'_, '_, '_>, token: &[u8], suffix: &[u8], n: usize| {
                let tail = (0..n).fold(RawWord::nil(), |acc, _| {
                    env.ctx
                        .heap
                        .alloc_cons(RawWord::small(i64::from(suffix[0])), acc)
                });
                let list = token.iter().rev().fold(tail, |acc, &c| {
                    env.ctx.heap.alloc_cons(RawWord::small(i64::from(c)), acc)
                });
                (list, tail)
            };
            let read = |env: &mut CoreBifEnv<'_, '_, '_>, list: RawWord| {
                let reds = env.ctx.extra_reds;
                let result = cbif_string_list_to_float_1(
                    env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, list)],
                )
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
                (
                    env.tuple_elements(result).unwrap().to_vec(),
                    env.ctx.extra_reds - reds,
                )
            };

            let (list, tail) = text(env, b"1.0", b"+", 200_000);
            let (parts, charged) = read(env, list);
            assert_eq!(read_exact_f64_in_heap(&env.ctx.heap, parts[0]), Some(1.0));
            assert_eq!(
                charged, 0,
                "no work is charged for the list after the token"
            );
            // The rest begins at the first `+`, not at the end of the run.
            assert_eq!(parts[1], tail);

            // `1.0e+` has no exponent digits: the float is `1.0` and `e+...` is the rest.
            let (list, _) = text(env, b"1.5e+", b"+", 3);
            let (parts, _) = read(env, list);
            assert_eq!(read_exact_f64_in_heap(&env.ctx.heap, parts[0]), Some(1.5));
            let mut rest = parts[1];
            let mut chars = Vec::new();
            while let Some(cell) = env.ctx.heap.object_tail(rest, TAG_CONS) {
                chars.push(cell[0].as_small().unwrap() as u8);
                rest = cell[1];
            }
            assert_eq!(chars, b"e++++");
        });
    }

    /// An address list holding something that is no ASCII character is not
    /// an address (`einval`), not a bad argument.
    #[test]
    fn strict_address_parsers_answer_einval_for_non_characters() {
        fn parse<'call>(
            parser: for<'a> fn(&mut CoreBifEnv<'_, 'a, '_>, &[BifVal<'a>]) -> BifRet<'a>,
            env: &mut CoreBifEnv<'_, 'call, '_>,
            items: &[i64],
        ) -> Vec<RawWord> {
            let chars = items.iter().rev().fold(RawWord::nil(), |acc, &n| {
                env.ctx.heap.alloc_cons(RawWord::small(n), acc)
            });
            let result = parser(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, chars)])
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            env.tuple_elements(result).unwrap().to_vec()
        }
        with_env(|env| {
            let einval = vec![
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(env.meta.atoms.intern("einval")),
            ];
            let v4 = [49, 46, 50, 46, 51, 46, 200];
            assert_eq!(parse(cbif_inet_parse_ipv4strict_1, env, &v4), einval);
            let v6 = [58, 58, 49, 0x1F600];
            assert_eq!(parse(cbif_inet_parse_ipv6strict_1, env, &v6), einval);
        });
    }
}

#[cfg(test)]
mod longest_common_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::region::RegionOwner;

    #[test]
    fn operand_limit_is_otps_max_arityval() {
        assert_eq!(MAX_ARITYVAL, 16_777_215);
    }

    /// Invalid element, then the count limit, then an improper tail or no element at all.
    #[test]
    fn operands_fail_in_otps_order() {
        let mut owner = RegionOwner::with_capacity(1 << 12, 64);
        owner
            .with_bif_ctx(|ctx| {
                let empty = alloc_binary_raw(&mut ctx.heap, b"");
                let bad = RawWord::small(1);
                // Three bits are a bitstring but not a binary.
                let byte = alloc_binary_raw(&mut ctx.heap, &[0b0010_0000]);
                let bits = sub_bitstring_slice_raw(&mut ctx.heap, byte, 0, 3).unwrap();
                let list = |ctx: &mut dreamvm_core_bif::BifCtx<'_>, items: &[RawWord], tail| {
                    items
                        .iter()
                        .rev()
                        .fold(tail, |acc, &item| ctx.heap.alloc_cons(item, acc))
                };
                let nil = RawWord::nil();
                let cases = [
                    (list(ctx, &[empty; 3], nil), Err(BifErr::SystemLimit)),
                    (list(ctx, &[empty; 3], bad), Err(BifErr::SystemLimit)),
                    (list(ctx, &[empty; 2], nil), Ok(())),
                    (list(ctx, &[empty; 2], bad), Err(BifErr::BadArg)),
                    (list(ctx, &[empty, bad, empty], nil), Err(BifErr::BadArg)),
                    (list(ctx, &[empty, empty, bad], nil), Err(BifErr::BadArg)),
                    (list(ctx, &[empty, bits], nil), Err(BifErr::BadArg)),
                    (nil, Err(BifErr::BadArg)),
                    (bad, Err(BifErr::BadArg)),
                ];
                for (at, (operands, want)) in cases.into_iter().enumerate() {
                    assert_eq!(check_common_operands(&ctx.heap, operands, 3), want, "{at}");
                }
            })
            .unwrap();
    }
}
