//! Extended Core OTP 29 `erlang`, `lists`, `maps`, and `erts_internal` BIFs (`#![forbid(unsafe_code)]`),
//! returning single-register `BifRet<'call>` (`8 B` in `rax`, `0` `sret` spills) with stack-buffered
//! integer formatting (`[u8; 66]`) and zero-copy `BifCtx::split_young_for_write` list construction.

use core::hint::cold_path;

use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_core_heap::region::{
    HeapMut, TurnRead, compute_key_tuple_flags, pack_bytes_le_into_slice,
};
use dreamvm_core_heap::term_cmp::{map_key_cmp, term_eq_exact};
use dreamvm_core_word::{
    AtomTable, EMPTY_TUPLE_RAW, HDR_FLATMAP, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_KEY_TUPLE,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::registry::{CoreBifEntry, CoreBifEnv};
use crate::{BifCtx, BifErr, BifRet, BifVal};

const MAP_NEXT_CHUNK_SIZE: usize = 32;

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
        module: "lists",
        name: "seq",
        arity: 2,
        func: cbif_lists_seq_2,
    },
    CoreBifEntry {
        module: "lists",
        name: "seq",
        arity: 3,
        func: cbif_lists_seq_3,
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
// Integer <-> Binary / List Conversions (Stack `[u8; 66]`, 0 `Vec` Allocs)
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
        pack_bytes_le_into_slice(&mut dst[1..], bytes);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_heap_bin(bytes)
}

#[inline(always)]
fn format_i64_base10(val: i64, buf: &mut [u8; 66]) -> &[u8] {
    let neg = val < 0;
    let mut mag: u64 = val.unsigned_abs();
    let mut pos = buf.len();
    if mag == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while mag > 0 {
            pos -= 1;
            buf[pos] = b'0' + ((mag % 10) as u8);
            mag /= 10;
        }
        if neg {
            pos -= 1;
            buf[pos] = b'-';
        }
    }
    &buf[pos..]
}

#[inline(always)]
fn format_i64_base(val: i64, base: u32, buf: &mut [u8; 66]) -> &[u8] {
    const DIGITS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let neg = val < 0;
    let mut mag: u64 = val.unsigned_abs();
    let mut pos = buf.len();
    if mag == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        let b = base as u64;
        while mag > 0 {
            pos -= 1;
            buf[pos] = DIGITS[(mag % b) as usize];
            mag /= b;
        }
        if neg {
            pos -= 1;
            buf[pos] = b'-';
        }
    }
    &buf[pos..]
}

/// `erlang:integer_to_binary/1` — base-10 stack `[u8; 66]` formatter returning `BifRet<'call>`
/// in `rax` (`0` `sret` spills, `0` `Vec` heap allocations).
#[inline(never)]
pub fn bif_integer_to_binary_10<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(val) = int_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut buf = [0u8; 66];
    let formatted = format_i64_base10(val, &mut buf);
    let bin = alloc_small_heap_bin_raw(&mut ctx.heap, formatted);
    BifRet::ok(BifVal::from_raw_unchecked_call(bin))
}

/// `erlang:integer_to_binary/2` — bases `2..=36`, zero-`Vec` stack `[u8; 66]` buffer.
pub fn bif_integer_to_binary<'call>(
    ctx: &mut BifCtx<'call>,
    int_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let (Some(val), Some(base)) = (int_val.as_small(), base_val.as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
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
        return BifRet::err(BifErr::BadArg);
    };
    let mut buf = [0u8; 66];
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
    let (Some(val), Some(base)) = (int_val.as_small(), base_val.as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let mut buf = [0u8; 66];
    let formatted = format_i64_base(val, base as u32, &mut buf);
    BifRet::ok(BifVal::from_raw_unchecked_call(build_byte_list_raw(
        &mut ctx.heap,
        formatted,
    )))
}

