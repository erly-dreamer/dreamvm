//! `erts_debug` BIFs that inspect or copy terms (`erl_map.c`, `beam_debug.c`,
//! `external.c`) and the lock-counting controls of a build without lock
//! counting (`erl_bif_info.c`).

use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_sub_bin_raw, read_binary_bytes_any_offset, read_bits_be_u64,
    unwrap_bit_window_in_heap,
};
use dreamvm_core_heap::etf_wire::{
    ETF_VERSION_MAGIC, EtfContext, EtfDecodeOpts, VmIdentity, decode_dist_body_to_heap,
};
use dreamvm_core_word::{
    EMPTY_TUPLE_RAW, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_TUPLE,
};

use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};

/// OTP's `HAMT_MAX_LEVEL` for its 64-bit map hash: one level per hash nibble.
const HAMT_MAX_LEVEL: usize = 16;

/// `erts_debug:map_info/1` (`hashmap_info` in `erl_map.c`): the shape of a
/// large map's trie as `[{depth, D}, {arrays, N, []}, {collisions, N, Usage},
/// {bitmaps, N, Usage}, {leafs, N, PerLevel}]`. A full head node is OTP's
/// array head; every other node is a bitmap node. A small map raises `badarg`
/// and a non-map `{badmap, Term}`.
pub(crate) fn map_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let map = args[0].raw(BIF_RAW);
    let heap = &env.ctx.heap;
    let header = (map.0 & 0b111 == TAG_BOXED)
        .then(|| heap.object_tail(map, TAG_BOXED))
        .flatten()
        .and_then(|tail| tail.first().copied());
    match header.map(|h| h.0 & HDR_SUBTAG_MASK) {
        Some(HDR_HAMT_NODE) => {}
        Some(HDR_FLATMAP) => return BifRet::err(BifErr::BadArg),
        _ => {
            env.bad_culprit = map;
            return BifRet::err(BifErr::BadMap);
        }
    }
    let mut leafs = [0usize; HAMT_MAX_LEVEL + 2];
    let mut bitmap_usage = [0usize; 16];
    let mut collision_usage = [0usize; 16];
    let (mut nleaf, mut nbitmap, mut narray, mut ncollision) = (0, 0, 0, 0);
    let mut max_depth = 0;
    let mut stack = vec![(map, 0usize)];
    while let Some((node, level)) = stack.pop() {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            continue;
        };
        let next_level = level + 1;
        max_depth = max_depth.max(next_level);
        match dreamvm_core_heap::hamt::decode_hamt_node(tail) {
            Some(dreamvm_core_heap::hamt::HamtNodeView::Champ {
                is_head,
                datamap,
                nodemap,
                subnodes,
                ..
            }) => {
                let data_cnt = datamap.count_ones() as usize;
                let node_cnt = nodemap.count_ones() as usize;
                let total_slots = data_cnt + node_cnt;
                nleaf += data_cnt as i64;
                leafs[next_level.min(HAMT_MAX_LEVEL + 1)] += data_cnt;
                if is_head && total_slots >= 16 {
                    narray += 1;
                } else {
                    nbitmap += 1;
                    if total_slots > 0 {
                        bitmap_usage[total_slots.clamp(1, 16) - 1] += 1;
                    }
                }
                for &child in subnodes {
                    stack.push((child, next_level));
                }
            }
            Some(dreamvm_core_heap::hamt::HamtNodeView::Collision { pair_cnt, .. }) => {
                ncollision += 1;
                if pair_cnt > 0 {
                    collision_usage[pair_cnt.clamp(1, 16) - 1] += 1;
                }
                nleaf += pair_cnt as i64;
                leafs[next_level.min(HAMT_MAX_LEVEL + 1)] += pair_cnt;
            }
            None => {}
        }
    }
    let heap = &mut env.ctx.heap;
    let atom = |name: &str| RawWord::atom(env.meta.atoms.intern(name));
    let usage = |heap: &mut dreamvm_core_heap::region::HeapMut<'_>, counts: &[usize]| {
        let elems: Vec<RawWord> = counts.iter().map(|&n| RawWord::small(n as i64)).collect();
        heap.alloc_tuple(&elems)
    };
    let leafs_t = usage(heap, &leafs);
    let bitmaps_t = usage(heap, &bitmap_usage);
    let collisions_t = usage(heap, &collision_usage);
    let rows = [
        heap.alloc_tuple(&[atom("depth"), RawWord::small(max_depth as i64)]),
        heap.alloc_tuple(&[atom("arrays"), RawWord::small(narray), RawWord::nil()]),
        heap.alloc_tuple(&[atom("collisions"), RawWord::small(ncollision), collisions_t]),
        heap.alloc_tuple(&[atom("bitmaps"), RawWord::small(nbitmap), bitmaps_t]),
        heap.alloc_tuple(&[atom("leafs"), RawWord::small(nleaf), leafs_t]),
    ];
    let mut list = RawWord::nil();
    for &row in rows.iter().rev() {
        list = heap.alloc_cons(row, list);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

/// `erts_debug:lcnt_clear/0` and `lcnt_collect/0` without lock counting
/// (`ERTS_ENABLE_LOCK_COUNT` unset, as in the pinned emulator): `error`.
pub(crate) fn lcnt_not_enabled<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::atom(BIF_RAW, env.meta.atoms.intern("error")))
}

