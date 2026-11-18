//! Static-function-pointer `CoreBifRegistry` (`#![forbid(unsafe_code)]`, zero `dyn`)
//! covering hot OTP 29 BIFs across `erlang:*`, `lists:*`, `maps:*`, `binary:*`, and `ets:*`,
//! returning single-register `BifRet<'call>` (`8 B` in `rax`, `ERR_SENTINEL_TAG = 0x7D`).

use core::sync::atomic::{AtomicU64, Ordering};
use std::borrow::Cow;

use dreamvm_core_heap::binary::{
    BinView, alloc_binary_raw, binary_byte_size_raw, binary_part_signed_raw, read_binary,
    read_bits_be_u64,
};
use dreamvm_core_heap::ets::{ETS_TID_REF_FLAG, EtsRegistry};
use dreamvm_core_heap::flatmap::alloc_flatmap_with_descriptor_raw;
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw, map_put_raw};
use dreamvm_core_heap::region::{TurnRead, compute_key_tuple_flags};
use dreamvm_core_heap::term_cmp::{
    collect_map_pairs, map_get_general, map_key_cmp, term_eq_arith, term_eq_exact,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, BrandWord, CLOSURE_FLAG_EXT_FUN,
    EMPTY_TUPLE_RAW, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_term_hash::{BitString, HashError, TermSource, TermView, make_hash2};

use crate::{BifCtx, BifErr, BifRet, BifVal, bif_element, bif_hd, bif_tl};

static NEXT_REF_COUNTER: AtomicU64 = AtomicU64::new(10_000);

/// Execution environment passed to every static `CoreBifFn` entry in `CoreBifRegistry`.
pub struct CoreBifEnv<'ctx, 'call, 'vm> {
    pub ctx: &'ctx mut BifCtx<'call>,
    pub self_pid: RawWord,
    pub atoms: &'vm AtomTable,
    pub ets: &'vm EtsRegistry,
    /// Stashes the offending `Map` or `Key` word when returning `BifErr::BadMap` / `BifErr::BadKey`.
    pub bad_culprit: RawWord,
}

impl<'ctx, 'call, 'vm> CoreBifEnv<'ctx, 'call, 'vm> {
    #[inline(always)]
    fn turn_read<'a>(&'a self) -> TurnRead<'a, 'call> {
        let young_ro = &self.ctx.heap.young[..self.ctx.heap.young_top];
        let old_ro = &*self.ctx.heap.old;
        let lit_ro = self.ctx.heap.lit;
        TurnRead::new([young_ro, old_ro, lit_ro, &[]], self.ctx.heap.bins)
    }
}

/// Zero-`dyn` static BIF function pointer returning `BifRet<'call>` in `rax`.
pub type CoreBifFn = for<'ctx, 'call, 'vm> fn(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call>;

#[derive(Clone, Copy)]
pub struct CoreBifEntry {
    pub module: &'static str,
    pub name: &'static str,
    pub arity: u8,
    pub func: CoreBifFn,
}