fn parse_integer_bytes(bytes: &[u8], base: i64) -> Result<RawWord, BifErr> {
    if !(2..=36).contains(&base) || bytes.is_empty() {
        return Err(BifErr::BadArg);
    }
    let (neg, digits) = match bytes[0] {
        b'+' => (false, &bytes[1..]),
        b'-' => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    if digits.is_empty() {
        return Err(BifErr::BadArg);
    }

    let base_u = base as u64;
    let limit: u64 = if neg { 1u64 << 60 } else { (1u64 << 60) - 1 };
    let mut mag: u64 = 0;
    let mut overflowed = false;

    for &b in digits {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u64,
            b'a'..=b'z' => (b - b'a' + 10) as u64,
            b'A'..=b'Z' => (b - b'A' + 10) as u64,
            _ => return Err(BifErr::BadArg),
        };
        if d >= base_u {
            return Err(BifErr::BadArg);
        }
        if !overflowed {
            match mag.checked_mul(base_u).and_then(|m| m.checked_add(d)) {
                Some(next) if next <= limit => mag = next,
                _ => overflowed = true,
            }
        }
    }

    if overflowed {
        return Err(BifErr::SystemLimit);
    }

    let signed = if neg {
        (-(mag as i128)) as i64
    } else {
        mag as i64
    };
    Ok(RawWord::small(signed))
}

/// `erlang:binary_to_integer/1`
#[inline]
pub fn bif_binary_to_integer<'call>(ctx: &BifCtx<'call>, bin_val: BifVal<'call>) -> BifRet<'call> {
    bif_binary_to_integer_base(ctx, bin_val, BifVal::small(10))
}

/// `erlang:binary_to_integer/2`
pub fn bif_binary_to_integer_base<'call>(
    ctx: &BifCtx<'call>,
    bin_val: BifVal<'call>,
    base_val: BifVal<'call>,
) -> BifRet<'call> {
    let Some(base) = base_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(2..=36).contains(&base) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, bin_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match parse_integer_bytes(bytes.as_slice(), base) {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Err(e) => BifRet::err(e),
    }
}

/// `erlang:list_to_integer/1`
#[inline]
pub fn bif_list_to_integer<'call>(ctx: &BifCtx<'call>, list_val: BifVal<'call>) -> BifRet<'call> {
    bif_list_to_integer_base(ctx, list_val, BifVal::small(10))
}