/// `erts_debug:lcnt_control/1,2` without lock counting: `badarg` for every
/// argument.
pub(crate) fn lcnt_control<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::err(BifErr::BadArg)
}

/// `erts_debug:interpreter_size/0` on a JIT emulator, as the pinned one is:
/// `0`. DREAM's interpreter is not one block of machine code to measure.
pub(crate) fn interpreter_size_0<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::small(BIF_RAW, 0))
}

/// `erts_debug:disassemble/1` on a JIT emulator: `false` for any argument,
/// as the pinned one answers; DREAM has no machine-code addresses to name.
pub(crate) fn disassemble_1<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::atom(BIF_RAW, dreamvm_core_word::ATOM_FALSE))
}

/// `erts_debug:copy_shared/2` (`beam_debug.c`): a copy of `Term` that keeps its
/// sharing, with module literals copied too when `CopyLiterals` is `true`.
pub(crate) fn copy_shared_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let copy_literals = match args[1].raw(BIF_RAW) {
        w if w == RawWord::atom(dreamvm_core_word::ATOM_TRUE) => true,
        w if w == RawWord::atom(dreamvm_core_word::ATOM_FALSE) => false,
        _ => return BifRet::err(BifErr::BadArg),
    };
    match dreamvm_core_heap::ets_full::copy_shared_to_heap(
        &mut env.ctx.heap,
        args[0].raw(BIF_RAW),
        copy_literals,
    ) {
        Ok(copy) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, copy)),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

/// OTP's `ERL_ONHEAP_BITS_LIMIT`: a bitstring above it lives off the heap.
const ONHEAP_BITS_LIMIT: usize = 64 * 8;

/// `erts_debug:unaligned_bitstring/2` (`beam_debug.c`): `Bits` again, as a
/// sub-binary starting `Offset` (1 to 7) bits into a fresh off-heap binary, so
/// code under test meets a bitstring that is not byte aligned.
pub(crate) fn unaligned_bitstring_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let bits = args[0].raw(BIF_RAW);
    let Some(offset) = args[1]
        .raw(BIF_RAW)
        .as_small()
        .filter(|n| (1..8).contains(n))
        .map(|n| n as usize)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((_, _, bit_len)) = unwrap_bit_window_in_heap(&env.ctx.heap, bits) else {
        return BifRet::err(BifErr::BadArg);
    };
    let target_bits = (bit_len + offset).max(ONHEAP_BITS_LIMIT + 1);
    let mut target = vec![0u8; target_bits.div_ceil(8)];
    {
        let read = env.turn_read();
        let word = read.brand(bits);
        for byte in 0..bit_len.div_ceil(8) {
            let count = (bit_len - byte * 8).min(8);
            let Some(value) = read_bits_be_u64(&read, word, byte * 8, count) else {
                return BifRet::err(BifErr::BadArg);
            };
            for bit in 0..count {
                if value >> (count - 1 - bit) & 1 != 0 {
                    let at = offset + byte * 8 + bit;
                    target[at / 8] |= 0x80 >> (at % 8);
                }
            }
        }
    }
    let heap = &mut env.ctx.heap;
    let orig = alloc_binary_raw(heap, &target);
    match alloc_sub_bin_raw(
        heap,
        (bit_len & 7) as u8,
        offset as u8,
        orig,
        0,
        bit_len >> 3,
    ) {
        Ok(sub) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, sub)),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}

/// OTP's `ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES`.
const MAX_ATOM_CACHE_ENTRIES: usize = 255;

/// `erts_debug:dist_ext_to_term/2` (`external.c`): decodes `<<131, Term>>` as
/// a distribution message would, each `ATOM_CACHE_REF` naming an element of
/// the atom tuple.
pub(crate) fn dist_ext_to_term_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let atom_tab = args[0].raw(BIF_RAW);
    let attab: Option<Vec<u32>> = if atom_tab.0 == EMPTY_TUPLE_RAW {
        Some(Vec::new())
    } else {
        env.ctx
            .heap
            .object_tail(atom_tab, TAG_TUPLE)
            .and_then(|tail| {
                let arity = RawWord::header_payload(tail.first()?.0);
                tail.get(1..=arity)?.iter().map(|w| w.as_atom()).collect()
            })
    };
    let Some(attab) = attab.filter(|t| t.len() <= MAX_ATOM_CACHE_ENTRIES) else {
        return BifRet::err(BifErr::BadArg);
    };
    let bytes: Option<Vec<u8>> = {
        let read = env.turn_read();
        read_binary_bytes_any_offset(&read, read.brand(args[1].raw(BIF_RAW)))
    };
    let Some(body) = bytes
        .as_deref()
        .and_then(|b| b.strip_prefix(&[ETF_VERSION_MAGIC]))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let local_id = VmIdentity::new(env.meta.atoms, "nonode@nohost", 0);
    let ctx = EtfContext {
        atoms: env.meta.atoms,
        nodes: &env.meta.ets.nodes,
        local_id: &local_id,
        cold_table: Some(env.meta.resources),
    };
    match decode_dist_body_to_heap(
        body,
        &attab,
        false,
        &mut env.ctx.heap,
        ctx,
        EtfDecodeOpts::default(),
        None,
    ) {
        Ok((term, _)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, term)),
        Err(_) => BifRet::err(BifErr::BadArg),
    }
}