pub static CORE_BIF_TABLE: &[CoreBifEntry] = &[
    // --- `erlang:*` ---
    CoreBifEntry {
        module: "erlang",
        name: "hd",
        arity: 1,
        func: cbif_erlang_hd,
    },
    CoreBifEntry {
        module: "erlang",
        name: "tl",
        arity: 1,
        func: cbif_erlang_tl,
    },
    CoreBifEntry {
        module: "erlang",
        name: "element",
        arity: 2,
        func: cbif_erlang_element,
    },
    CoreBifEntry {
        module: "erlang",
        name: "setelement",
        arity: 3,
        func: cbif_erlang_setelement,
    },
    CoreBifEntry {
        module: "erlang",
        name: "tuple_size",
        arity: 1,
        func: cbif_erlang_tuple_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "map_size",
        arity: 1,
        func: cbif_erlang_map_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "byte_size",
        arity: 1,
        func: cbif_erlang_byte_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "bit_size",
        arity: 1,
        func: cbif_erlang_bit_size,
    },
    CoreBifEntry {
        module: "erlang",
        name: "length",
        arity: 1,
        func: cbif_erlang_length,
    },
    CoreBifEntry {
        module: "erlang",
        name: "self",
        arity: 0,
        func: cbif_erlang_self,
    },
    CoreBifEntry {
        module: "erlang",
        name: "make_ref",
        arity: 0,
        func: cbif_erlang_make_ref,
    },
    CoreBifEntry {
        module: "erlang",
        name: "phash2",
        arity: 1,
        func: cbif_erlang_phash2_1,
    },
    CoreBifEntry {
        module: "erlang",
        name: "phash2",
        arity: 2,
        func: cbif_erlang_phash2_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "iolist_to_binary",
        arity: 1,
        func: cbif_erlang_iolist_to_binary,
    },
    CoreBifEntry {
        module: "erlang",
        name: "map_get",
        arity: 2,
        func: cbif_maps_get_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "is_map_key",
        arity: 2,
        func: cbif_erlang_is_map_key,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_part",
        arity: 2,
        func: cbif_binary_part_2,
    },
    CoreBifEntry {
        module: "erlang",
        name: "binary_part",
        arity: 3,
        func: cbif_binary_part_3,
    },
    // --- `lists:*` ---
    CoreBifEntry {
        module: "lists",
        name: "reverse",
        arity: 1,
        func: cbif_lists_reverse_1,
    },
    CoreBifEntry {
        module: "lists",
        name: "reverse",
        arity: 2,
        func: cbif_lists_reverse_2,
    },
    CoreBifEntry {
        module: "lists",
        name: "member",
        arity: 2,
        func: cbif_lists_member,
    },
    CoreBifEntry {
        module: "lists",
        name: "keyfind",
        arity: 3,
        func: cbif_lists_keyfind,
    },
    // --- `maps:*` ---
    CoreBifEntry {
        module: "maps",
        name: "get",
        arity: 2,
        func: cbif_maps_get_2,
    },
    CoreBifEntry {
        module: "maps",
        name: "get",
        arity: 3,
        func: cbif_maps_get_3,
    },
    CoreBifEntry {
        module: "maps",
        name: "put",
        arity: 3,
        func: cbif_maps_put,
    },
    CoreBifEntry {
        module: "maps",
        name: "find",
        arity: 2,
        func: cbif_maps_find,
    },
    CoreBifEntry {
        module: "maps",
        name: "remove",
        arity: 2,
        func: cbif_maps_remove,
    },
    CoreBifEntry {
        module: "maps",
        name: "merge",
        arity: 2,
        func: cbif_maps_merge,
    },
    // --- `binary:*` ---
    CoreBifEntry {
        module: "binary",
        name: "part",
        arity: 2,
        func: cbif_binary_part_2,
    },
    CoreBifEntry {
        module: "binary",
        name: "part",
        arity: 3,
        func: cbif_binary_part_3,
    },
    CoreBifEntry {
        module: "binary",
        name: "copy",
        arity: 1,
        func: cbif_binary_copy_1,
    },
    CoreBifEntry {
        module: "binary",
        name: "copy",
        arity: 2,
        func: cbif_binary_copy_2,
    },
    // --- `ets:*` ---
    CoreBifEntry {
        module: "ets",
        name: "new",
        arity: 2,
        func: cbif_ets_new,
    },
    CoreBifEntry {
        module: "ets",
        name: "insert",
        arity: 2,
        func: cbif_ets_insert,
    },
    CoreBifEntry {
        module: "ets",
        name: "lookup",
        arity: 2,
        func: cbif_ets_lookup,
    },
    CoreBifEntry {
        module: "ets",
        name: "lookup_element",
        arity: 3,
        func: cbif_ets_lookup_element,
    },
];

pub struct CoreBifRegistry;

impl CoreBifRegistry {
    #[inline]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        CORE_BIF_TABLE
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
        let Some(entry) = CORE_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

// ============================================================================
// `erlang:*` Implementations
// ============================================================================

fn cbif_erlang_hd<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_hd(env.ctx, args[0])
}

fn cbif_erlang_tl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_tl(env.ctx, args[0])
}

fn cbif_erlang_element<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    bif_element(env.ctx, args[0], args[1])
}