/// `erlang:list_to_integer/2`
pub fn bif_list_to_integer_base<'call>(
    ctx: &BifCtx<'call>,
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
        } else if stack_len < stack_buf.len() {
            stack_buf[stack_len] = b;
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
        None => &stack_buf[..stack_len],
    };
    match parse_integer_bytes(slice, base) {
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
            for (i, &elem) in elems.iter().enumerate() {
                dst[i * 2] = elem;
                dst[i * 2 + 1] = if i + 1 < arity {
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
        } else if stack_len < stack_elems.len() {
            stack_elems[stack_len] = elem;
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
        None => &stack_elems[..stack_len],
    };
    let tup = ctx.heap.alloc_tuple(slice);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

/// `erlang:binary_to_list/1`
pub fn bif_binary_to_list<'call>(ctx: &mut BifCtx<'call>, bin_val: BifVal<'call>) -> BifRet<'call> {
    let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, bin_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let list = match bytes {
        BinBytes::Inline { buf, len } => build_byte_list_raw(&mut ctx.heap, &buf[..len as usize]),
        BinBytes::Owned(v) => build_byte_list_raw(&mut ctx.heap, &v),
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
    let Some(bytes) = read_aligned_bin_in_heap(&ctx.heap, bin_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let slice = bytes.as_slice();
    if start < 1 || stop < start || (stop as usize) > slice.len() {
        return BifRet::err(BifErr::BadArg);
    }
    let sub = &slice[(start as usize) - 1..(stop as usize)];
    let list = build_byte_list_raw(&mut ctx.heap, sub);
    BifRet::ok(BifVal::from_raw_unchecked_call(list))
}

/// `erlang:iolist_size/1`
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
    let mut stack = vec![root];
    while let Some(mut cur) = stack.pop() {
        while is_cons_word(cur) {
            let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let head = pair[0];
            let tail = pair[1];
            if !tail.is_nil() {
                if is_cons_word(tail) {
                    stack.push(tail);
                } else if let Some(len) = aligned_binary_byte_len(&ctx.heap, tail) {
                    total += len as u128;
                } else {
                    return BifRet::err(BifErr::BadArg);
                }
            }
            if let Some(b) = head.as_small() {
                if !(0..=255).contains(&b) {
                    return BifRet::err(BifErr::BadArg);
                }
                total += 1;
                cur = RawWord::nil();
            } else if head.is_nil() {
                cur = RawWord::nil();
            } else if is_cons_word(head) {
                cur = head;
            } else if let Some(len) = aligned_binary_byte_len(&ctx.heap, head) {
                total += len as u128;
                cur = RawWord::nil();
            } else {
                return BifRet::err(BifErr::BadArg);
            }
        }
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

/// `lists:flatten/1`
pub fn bif_lists_flatten<'call>(ctx: &mut BifCtx<'call>, list_val: BifVal<'call>) -> BifRet<'call> {
    let root = list_val.raw();
    if root.is_nil() {
        return BifRet::ok(BifVal::nil());
    }
    if !is_cons_word(root) {
        return BifRet::err(BifErr::BadArg);
    }

    let mut flat = Vec::new();
    let mut stack = vec![root];
    while let Some(mut cur) = stack.pop() {
        while is_cons_word(cur) {
            let Some(pair) = ctx.heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let head = pair[0];
            let tail = pair[1];
            if !tail.is_nil() {
                if !is_cons_word(tail) {
                    return BifRet::err(BifErr::BadArg);
                }
                stack.push(tail);
            }
            if head.is_nil() {
                cur = RawWord::nil();
            } else if is_cons_word(head) {
                cur = head;
            } else {
                flat.push(head);
                cur = RawWord::nil();
            }
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
    }

    let out = build_word_list_raw(&mut ctx.heap, &flat, RawWord::nil());
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

/// `lists:seq/2` (`From..To`, step `1`, OTP empty range `To == From - 1 -> []`).
#[inline]
pub fn bif_lists_seq2<'call>(
    ctx: &mut BifCtx<'call>,
    from_val: BifVal<'call>,
    to_val: BifVal<'call>,
) -> BifRet<'call> {
    bif_lists_seq3(ctx, from_val, to_val, BifVal::small(1))
}

/// `lists:seq/3` (`From..To` by `Incr`, exact OTP empty-range rules).
pub fn bif_lists_seq3<'call>(
    ctx: &mut BifCtx<'call>,
    from_val: BifVal<'call>,
    to_val: BifVal<'call>,
    incr_val: BifVal<'call>,
) -> BifRet<'call> {
    let (Some(from_i), Some(to_i), Some(incr_i)) =
        (from_val.as_small(), to_val.as_small(), incr_val.as_small())
    else {
        return BifRet::err(BifErr::BadArg);
    };

    let from = from_i as i128;
    let to = to_i as i128;
    let incr = incr_i as i128;

    let count: usize = if incr == 0 {
        if from == to {
            1
        } else {
            return BifRet::err(BifErr::BadArg);
        }
    } else if incr > 0 {
        if to < from - incr {
            return BifRet::err(BifErr::BadArg);
        }
        if to < from {
            return BifRet::ok(BifVal::nil());
        }
        usize::try_from(((to - from) / incr) + 1)
            .map_err(|_| BifErr::SystemLimit)
            .unwrap_or(0)
    } else {
        if to > from - incr {
            return BifRet::err(BifErr::BadArg);
        }
        if to > from {
            return BifRet::ok(BifVal::nil());
        }
        usize::try_from(((from - to) / (-incr)) + 1)
            .map_err(|_| BifErr::SystemLimit)
            .unwrap_or(0)
    };

    if count == 0 {
        return BifRet::err(BifErr::SystemLimit);
    }

    if let Some((_, young_free, top)) = ctx.split_young_for_write()
        && let Some(need) = count.checked_mul(2)
        && let Some(dst) = young_free.get_mut(..need)
    {
        let mut cur = from;
        for i in 0..count {
            dst[i * 2] = RawWord::small(cur as i64);
            dst[i * 2 + 1] = if i + 1 < count {
                RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
            } else {
                RawWord::nil()
            };
            cur += incr;
        }
        ctx.advance_young_top(top + need);
        return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
            TAG_CONS,
            SPACE_YOUNG,
            top,
        )));
    }

    cold_path();
    let mut acc = RawWord::nil();
    let last = from + ((count as i128 - 1) * incr);
    let mut cur = last;
    for _ in 0..count {
        acc = ctx.heap.alloc_cons(RawWord::small(cur as i64), acc);
        cur -= incr;
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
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
            && let Some(kt_tail) = read.object_tail(kt_word, TAG_BOXED)
            && let Some(&kt_hdr) = kt_tail.first()
            && (kt_hdr.0 & HDR_SUBTAG_MASK) == HDR_KEY_TUPLE
            && RawWord::header_payload(kt_hdr.0) == arity
            && let Some(keys) = kt_tail.get(1..1 + arity)
            && let Some(need) = arity.checked_mul(2)
            && let Some(dst) = young_free.get_mut(..need)
        {
            for (i, &k) in keys.iter().enumerate() {
                dst[i * 2] = k;
                dst[i * 2 + 1] = if i + 1 < arity {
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
            for (i, &v) in vals.iter().enumerate() {
                dst[i * 2] = v;
                dst[i * 2 + 1] = if i + 1 < arity {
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

/// `maps:from_list/1` — deduplicates (`last wins`) and creates `FlatMap` (`<= 32`) or `HAMT` (`> 32`).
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

    // Deduplicate preserving last entry for duplicate keys.
    let mut unique: Vec<(RawWord, RawWord)> = Vec::with_capacity(raw_pairs.len());
    {
        let read = heap_turn_read(&ctx.heap);
        for (k, v) in raw_pairs {
            let existing = if !ctx.heap.has_overflow() && !k.is_direct_ptr() {
                unique.iter().position(|(uk, _)| *uk == k)
            } else if !ctx.heap.has_overflow() {
                unique
                    .iter()
                    .position(|(uk, _)| term_eq_exact(&read, *uk, k))
            } else {
                unique
                    .iter()
                    .position(|(uk, _)| term_eq_exact_in_heap(&ctx.heap, *uk, k))
            };
            if let Some(pos) = existing {
                unique[pos].1 = v;
            } else {
                unique.push((k, v));
            }
        }
    }

    if unique.len() <= MAX_FLATMAP_ARITY {
        let all_imm = unique.iter().all(|(k, _)| !k.is_direct_ptr());
        if all_imm {
            return BifRet::from_heap_result(alloc_flatmap_pairs_raw(&mut ctx.heap, &unique));
        }
        {
            let read = heap_turn_read(&ctx.heap);
            unique.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, atoms, *ka, *kb));
        }
        let keys: Vec<RawWord> = unique.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = unique.iter().map(|(_, v)| *v).collect();
        let flags = compute_key_tuple_flags(&keys);
        let any_overflow = keys.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
        let kt_need = 1 + keys.len();
        let top = ctx.heap.young_top;
        let kt_word = if !any_overflow
            && let Some(end) = top.checked_add(kt_need)
            && let Some(dst) = ctx.heap.young.get_mut(top..end)
        {
            dst[0] = RawWord::key_tuple_header(keys.len(), flags);
            dst[1..].copy_from_slice(&keys);
            ctx.heap.young_top = end;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            ctx.heap.overflow_mut().alloc_key_tuple(flags, &keys)
        };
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

/// `erts_internal:map_next/3` — cursor iteration (`{K, V, Rest}` / `none` / `[NextPos | Map]`).
pub fn bif_erts_internal_map_next<'call>(
    ctx: &mut BifCtx<'call>,
    pos_val: BifVal<'call>,
    map_val: BifVal<'call>,
    action_val: BifVal<'call>,
    iterator_atom_id: u32,
    none_atom_id: u32,
) -> BifRet<'call> {
    if action_val.as_atom() != Some(iterator_atom_id) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(pos_i64) = pos_val.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos_i64 < 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let pos = pos_i64 as usize;
    let map = map_val.raw();

    let Ok(pairs) = collect_map_pairs_in_heap(&ctx.heap, map) else {
        return BifRet::err(BifErr::BadMap);
    };
    let len = pairs.len();
    if pos > len {
        return BifRet::err(BifErr::BadArg);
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
    for &(k, v) in pairs[pos..end].iter().rev() {
        acc = ctx.heap.alloc_tuple(&[k, v, acc]);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

// ============================================================================
// `CoreBifEnv` Registry Adapters
// ============================================================================

fn cbif_erlang_integer_to_binary_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_integer_to_binary_10(env.ctx, args[0])
}

fn cbif_erlang_integer_to_binary_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_integer_to_binary(env.ctx, args[0], args[1])
}

fn cbif_erlang_binary_to_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_binary_to_integer(env.ctx, args[0])
}

fn cbif_erlang_binary_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_binary_to_integer_base(env.ctx, args[0], args[1])
}

fn cbif_erlang_integer_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_integer_to_list_10(env.ctx, args[0])
}

fn cbif_erlang_integer_to_list_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_integer_to_list(env.ctx, args[0], args[1])
}

fn cbif_erlang_list_to_integer_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_list_to_integer(env.ctx, args[0])
}

