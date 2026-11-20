//! Direct zero-alloc Micro-Core `CoreBifRegistration` entries for `maps:update/3`,
//! `maps:take/2`, and `maps:from_keys/2`.

use dreamvm_core_bif::compat_v1_shim::ListWalkThenBuild;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_sharing_keys,
    alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_core_heap::region::{HeapErr, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{collect_map_pairs, flatmap_key_cmp, term_eq_exact};
use dreamvm_core_word::{
    ATOM_ERROR, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};

fn is_map_word(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> bool {
    if w.tag() != TAG_BOXED {
        return false;
    }
    let read = env.turn_read();
    read.space_slice(w.0)
        .get(w.ptr_index())
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

fn build_sorted_map(
    heap: &mut dreamvm_core_heap::HeapMut<'_>,
    pairs: &[(RawWord, RawWord)],
) -> Result<RawWord, HeapErr> {
    if pairs.len() <= MAX_FLATMAP_ARITY {
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
        let flags = compute_flatmap_flags(&keys);
        let kt_word = alloc_flatmap_keys(heap, &keys);
        alloc_flatmap_with_descriptor_raw(heap, flags, kt_word, &vals)
    } else {
        let mut acc = alloc_empty_hamt_raw(heap);
        for &(k, v) in pairs {
            acc = hamt_insert_raw(heap, acc, k, v)?;
        }
        Ok(acc)
    }
}

fn cbif_maps_update<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v, val_v, map_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let map_w = map_v.raw();
    let key_w = key_v.raw();
    if !is_map_word(env, map_w) {
        env.bad_culprit = map_w;
        return BifRet::err(BifErr::BadMap);
    }
    let updated = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map_w);
        let Some(pos) = pairs
            .iter()
            .position(|(k, _)| term_eq_exact(&read, *k, key_w))
        else {
            env.bad_culprit = key_w;
            return BifRet::err(BifErr::BadKey);
        };
        if pairs[pos].1 == val_v.raw() {
            // OTP returns the map itself when the key already holds this value.
            return BifRet::ok(*map_v);
        }
        pairs[pos].1 = val_v.raw();
        pairs
    };
    match build_sorted_map(&mut env.ctx.heap, &updated) {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

fn cbif_maps_take<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v, map_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let map_w = map_v.raw();
    let key_w = key_v.raw();
    if !is_map_word(env, map_w) {
        env.bad_culprit = map_w;
        return BifRet::err(BifErr::BadMap);
    }
    let taken = {
        let read = env.turn_read();
        let mut pairs = collect_map_pairs(&read, map_w);
        match pairs
            .iter()
            .position(|(k, _)| term_eq_exact(&read, *k, key_w))
        {
            Some(pos) => {
                let (_, v) = pairs.remove(pos);
                Some((v, pairs))
            }
            None => None,
        }
    };
    let Some((val_w, rem_pairs)) = taken else {
        return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_ERROR)));
    };
    let Ok(rem_map) = build_sorted_map(&mut env.ctx.heap, &rem_pairs) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let top = env.ctx.heap.young_top;
    let tup = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 3) {
        dst[0] = RawWord::tuple_header(2);
        dst[1] = val_w;
        dst[2] = rem_map;
        env.ctx.heap.young_top = top + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_tuple(&[val_w, rem_map])
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

/// Lists longer than this build `maps:from_keys/2` across slices.
const FROM_KEYS_YIELD_THRESHOLD: usize = 4096;

fn cbif_maps_from_keys<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [keys_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let args = [keys_v.raw(), val_v.raw()];
    if ListWalkThenBuild::longer_than(&env.ctx.heap, args[0], FROM_KEYS_YIELD_THRESHOLD) {
        return ListWalkThenBuild::start(&args, 0, maps_from_keys);
    }
    maps_from_keys(env.ctx, env.atoms, &args)
}

/// `maps:from_keys(Keys, Value)` over `args = [Keys, Value]`.
fn maps_from_keys<'call>(
    ctx: &mut dreamvm_core_bif::BifCtx<'call>,
    atoms: &dreamvm_core_word::AtomTable,
    args: &[RawWord],
) -> BifRet<'call> {
    let (keys_w, val_w) = (args[0], args[1]);
    let pairs = {
        let heap = &ctx.heap;
        let read = dreamvm_core_heap::TurnRead::new(
            [&heap.young[..heap.young_top], &*heap.old, heap.lit, &[]],
            heap.bins,
        );
        let mut cur = keys_w;
        let mut keys = Vec::new();
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                return BifRet::err(BifErr::BadArg);
            };
            keys.push(h.raw());
            cur = t.raw();
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
        keys.sort_by(|ka, kb| flatmap_key_cmp(&read, Some(atoms), *ka, *kb));
        let mut deduped: Vec<(RawWord, RawWord)> = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(last) = deduped.last_mut()
                && term_eq_exact(&read, last.0, k)
            {
                last.1 = val_w;
            } else {
                deduped.push((k, val_w));
            }
        }
        deduped
    };
    match build_sorted_map(&mut ctx.heap, &pairs) {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "maps",
        function: "update",
        arity: 3,
        base_cost: 2,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_maps_update,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_maps_update"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "maps",
        function: "take",
        arity: 2,
        base_cost: 2,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_maps_take,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_maps_take"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "maps",
        function: "from_keys",
        arity: 2,
        base_cost: 3,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_maps_from_keys,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_maps_from_keys"),
    }
}

/// Link anchor retaining `maps:*` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_maps_update as *const (),
        cbif_maps_take as *const (),
        cbif_maps_from_keys as *const (),
    ];
    core::hint::black_box(fns).len()
}