fn cbif_erlang_setelement<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(idx_1based) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if idx_1based < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let pos0 = (idx_1based as usize) - 1;
    let tup = args[1].raw();
    let new_val = args[2].raw();
    let elems_opt = {
        let Some(tail) = env.ctx.heap.object_tail(tup, TAG_TUPLE) else {
            return BifRet::err(BifErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return BifRet::err(BifErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return BifRet::err(BifErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if pos0 >= arity {
            return BifRet::err(BifErr::BadArg);
        }
        tail.get(1..1 + arity).map(|s| s.to_vec())
    };
    let Some(mut elems) = elems_opt else {
        return BifRet::err(BifErr::BadArg);
    };
    elems[pos0] = new_val;
    let out = env.ctx.heap.alloc_tuple(&elems);
    BifRet::ok(BifVal::from_raw_unchecked_call(out))
}

fn cbif_erlang_tuple_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw();
    if w.0 == EMPTY_TUPLE_RAW {
        return BifRet::ok(BifVal::small(0));
    }
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_TUPLE) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return BifRet::err(BifErr::BadArg);
    }
    BifRet::ok(BifVal::small(RawWord::header_payload(hdr.0) as i64))
}

fn cbif_erlang_map_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let m = args[0].raw();
    if !is_map_in_heap(&env.ctx.heap, m) {
        env.bad_culprit = m;
        return BifRet::err(BifErr::BadMap);
    }
    let read = env.turn_read();
    let n = collect_map_pairs(&read, m).len();
    BifRet::ok(BifVal::small(n as i64))
}

fn cbif_erlang_byte_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::from_heap_result(binary_byte_size_raw(&env.ctx.heap, args[0].raw()))
}

fn cbif_erlang_bit_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = args[0].raw();
    let Some(tail) = env.ctx.heap.object_tail(w, TAG_BOXED) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    let bits = match hdr.0 & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (RawWord::header_payload(hdr.0) as i64) * 8,
        HDR_SUB_BIN => {
            let Some(&bytes_w) = tail.get(3) else {
                return BifRet::err(BifErr::BadArg);
            };
            let (rem_bits, _) = RawWord::sub_bin_rem_bits(hdr.0);
            (bytes_w.0 as i64) * 8 + (rem_bits as i64)
        }
        _ => return BifRet::err(BifErr::BadArg),
    };
    BifRet::ok(BifVal::small(bits))
}

fn cbif_erlang_length<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let mut cur = args[0].raw();
    let mut n: i64 = 0;
    while cur.tag() == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        n += 1;
        cur = pair[1];
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::small(n))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_erlang_self<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(env.self_pid))
}

fn cbif_erlang_make_ref<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let id = NEXT_REF_COUNTER.fetch_add(1, Ordering::Relaxed);
    let r = env.ctx.heap.alloc_local_ref(id);
    BifRet::ok(BifVal::from_raw_unchecked_call(r))
}

fn cbif_erlang_phash2_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    eval_phash2(env, args[0].raw(), 1_i64 << 27)
}

fn cbif_erlang_phash2_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(range) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(1..=(1_i64 << 32)).contains(&range) {
        return BifRet::err(BifErr::BadArg);
    }
    eval_phash2(env, args[0].raw(), range)
}

fn eval_phash2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    term: RawWord,
    range: i64,
) -> BifRet<'call> {
    let read = env.turn_read();
    let res = env.atoms.with_read_slice(|atom_slice| {
        let src = MicroCoreHashSource {
            read: &read,
            atoms: atom_slice,
            root: term,
        };
        make_hash2(&src)
    });
    match res {
        Ok(outcome) => {
            let h = (outcome.hash as u64) % (range as u64);
            BifRet::ok(BifVal::small(h as i64))
        }
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_erlang_iolist_to_binary<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let root = args[0].raw();
    let bytes_opt = {
        let read = env.turn_read();
        // Top-level byte-aligned binary is returned as-is or copied if SubBin?
        // In OTP `iolist_to_binary(Bin)` returns `Bin` directly when `is_binary(Bin)`!
        if let Some(bv) = read_binary(&read, BrandWord::from_raw_unchecked_call_raw(&read, root)) {
            let _ = bv;
            return BifRet::ok(args[0]);
        }
        if root.is_nil() {
            Some(Vec::new())
        } else if root.tag() == TAG_CONS {
            flatten_iolist(&read, root)
        } else {
            None
        }
    };
    let Some(bytes) = bytes_opt else {
        return BifRet::err(BifErr::BadArg);
    };
    let bin = alloc_binary_raw(&mut env.ctx.heap, &bytes);
    BifRet::ok(BifVal::from_raw_unchecked_call(bin))
}