fn cbif_erlang_list_to_integer_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_list_to_integer_base(env.ctx, args[0], args[1])
}

fn cbif_erlang_tuple_to_list<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_tuple_to_list(env.ctx, args[0])
}

fn cbif_erlang_list_to_tuple<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_list_to_tuple(env.ctx, args[0])
}

fn cbif_erlang_binary_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_binary_to_list(env.ctx, args[0])
}

fn cbif_erlang_binary_to_list_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_binary_to_list_range(env.ctx, args[0], args[1], args[2])
}

fn cbif_erlang_iolist_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_iolist_size(env.ctx, args[0])
}

fn cbif_lists_append_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_lists_append(env.ctx, args[0], args[1])
}

fn cbif_lists_flatten_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_lists_flatten(env.ctx, args[0])
}

fn cbif_lists_seq_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_lists_seq2(env.ctx, args[0], args[1])
}

fn cbif_lists_seq_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_lists_seq3(env.ctx, args[0], args[1], args[2])
}

fn cbif_maps_keys_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let ret = bif_maps_keys(env.ctx, args[0]);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = args[0].raw();
    }
    ret
}

fn cbif_maps_values_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let ret = bif_maps_values(env.ctx, args[0]);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = args[0].raw();
    }
    ret
}

fn cbif_maps_to_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let ret = bif_maps_to_list(env.ctx, args[0]);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = args[0].raw();
    }
    ret
}