trait BrandHelper<'turn> {
    fn from_raw_unchecked_call_raw(read: &TurnRead<'_, 'turn>, raw: RawWord) -> BrandWord<'turn>;
}

impl<'turn> BrandHelper<'turn> for BrandWord<'turn> {
    #[inline(always)]
    fn from_raw_unchecked_call_raw(read: &TurnRead<'_, 'turn>, raw: RawWord) -> BrandWord<'turn> {
        read.brand(raw)
    }
}

fn flatten_iolist(read: &TurnRead<'_, '_>, root: RawWord) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(mut cur) = stack.pop() {
        while cur.tag() == TAG_CONS {
            let (head, tail) = read.as_cons(read.brand(cur))?;
            let h = head.raw();
            let t = tail.raw();
            if !t.is_nil() {
                stack.push(t);
            }
            if let Some(b) = h.as_small() {
                if !(0..=255).contains(&b) {
                    return None;
                }
                out.push(b as u8);
                cur = RawWord::nil();
            } else if h.is_nil() {
                cur = RawWord::nil();
            } else if h.tag() == TAG_CONS {
                cur = h;
            } else {
                let bv = read_binary(read, read.brand(h))?;
                out.extend_from_slice(bv.as_slice());
                cur = RawWord::nil();
            }
        }
        if !cur.is_nil() {
            let bv = read_binary(read, read.brand(cur))?;
            out.extend_from_slice(bv.as_slice());
        }
    }
    Some(out)
}

// ============================================================================
// `lists:*` Implementations
// ============================================================================

fn cbif_lists_reverse_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    reverse_with_tail(env, args[0].raw(), RawWord::nil())
}

fn cbif_lists_reverse_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    reverse_with_tail(env, args[0].raw(), args[1].raw())
}

fn reverse_with_tail<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    mut cur: RawWord,
    mut acc: RawWord,
) -> BifRet<'call> {
    let mut heads = Vec::new();
    while cur.tag() == TAG_CONS {
        let Some(pair) = env
            .ctx
            .heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
        else {
            return BifRet::err(BifErr::BadArg);
        };
        heads.push(pair[0]);
        cur = pair[1];
    }
    if !cur.is_nil() {
        return BifRet::err(BifErr::BadArg);
    }
    for h in heads {
        acc = env.ctx.heap.alloc_cons(h, acc);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(acc))
}

fn cbif_lists_member<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let needle = args[0].raw();
    let mut cur = args[1].raw();
    let read = env.turn_read();
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return BifRet::err(BifErr::BadArg);
        };
        // OTP `lists:member/2` matches with exact equality (`=:=`)!
        if term_eq_exact(&read, needle, h.raw()) {
            return BifRet::ok(BifVal::atom(ATOM_TRUE));
        }
        cur = t.raw();
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::atom(ATOM_FALSE))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