fn cbif_maps_from_list_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_maps_from_list(env.ctx, Some(env.atoms), args[0])
}

fn cbif_erts_internal_map_next_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let iterator_atom = env.atoms.intern("iterator");
    let none_atom = env.atoms.intern("none");
    let ret =
        bif_erts_internal_map_next(env.ctx, args[0], args[1], args[2], iterator_atom, none_atom);
    if ret.into_result() == Err(BifErr::BadMap) {
        env.bad_culprit = args[1].raw();
    }
    ret
}

// ============================================================================
// Internal Heap Inspection & List Construction Helpers
// ============================================================================

#[inline(always)]
fn heap_turn_read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    let young_ro = &heap.young[..heap.young_top];
    let old_ro = &*heap.old;
    let lit_ro = heap.lit;
    TurnRead::new([young_ro, old_ro, lit_ro, &[]], heap.bins)
}

enum BinBytes {
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: u8,
    },
    Owned(Vec<u8>),
}

impl BinBytes {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { buf, len } => &buf[..(*len as usize)],
            Self::Owned(v) => v.as_slice(),
        }
    }
}

fn read_aligned_bin_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<BinBytes> {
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
                // Unaligned byte-sized sub-binary: extract bit-shifted bytes cleanly.
                return extract_unaligned_byte_subbin(
                    orig_tail,
                    heap,
                    byte_off * 8 + (bit_off_rem as usize),
                    byte_len,
                );
            }
            (orig_tail, byte_off, byte_len)
        }
        _ => return None,
    };
    extract_aligned_from_root(orig_tail, heap, byte_off, byte_len)
}

fn extract_aligned_from_root(
    orig_tail: &[RawWord],
    heap: &HeapMut<'_>,
    byte_off: usize,
    byte_len: usize,
) -> Option<BinBytes> {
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
            if sub.len() <= ON_HEAP_BIN_LIMIT {
                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                buf[..sub.len()].copy_from_slice(sub);
                Some(BinBytes::Inline {
                    buf,
                    len: sub.len() as u8,
                })
            } else {
                Some(BinBytes::Owned(sub.to_vec()))
            }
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
                for (i, dst) in buf[..byte_len].iter_mut().enumerate() {
                    let abs = byte_off + i;
                    let w = words[abs >> 3].0;
                    *dst = ((w >> ((abs & 7) * 8)) & 0xFF) as u8;
                }
                Some(BinBytes::Inline {
                    buf,
                    len: byte_len as u8,
                })
            } else {
                let mut out = Vec::with_capacity(byte_len);
                for abs in byte_off..end {
                    let w = words[abs >> 3].0;
                    out.push(((w >> ((abs & 7) * 8)) & 0xFF) as u8);
                }
                Some(BinBytes::Owned(out))
            }
        }
        _ => None,
    }
}

fn extract_unaligned_byte_subbin(
    orig_tail: &[RawWord],
    heap: &HeapMut<'_>,
    bit_off: usize,
    byte_len: usize,
) -> Option<BinBytes> {
    let hdr = orig_tail.first()?.0;
    let total_bits = RawWord::header_payload(hdr).checked_mul(8)?;
    let need_bits = byte_len.checked_mul(8)?;
    if bit_off.checked_add(need_bits)? > total_bits {
        return None;
    }
    let shift = bit_off & 7;
    let start_byte = bit_off >> 3;
    let mut out = Vec::with_capacity(byte_len);
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            let bin_id = orig_tail.get(1)?.0 as u32;
            let slice = heap.bins.get_slice(bin_id, total)?;
            for i in 0..byte_len {
                let b0 = slice[start_byte + i];
                let b1 = slice[start_byte + i + 1];
                out.push((b0 << shift) | (b1 >> (8 - shift)));
            }
        }
        HDR_HEAP_BIN => {
            let data_words = RawWord::header_payload(hdr).div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            let read_byte = |idx: usize| -> u8 {
                let w = words[idx >> 3].0;
                ((w >> ((idx & 7) * 8)) & 0xFF) as u8
            };
            for i in 0..byte_len {
                let b0 = read_byte(start_byte + i);
                let b1 = read_byte(start_byte + i + 1);
                out.push((b0 << shift) | (b1 >> (8 - shift)));
            }
        }
        _ => return None,
    }
    Some(BinBytes::Owned(out))
}