fn cbif_lists_keyfind<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let Some(pos_i64) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos_i64 < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let pos_1based = pos_i64 as usize;
    let mut cur = args[2].raw();
    let read = env.turn_read();
    while cur.tag() == TAG_CONS {
        let Some((h, t)) = read.as_cons(read.brand(cur)) else {
            return BifRet::err(BifErr::BadArg);
        };
        // OTP `lists:keyfind/3` skips non-tuples and tuples shorter than `Pos`, matching via `==`!
        if let Some(elem) = read.tuple_element_1based(h, pos_1based)
            && term_eq_arith(&read, elem.raw(), key)
        {
            return BifRet::ok(BifVal::from_raw_unchecked_call(h.raw()));
        }
        cur = t.raw();
    }
    if cur.is_nil() {
        BifRet::ok(BifVal::atom(ATOM_FALSE))
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

// ============================================================================
// `maps:*` Implementations
// ============================================================================

fn is_map_in_heap(heap: &dreamvm_core_heap::HeapMut<'_>, w: RawWord) -> bool {
    let Some(tail) = heap.object_tail(w, TAG_BOXED) else {
        return false;
    };
    tail.first()
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

fn cbif_erlang_is_map_key<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general(&read, map, key, None)
    };
    match lookup {
        Ok(Some(_)) => BifRet::ok(BifVal::atom(ATOM_TRUE)),
        Ok(None) => BifRet::ok(BifVal::atom(ATOM_FALSE)),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_get_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general(&read, map, key, None)
    };
    match lookup {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(val)),
        Ok(None) => {
            env.bad_culprit = key;
            BifRet::err(BifErr::BadKey)
        }
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_get_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let default_val = args[2];
    let lookup = {
        let read = env.turn_read();
        map_get_general(&read, map, key, None)
    };
    match lookup {
        Ok(Some(val)) => BifRet::ok(BifVal::from_raw_unchecked_call(val)),
        Ok(None) => BifRet::ok(default_val),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_find<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    let lookup = {
        let read = env.turn_read();
        map_get_general(&read, map, key, None)
    };
    match lookup {
        Ok(Some(val)) => {
            let tup = env.ctx.heap.alloc_tuple2(RawWord::atom(ATOM_OK), val);
            BifRet::ok(BifVal::from_raw_unchecked_call(tup))
        }
        Ok(None) => BifRet::ok(BifVal::atom(ATOM_ERROR)),
        Err(_) => {
            env.bad_culprit = map;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_put<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let val = args[1].raw();
    let map = args[2].raw();
    if !is_map_in_heap(&env.ctx.heap, map) {
        env.bad_culprit = map;
        return BifRet::err(BifErr::BadMap);
    }
    if !key.is_direct_ptr() {
        let all_imm = {
            let read = env.turn_read();
            collect_map_pairs(&read, map)
                .iter()
                .all(|(k, _)| !k.is_direct_ptr())
        };
        if all_imm {
            return BifRet::from_heap_result(map_put_raw(&mut env.ctx.heap, map, key, val));
        }
    }
    let pairs = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        if let Some(pos) = pairs
            .iter()
            .position(|(k, _)| term_eq_exact(&read, *k, key))
        {
            pairs[pos].1 = val;
        } else {
            pairs.push((key, val));
        }
        pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
        pairs
    };
    build_map_from_sorted_pairs(env, &pairs)
}

fn cbif_maps_remove<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let key = args[0].raw();
    let map = args[1].raw();
    if !is_map_in_heap(&env.ctx.heap, map) {
        env.bad_culprit = map;
        return BifRet::err(BifErr::BadMap);
    }
    let removed = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map);
        let orig_len = pairs.len();
        pairs.retain(|(k, _)| !term_eq_exact(&read, *k, key));
        if pairs.len() == orig_len {
            None
        } else {
            pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
            Some(pairs)
        }
    };
    match removed {
        None => BifRet::ok(args[1]),
        Some(pairs) => build_map_from_sorted_pairs(env, &pairs),
    }
}

fn cbif_maps_merge<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let m1 = args[0].raw();
    let m2 = args[1].raw();
    if !is_map_in_heap(&env.ctx.heap, m1) {
        env.bad_culprit = m1;
        return BifRet::err(BifErr::BadMap);
    }
    if !is_map_in_heap(&env.ctx.heap, m2) {
        env.bad_culprit = m2;
        return BifRet::err(BifErr::BadMap);
    }
    let merged = {
        let read = env.turn_read();
        let mut p1 = collect_map_pairs(&read, m1);
        let p2 = collect_map_pairs(&read, m2);
        for (k2, v2) in p2 {
            if let Some(pos) = p1.iter().position(|(k1, _)| term_eq_exact(&read, *k1, k2)) {
                p1[pos].1 = v2;
            } else {
                p1.push((k2, v2));
            }
        }
        p1.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
        p1
    };
    build_map_from_sorted_pairs(env, &merged)
}