fn aligned_binary_byte_len(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => Some(RawWord::header_payload(hdr)),
        HDR_SUB_BIN => {
            let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 {
                return None;
            }
            Some(tail.get(3)?.0 as usize)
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
        for (i, &b) in bytes.iter().enumerate() {
            dst[i * 2] = RawWord::small(b as i64);
            dst[i * 2 + 1] = if i + 1 < n {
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
        acc = heap.alloc_cons(RawWord::small(b as i64), acc);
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
        for (i, &e) in elems.iter().enumerate() {
            dst[i * 2] = e;
            dst[i * 2 + 1] = if i + 1 < n {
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

fn collect_map_pairs_in_heap(
    heap: &HeapMut<'_>,
    map: RawWord,
) -> Result<Vec<(RawWord, RawWord)>, BifErr> {
    let Some(tail) = heap.object_tail(map, TAG_BOXED) else {
        return Err(BifErr::BadMap);
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(BifErr::BadMap);
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity == 0 {
                return Ok(Vec::new());
            }
            let Some(&kt_word) = tail.get(1) else {
                return Err(BifErr::BadMap);
            };
            let Some(kt_tail) = heap.object_tail(kt_word, TAG_BOXED) else {
                return Err(BifErr::BadMap);
            };
            let Some(&kt_hdr) = kt_tail.first() else {
                return Err(BifErr::BadMap);
            };
            if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE
                || RawWord::header_payload(kt_hdr.0) != arity
            {
                return Err(BifErr::BadMap);
            }
            let (Some(keys), Some(vals)) = (kt_tail.get(1..1 + arity), tail.get(2..2 + arity))
            else {
                return Err(BifErr::BadMap);
            };
            Ok(keys.iter().copied().zip(vals.iter().copied()).collect())
        }
        HDR_HAMT_NODE => {
            let mut out = Vec::new();
            collect_hamt_in_heap(heap, map, &mut out)?;
            Ok(out)
        }
        _ => Err(BifErr::BadMap),
    }
}

fn collect_hamt_in_heap(
    heap: &HeapMut<'_>,
    node: RawWord,
    out: &mut Vec<(RawWord, RawWord)>,
) -> Result<(), BifErr> {
    let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
        return Err(BifErr::BadMap);
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(BifErr::BadMap);
    };
    if (hdr_w.0 & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
        return Err(BifErr::BadMap);
    }
    let len = RawWord::hamt_child_len(hdr_w.0);
    let Some(children) = tail.get(1..1 + len) else {
        return Err(BifErr::BadMap);
    };
    for &c in children {
        if is_cons_word(c) {
            let Some(kv) = heap.object_tail(c, TAG_CONS).and_then(|s| s.get(..2)) else {
                return Err(BifErr::BadMap);
            };
            out.push((kv[0], kv[1]));
        } else {
            collect_hamt_in_heap(heap, c, out)?;
        }
    }
    Ok(())
}

fn term_eq_exact_in_heap(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    if !heap.has_overflow() {
        let read = heap_turn_read(heap);
        return term_eq_exact(&read, a, b);
    }
    if is_cons_word(a)
        && is_cons_word(b)
        && let (Some(pa), Some(pb)) = (
            heap.object_tail(a, TAG_CONS).and_then(|s| s.get(..2)),
            heap.object_tail(b, TAG_CONS).and_then(|s| s.get(..2)),
        )
    {
        return term_eq_exact_in_heap(heap, pa[0], pb[0])
            && term_eq_exact_in_heap(heap, pa[1], pb[1]);
    }
    if is_tuple_word(a)
        && is_tuple_word(b)
        && let (Some(ta), Some(tb)) = (
            heap.object_tail(a, TAG_TUPLE),
            heap.object_tail(b, TAG_TUPLE),
        )
        && let (Some(&ha), Some(&hb)) = (ta.first(), tb.first())
        && (ha.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
        && ha == hb
    {
        let arity = RawWord::header_payload(ha.0);
        if let (Some(ea), Some(eb)) = (ta.get(1..1 + arity), tb.get(1..1 + arity)) {
            return ea
                .iter()
                .zip(eb.iter())
                .all(|(&x, &y)| term_eq_exact_in_heap(heap, x, y));
        }
    }
    if let (Some(ba), Some(bb)) = (
        read_aligned_bin_in_heap(heap, a),
        read_aligned_bin_in_heap(heap, b),
    ) {
        return ba.as_slice() == bb.as_slice();
    }
    false
}