fn build_map_from_sorted_pairs<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    pairs: &[(RawWord, RawWord)],
) -> BifRet<'call> {
    if pairs.len() <= 32 {
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        let flags = compute_key_tuple_flags(&keys);
        let top = env.ctx.heap.young_top;
        let kt_need = 1 + keys.len();
        let kt_word = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + kt_need) {
            dst[0] = RawWord::key_tuple_header(keys.len(), flags);
            dst[1..].copy_from_slice(&keys);
            env.ctx.heap.young_top = top + kt_need;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            env.ctx.heap.overflow_mut().alloc_key_tuple(flags, &keys)
        };
        BifRet::from_heap_result(alloc_flatmap_with_descriptor_raw(
            &mut env.ctx.heap,
            flags,
            kt_word,
            &vals,
        ))
    } else {
        let mut acc = alloc_empty_hamt_raw(&mut env.ctx.heap);
        for &(k, v) in pairs {
            match hamt_insert_raw(&mut env.ctx.heap, acc, k, v) {
                Ok(next) => acc = next,
                Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
            }
        }
        BifRet::ok(BifVal::from_raw_unchecked_call(acc))
    }
}

// ============================================================================
// `binary:*` Implementations
// ============================================================================

fn cbif_binary_part_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let bin = args[0].raw();
    let tup = args[1].raw();
    let pos_len = {
        let read = env.turn_read();
        let bw = read.brand(tup);
        if read
            .space_slice(tup.0)
            .get(tup.ptr_index())
            .is_some_and(|h| {
                tup.tag() == TAG_TUPLE
                    && (h.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                    && RawWord::header_payload(h.0) == 2
            })
        {
            let p = read.tuple_element_1based(bw, 1).and_then(|w| w.as_small());
            let l = read.tuple_element_1based(bw, 2).and_then(|w| w.as_small());
            p.zip(l)
        } else {
            None
        }
    };
    let Some((pos, len)) = pos_len else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(binary_part_signed_raw(&mut env.ctx.heap, bin, pos, len))
}

fn cbif_binary_part_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(pos), Some(len)) = (args[1].as_small(), args[2].as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(binary_part_signed_raw(
        &mut env.ctx.heap,
        args[0].raw(),
        pos,
        len,
    ))
}

fn cbif_binary_copy_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    binary_copy_impl(env, args[0].raw(), 1)
}

fn cbif_binary_copy_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(n) = args[1].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if n < 0 {
        return BifRet::err(BifErr::BadArg);
    }
    binary_copy_impl(env, args[0].raw(), n as usize)
}

fn binary_copy_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subject: RawWord,
    count: usize,
) -> BifRet<'call> {
    let src_bytes: Option<Vec<u8>> = {
        let read = env.turn_read();
        read_binary(&read, read.brand(subject)).map(|bv: BinView<'_>| bv.as_slice().to_vec())
    };
    let Some(unit) = src_bytes else {
        return BifRet::err(BifErr::BadArg);
    };
    if count == 0 || unit.is_empty() {
        let empty = alloc_binary_raw(&mut env.ctx.heap, &[]);
        return BifRet::ok(BifVal::from_raw_unchecked_call(empty));
    }
    let Some(total_len) = unit.len().checked_mul(count) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let mut out = Vec::with_capacity(total_len);
    for _ in 0..count {
        out.extend_from_slice(&unit);
    }
    let copied = alloc_binary_raw(&mut env.ctx.heap, &out);
    BifRet::ok(BifVal::from_raw_unchecked_call(copied))
}

// ============================================================================
// `ets:*` Implementations (`ShardedEtsSet` + `OriginAlloc<Ets>`)
// ============================================================================

fn cbif_ets_new<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(name_atom) = args[0].as_atom() else {
        return BifRet::err(BifErr::BadArg);
    };
    let named_table_atom = env.atoms.intern("named_table");
    let keypos_atom = env.atoms.intern("keypos");
    let mut is_named = false;
    let mut keypos: usize = 1;

    {
        let read = env.turn_read();
        let mut cur = args[1].raw();
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                return BifRet::err(BifErr::BadArg);
            };
            let opt = h.raw();
            if opt == RawWord::atom(named_table_atom) {
                is_named = true;
            } else if opt.tag() == TAG_TUPLE {
                if read.tuple_element_1based(h, 1).map(|w| w.raw())
                    == Some(RawWord::atom(keypos_atom))
                {
                    let Some(kp) = read.tuple_element_1based(h, 2).and_then(|w| w.as_small())
                    else {
                        return BifRet::err(BifErr::BadArg);
                    };
                    if kp < 1 {
                        return BifRet::err(BifErr::BadArg);
                    }
                    keypos = kp as usize;
                }
            } else if !opt.is_atom() {
                return BifRet::err(BifErr::BadArg);
            }
            cur = t.raw();
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
    }

    match env.ets.create_table(name_atom, is_named, keypos) {
        Ok(None) => BifRet::ok(BifVal::atom(name_atom)),
        Ok(Some(tid_idx)) => {
            let tid_ref = env
                .ctx
                .heap
                .alloc_local_ref(ETS_TID_REF_FLAG | (tid_idx as u64));
            BifRet::ok(BifVal::from_raw_unchecked_call(tid_ref))
        }
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

fn cbif_ets_insert<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab_word = args[0].raw();
    let obj_or_list = args[1].raw();
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    if obj_or_list.is_nil() {
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    if obj_or_list.tag() == TAG_TUPLE {
        return match table.insert_in_heap(&mut env.ctx.heap, obj_or_list) {
            Ok(()) => BifRet::ok(BifVal::atom(ATOM_TRUE)),
            Err(e) => BifRet::err(BifErr::from_heap_err(e)),
        };
    }
    if obj_or_list.tag() == TAG_CONS {
        let mut rows = Vec::new();
        let mut cur = obj_or_list;
        while cur.tag() == TAG_CONS {
            let Some(pair) = env
                .ctx
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
            else {
                return BifRet::err(BifErr::BadArg);
            };
            if pair[0].tag() != TAG_TUPLE {
                return BifRet::err(BifErr::BadArg);
            }
            rows.push(pair[0]);
            cur = pair[1];
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
        for row in rows {
            if let Err(e) = table.insert_in_heap(&mut env.ctx.heap, row) {
                return BifRet::err(BifErr::from_heap_err(e));
            }
        }
        return BifRet::ok(BifVal::atom(ATOM_TRUE));
    }
    BifRet::err(BifErr::BadArg)
}

fn cbif_ets_lookup<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab_word = args[0].raw();
    let key = args[1].raw();
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    let res = table.lookup_raw(&mut env.ctx.heap, key);
    BifRet::ok(BifVal::from_raw_unchecked_call(res))
}

fn cbif_ets_lookup_element<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let tab_word = args[0].raw();
    let key = args[1].raw();
    let Some(pos_i64) = args[2].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if pos_i64 < 1 {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(table) = env.ets.lookup_table(&env.ctx.heap, tab_word) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(table.lookup_element_raw(&mut env.ctx.heap, key, pos_i64 as usize))
}

// ============================================================================
// `erly-term-hash::TermSource` Adapter Over `TurnRead` (`erlang:phash2/1,2`)
// ============================================================================

struct MicroCoreHashSource<'a, 'turn> {
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a [String],
    root: RawWord,
}

impl<'a, 'turn> TermSource<'a> for MicroCoreHashSource<'a, 'turn> {
    type Node = RawWord;

    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        if let Some(i) = node.as_small() {
            return Ok(TermView::Integer(i));
        }
        if node.is_nil() {
            return Ok(TermView::Nil);
        }
        if node.0 == EMPTY_TUPLE_RAW {
            return Ok(TermView::Tuple { arity: 0 });
        }
        if let Some(atom_id) = node.as_atom() {
            let s = self
                .atoms
                .get(atom_id as usize)
                .ok_or(HashError::InvalidSource {
                    detail: "unknown atom id",
                })?;
            return Ok(TermView::Atom(s.as_bytes()));
        }
        if let Some((_, _, local_id)) = node.as_pid() {
            return Ok(TermView::Pid(local_id));
        }
        if let Some((local_id, _)) = node.as_port() {
            return Ok(TermView::Port(local_id as u64));
        }
        if node.tag() == TAG_CONS {
            let (h, t) = self
                .read
                .as_cons(self.read.brand(node))
                .ok_or(HashError::InvalidSource { detail: "bad cons" })?;
            return Ok(TermView::Cons {
                head: h.raw(),
                tail: t.raw(),
            });
        }
        if node.tag() == TAG_TUPLE {
            let hdr = self
                .read
                .space_slice(node.0)
                .get(node.ptr_index())
                .ok_or(HashError::InvalidSource {
                    detail: "bad tuple",
                })?
                .0;
            return Ok(TermView::Tuple {
                arity: RawWord::header_payload(hdr),
            });
        }
        if node.tag() == TAG_BOXED {
            let s = self.read.space_slice(node.0);
            let idx = node.ptr_index();
            let hdr = s
                .get(idx)
                .ok_or(HashError::InvalidSource {
                    detail: "bad boxed",
                })?
                .0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT => {
                    let bits = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad float",
                        })?
                        .0;
                    return Ok(TermView::Float(f64::from_bits(bits)));
                }
                HDR_LOCAL_REF => {
                    let id = s
                        .get(idx + 1)
                        .ok_or(HashError::InvalidSource { detail: "bad ref" })?
                        .0;
                    return Ok(TermView::Reference(id as u32));
                }
                HDR_FLATMAP | HDR_HAMT_NODE => {
                    let pairs = collect_map_pairs(self.read, node);
                    return Ok(TermView::Map { size: pairs.len() });
                }
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    if let Some(bv) = read_binary(self.read, self.read.brand(node)) {
                        let bytes = bv.as_slice().to_vec();
                        let bit_len = bytes.len() * 8;
                        return Ok(TermView::BitString(BitString {
                            bytes: Cow::Owned(bytes),
                            bit_len,
                        }));
                    }
                    // Unaligned or sub-byte bitstring: pack MSB-first into `BitString`.
                    let (bytes_w, rem_bits) = if (hdr & HDR_SUBTAG_MASK) == HDR_SUB_BIN {
                        let b = s.get(idx + 3).map(|w| w.0 as usize).unwrap_or(0);
                        let (r, _) = RawWord::sub_bin_rem_bits(hdr);
                        (b, r as usize)
                    } else {
                        (RawWord::header_payload(hdr), 0)
                    };
                    let total_bits = bytes_w * 8 + rem_bits;
                    let mut packed = Vec::with_capacity(total_bits.div_ceil(8));
                    let mut pos = 0usize;
                    while pos < total_bits {
                        let chunk = (total_bits - pos).min(8);
                        let v = read_bits_be_u64(self.read, self.read.brand(node), pos, chunk)
                            .ok_or(HashError::InvalidSource {
                                detail: "bad bitstring",
                            })?;
                        packed.push((v as u8) << (8 - chunk));
                        pos += chunk;
                    }
                    return Ok(TermView::BitString(BitString {
                        bytes: Cow::Owned(packed),
                        bit_len: total_bits,
                    }));
                }
                HDR_CLOSURE => {
                    let flags = ((hdr >> 7) & 0xFF) as u8;
                    let packed = s.get(idx + 1).map(|w| w.0).unwrap_or(0);
                    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                        let m_id = (packed >> 32) as usize;
                        let f_id = (packed as u32) as usize;
                        let arity = s.get(idx + 2).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                        let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                        let f = self.atoms.get(f_id).map(|s| s.as_bytes()).unwrap_or(b"");
                        return Ok(TermView::ExternalFun {
                            module: m,
                            function: f,
                            arity,
                        });
                    }
                    let m_id = (packed as u32) as usize;
                    let lam_idx = (packed >> 32) as u32;
                    let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    return Ok(TermView::LocalFun {
                        module: m,
                        index: lam_idx,
                        old_uniq: 0,
                        env_len: RawWord::header_payload(hdr),
                    });
                }
                _ => {}
            }
        }
        Err(HashError::UnsupportedTerm { kind: "internal" })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        self.read
            .tuple_element_1based(self.read.brand(node), index + 1)
            .map(|bw| bw.raw())
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        _size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        let pairs = collect_map_pairs(self.read, node);
        for (k, v) in pairs.into_iter().rev() {
            visit(k, v);
        }
        Ok(())
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let s = self.read.space_slice(node.0);
        s.get(node.ptr_index() + 2 + index).copied()
    }
}
