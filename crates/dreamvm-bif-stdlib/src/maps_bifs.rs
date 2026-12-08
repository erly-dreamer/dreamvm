//! Direct zero-alloc `CoreBifRegistration` entries for `maps:update/3`,
//! `maps:take/2`, and `maps:from_keys/2`.

use crate::yielding_maps;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::compare::beam_eq_exact_in_heap;
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw, find_atom_key_fast,
};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, hamt_insert_raw, hamt_take_raw, hamt_update_existing_raw,
};
use dreamvm_core_heap::region::{HeapErr, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{map_key_cmp, term_eq_exact};
use dreamvm_core_word::{
    ATOM_ERROR, AtomTable, FLATMAP_FLAG_ALL_ATOMS, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK,
    HDR_TUPLE, HeaderWord, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

#[inline]
fn find_flatmap_key_in_heap(
    heap: &dreamvm_core_heap::region::HeapMut<'_>,
    atoms: Option<&AtomTable>,
    keys: &[RawWord],
    key: RawWord,
) -> Option<usize> {
    if key.is_atom() {
        find_atom_key_fast(keys, key)
    } else if (key.0 & 0b110) == 0 {
        keys.iter().position(|&k| k == key)
    } else {
        keys.iter()
            .position(|&k| beam_eq_exact_in_heap(heap, atoms, k, key))
    }
}

fn cbif_maps_update<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v, val_v, map_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let map_w = map_v.raw(BIF_RAW);
    let key_w = key_v.raw(BIF_RAW);
    let val_w = val_v.raw(BIF_RAW);

    let hdr = {
        let Some(tail) = env.ctx.heap.object_tail(map_w, TAG_BOXED) else {
            env.bad_culprit = map_w;
            return BifRet::err(BifErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            env.bad_culprit = map_w;
            return BifRet::err(BifErr::BadMap);
        };
        hdr_w.0
    };

    match hdr & HDR_SUBTAG_MASK {
        HDR_HAMT_NODE => {
            match hamt_update_existing_raw(
                &mut env.ctx.heap,
                Some(env.meta.atoms),
                map_w,
                key_w,
                val_w,
            ) {
                Ok(Some(updated)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, updated)),
                Ok(None) => {
                    env.bad_culprit = key_w;
                    BifRet::err(BifErr::BadKey)
                }
                Err(HeapErr::BadMap) => {
                    env.bad_culprit = map_w;
                    BifRet::err(BifErr::BadMap)
                }
                Err(_) => BifRet::err(BifErr::SystemLimit),
            }
        }
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                env.bad_culprit = map_w;
                return BifRet::err(BifErr::BadMap);
            }
            if arity == 0 {
                env.bad_culprit = key_w;
                return BifRet::err(BifErr::BadKey);
            }
            let flags = HeaderWord(hdr).flags();
            let mut vals_buf = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let (keys_word, pos) = {
                let heap = &env.ctx.heap;
                let Some(map_words) = heap
                    .object_tail(map_w, TAG_BOXED)
                    .and_then(|t| t.get(..2 + arity))
                else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let keys_word = map_words[1];
                let Some(keys_tail) = heap.object_tail(keys_word, TAG_TUPLE) else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let Some(&kt_hdr) = keys_tail.first() else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                    || RawWord::header_payload(kt_hdr.0) != arity
                {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                }
                let Some(keys) = keys_tail.get(1..1 + arity) else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let Some(pos) = find_flatmap_key_in_heap(heap, Some(env.meta.atoms), keys, key_w)
                else {
                    env.bad_culprit = key_w;
                    return BifRet::err(BifErr::BadKey);
                };
                if map_words[2 + pos] == val_w {
                    // OTP returns the map itself when the key already holds this value.
                    return BifRet::ok(*map_v);
                }
                vals_buf[..arity].copy_from_slice(&map_words[2..2 + arity]);
                (keys_word, pos)
            };
            vals_buf[pos] = val_w;
            match alloc_flatmap_with_descriptor_raw(
                &mut env.ctx.heap,
                flags,
                keys_word,
                &vals_buf[..arity],
            ) {
                Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
                Err(_) => BifRet::err(BifErr::SystemLimit),
            }
        }
        _ => {
            env.bad_culprit = map_w;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn alloc_take_tuple<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val_w: RawWord,
    rem_map: RawWord,
) -> BifRet<'call> {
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
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
}

fn cbif_maps_take<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [key_v, map_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let map_w = map_v.raw(BIF_RAW);
    let key_w = key_v.raw(BIF_RAW);

    let hdr = {
        let Some(tail) = env.ctx.heap.object_tail(map_w, TAG_BOXED) else {
            env.bad_culprit = map_w;
            return BifRet::err(BifErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            env.bad_culprit = map_w;
            return BifRet::err(BifErr::BadMap);
        };
        hdr_w.0
    };

    match hdr & HDR_SUBTAG_MASK {
        HDR_HAMT_NODE => match hamt_take_raw(&mut env.ctx.heap, Some(env.meta.atoms), map_w, key_w)
        {
            Ok(Some((val_w, rem_map))) => alloc_take_tuple(env, val_w, rem_map),
            Ok(None) => BifRet::ok(BifVal::from_raw_unchecked_call(
                BIF_RAW,
                RawWord::atom(ATOM_ERROR),
            )),
            Err(HeapErr::BadMap) => {
                env.bad_culprit = map_w;
                BifRet::err(BifErr::BadMap)
            }
            Err(_) => BifRet::err(BifErr::SystemLimit),
        },
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                env.bad_culprit = map_w;
                return BifRet::err(BifErr::BadMap);
            }
            if arity == 0 {
                return BifRet::ok(BifVal::from_raw_unchecked_call(
                    BIF_RAW,
                    RawWord::atom(ATOM_ERROR),
                ));
            }
            let was_all_atoms = (HeaderWord(hdr).flags() & FLATMAP_FLAG_ALL_ATOMS) != 0;
            let mut rem_keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let mut rem_vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let val_w = {
                let heap = &env.ctx.heap;
                let Some(map_words) = heap
                    .object_tail(map_w, TAG_BOXED)
                    .and_then(|t| t.get(..2 + arity))
                else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let keys_word = map_words[1];
                let Some(keys_tail) = heap.object_tail(keys_word, TAG_TUPLE) else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let Some(&kt_hdr) = keys_tail.first() else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                    || RawWord::header_payload(kt_hdr.0) != arity
                {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                }
                let Some(keys) = keys_tail.get(1..1 + arity) else {
                    env.bad_culprit = map_w;
                    return BifRet::err(BifErr::BadMap);
                };
                let Some(pos) = find_flatmap_key_in_heap(heap, Some(env.meta.atoms), keys, key_w)
                else {
                    return BifRet::ok(BifVal::from_raw_unchecked_call(
                        BIF_RAW,
                        RawWord::atom(ATOM_ERROR),
                    ));
                };
                let vals = &map_words[2..2 + arity];
                let taken_v = vals[pos];
                rem_keys[..pos].copy_from_slice(&keys[..pos]);
                rem_keys[pos..arity - 1].copy_from_slice(&keys[pos + 1..arity]);
                rem_vals[..pos].copy_from_slice(&vals[..pos]);
                rem_vals[pos..arity - 1].copy_from_slice(&vals[pos + 1..arity]);
                taken_v
            };
            let new_arity = arity - 1;
            let flags = compute_flatmap_flags(&rem_keys[..new_arity]);
            // A mixed map whose non-atom key was just removed now becomes an all-atom flatmap;
            // re-order into ascending `RawWord::atom(idx).0` order on a stack array.
            if !was_all_atoms && new_arity > 1 && (flags & FLATMAP_FLAG_ALL_ATOMS) != 0 {
                let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
                for i in 0..new_arity {
                    pairs[i] = (rem_keys[i], rem_vals[i]);
                }
                pairs[..new_arity].sort_unstable_by_key(|(k, _)| k.0);
                for i in 0..new_arity {
                    rem_keys[i] = pairs[i].0;
                    rem_vals[i] = pairs[i].1;
                }
            }
            let kt_word = alloc_flatmap_keys(&mut env.ctx.heap, &rem_keys[..new_arity]);
            let Ok(rem_map) = alloc_flatmap_with_descriptor_raw(
                &mut env.ctx.heap,
                flags,
                kt_word,
                &rem_vals[..new_arity],
            ) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            alloc_take_tuple(env, val_w, rem_map)
        }
        _ => {
            env.bad_culprit = map_w;
            BifRet::err(BifErr::BadMap)
        }
    }
}

fn cbif_maps_from_keys<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [keys_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let val_w = val_v.raw(BIF_RAW);
    if yielding_maps::list_builds_in_slices(&env.ctx.heap, keys_v.raw(BIF_RAW)) {
        return yielding_maps::FromList::start_keys(keys_v.raw(BIF_RAW), val_w);
    }

    // Zero-`Vec` stack fast path for `<= MAX_FLATMAP_ARITY` (32) keys.
    let mut stack_keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
    let mut stack_len = 0usize;
    let mut spilled: Option<Vec<RawWord>> = None;
    {
        let read = env.turn_read();
        let mut cur = keys_v.raw(BIF_RAW);
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                return BifRet::err(BifErr::BadArg);
            };
            if let Some(vec) = spilled.as_mut() {
                vec.push(h.raw());
            } else if stack_len < MAX_FLATMAP_ARITY {
                stack_keys[stack_len] = h.raw();
                stack_len += 1;
            } else {
                let mut vec = Vec::with_capacity(MAX_FLATMAP_ARITY * 2);
                vec.extend_from_slice(&stack_keys[..stack_len]);
                vec.push(h.raw());
                spilled = Some(vec);
            }
            cur = t.raw();
        }
        if !cur.is_nil() {
            return BifRet::err(BifErr::BadArg);
        }
        let slice = match spilled.as_mut() {
            Some(vec) => vec.as_mut_slice(),
            None => &mut stack_keys[..stack_len],
        };
        if slice.iter().all(|k| k.is_atom()) {
            slice.sort_unstable_by_key(|k| k.0);
        } else {
            slice.sort_by(|ka, kb| map_key_cmp(&read, Some(env.meta.atoms), *ka, *kb));
        }
        let mut write = 0usize;
        for read_idx in 0..slice.len() {
            let k = slice[read_idx];
            if write > 0 && term_eq_exact(&read, Some(env.meta.atoms), slice[write - 1], k) {
                slice[write - 1] = k;
            } else {
                slice[write] = k;
                write += 1;
            }
        }
        if let Some(vec) = spilled.as_mut() {
            vec.truncate(write);
        } else {
            stack_len = write;
        }
    }

    let unique_keys: &[RawWord] = match spilled.as_deref() {
        Some(vec) => vec,
        None => &stack_keys[..stack_len],
    };
    let heap = &mut env.ctx.heap;
    let res = if unique_keys.len() <= MAX_FLATMAP_ARITY {
        let n = unique_keys.len();
        let vals = [val_w; MAX_FLATMAP_ARITY];
        let flags = compute_flatmap_flags(unique_keys);
        let kt_word = alloc_flatmap_keys(heap, unique_keys);
        alloc_flatmap_with_descriptor_raw(heap, flags, kt_word, &vals[..n])
    } else {
        let mut acc = alloc_empty_hamt_raw(heap);
        for &k in unique_keys {
            match hamt_insert_raw(heap, Some(env.meta.atoms), acc, k, val_w) {
                Ok(next) => acc = next,
                Err(_) => return BifRet::err(BifErr::SystemLimit),
            }
        }
        Ok(acc)
    };
    match res {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::flatmap::{alloc_flatmap_pairs_raw, flatmap_or_hamt_get_in_heap};
    use dreamvm_core_heap::hamt::map_put_raw;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    fn run_cbif<F>(owner: &mut RegionOwner, atoms: &AtomTable, ets: &EtsRegistry, f: F)
    where
        F: for<'ctx, 'call, 'vm> FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>),
    {
        let (_, ov) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), atoms, ets);
                f(&mut env);
            })
            .unwrap();
        assert!(ov.is_none());
    }

    #[test]
    fn maps_update_and_take_cover_flatmap_and_hamt_demotion() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(1 << 16, 1024);

        run_cbif(&mut owner, &atoms, &ets, |env| {
            // 1. FlatMap update: present, identical value (zero alloc), 0 vs 0.0, absent badkey.
            let k0 = RawWord::atom(atoms.intern("k0"));
            let k1 = RawWord::atom(atoms.intern("k1"));
            let k_missing = RawWord::atom(atoms.intern("missing"));
            let fm = alloc_flatmap_pairs_raw(
                &mut env.ctx.heap,
                &[(k0, RawWord::small(0)), (k1, RawWord::small(10))],
            )
            .unwrap();

            // Identical value shares the exact map word with zero allocations.
            let top_before = env.ctx.heap.young_top;
            let same = cbif_maps_update(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k0),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, fm),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_eq!(same, fm);
            assert_eq!(env.ctx.heap.young_top, top_before);

            // Updating 0 with 0.0 must write 0.0 and share the keys tuple.
            let f0 = env.ctx.heap.alloc_float(0.0);
            let upd = cbif_maps_update(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k0),
                    BifVal::from_raw_unchecked_call(BIF_RAW, f0),
                    BifVal::from_raw_unchecked_call(BIF_RAW, fm),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_ne!(upd, fm);
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, upd, k0).unwrap(),
                f0
            );
            assert_eq!(
                env.ctx.heap.object_tail(upd, TAG_BOXED).unwrap()[1],
                env.ctx.heap.object_tail(fm, TAG_BOXED).unwrap()[1],
                "flatmap update shares keys tuple"
            );

            // Absent key returns BadKey with bad_culprit set.
            let err = cbif_maps_update(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k_missing),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, fm),
                ],
            )
            .into_result();
            assert_eq!(err, Err(BifErr::BadKey));
            assert_eq!(env.bad_culprit, k_missing);

            // FlatMap take: present and absent.
            let miss = cbif_maps_take(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k_missing),
                    BifVal::from_raw_unchecked_call(BIF_RAW, fm),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_eq!(miss, RawWord::atom(ATOM_ERROR));

            let tup = cbif_maps_take(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k0),
                    BifVal::from_raw_unchecked_call(BIF_RAW, upd),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            let tup_tail = env.ctx.heap.object_tail(tup, TAG_TUPLE).unwrap();
            assert_eq!(tup_tail[1], f0);
            let rem = tup_tail[2];
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, rem, k1).unwrap(),
                RawWord::small(10)
            );
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, rem, k0),
                Err(HeapErr::BadKey)
            );

            // 2. HAMT (> 32 keys) update and take (40 -> 39 and 33 -> 32 demotion).
            let mut m = alloc_flatmap_pairs_raw(&mut env.ctx.heap, &[]).unwrap();
            for i in 0..40i64 {
                m = map_put_raw(
                    &mut env.ctx.heap,
                    None,
                    m,
                    RawWord::small(i),
                    RawWord::small(i * 2),
                )
                .unwrap();
            }
            assert_eq!(
                env.ctx.heap.object_tail(m, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK,
                HDR_HAMT_NODE
            );

            // Identical value on HAMT: zero heap allocations.
            let h_top_before = env.ctx.heap.young_top;
            let h_same = cbif_maps_update(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, m),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_eq!(h_same, m);
            assert_eq!(env.ctx.heap.young_top, h_top_before);

            // 0 -> 0.0 on HAMT writes 0.0.
            let h_upd = cbif_maps_update(
                env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, f0),
                    BifVal::from_raw_unchecked_call(BIF_RAW, m),
                ],
            )
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, h_upd, RawWord::small(0)).unwrap(),
                f0
            );
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, m, RawWord::small(0)).unwrap(),
                RawWord::small(0)
            );

            // Absent key on HAMT -> BadKey.
            assert_eq!(
                cbif_maps_update(
                    env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(999)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, h_upd),
                    ],
                )
                .into_result(),
                Err(BifErr::BadKey)
            );

            // Absent key take on HAMT -> error.
            assert_eq!(
                cbif_maps_take(
                    env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(999)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, h_upd),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(BIF_RAW),
                RawWord::atom(ATOM_ERROR)
            );

            // Take 40 -> 39..33 stays HAMT, then 33 -> 32 demotes to FlatMap.
            let mut cur = h_upd;
            for k in (32..40i64).rev() {
                let res_tup = cbif_maps_take(
                    env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(k)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, cur),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
                let tt = env.ctx.heap.object_tail(res_tup, TAG_TUPLE).unwrap();
                assert_eq!(tt[1], RawWord::small(k * 2));
                cur = tt[2];
                let sub = env.ctx.heap.object_tail(cur, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK;
                if k > 32 {
                    assert_eq!(sub, HDR_HAMT_NODE);
                } else {
                    assert_eq!(sub, HDR_FLATMAP);
                }
            }
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, cur, RawWord::small(0)).unwrap(),
                f0
            );
            for k in 1..32i64 {
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, cur, RawWord::small(k))
                        .unwrap(),
                    RawWord::small(k * 2)
                );
            }
        });
    }

    #[test]
    fn core_maps_bifs_register_in_inventory() {
        let _ = crate::core_bif_link_anchor();
        for &(m, f, a) in &[
            ("maps", "update", 3u8),
            ("maps", "take", 2u8),
            ("maps", "from_keys", 2u8),
        ] {
            let r = inventory::iter::<dreamvm_core_bif::CoreBifRegistration>()
                .find(|r| r.module == m && r.function == f && r.arity == u32::from(a))
                .unwrap_or_else(|| panic!("missing {m}:{f}/{a} in inventory"));
            assert_eq!(r.native_impl, "dreamvm-bif-stdlib");
        }
        for &(m, f, a) in &[
            ("maps", "from_list", 1u8),
            ("maps", "to_list", 1u8),
            ("maps", "keys", 1u8),
            ("maps", "values", 1u8),
        ] {
            assert!(
                crate::ExtStdlibBifRegistry::resolve_by_names(m, f, a).is_some(),
                "missing {m}:{f}/{a} in EXT_STDLIB_BIF_TABLE"
            );
        }
        for &(m, f, a) in &[
            ("maps", "get", 2u8),
            ("maps", "get", 3u8),
            ("maps", "find", 2u8),
            ("maps", "is_key", 2u8),
            ("maps", "put", 3u8),
            ("maps", "remove", 2u8),
            ("maps", "merge", 2u8),
        ] {
            assert!(
                dreamvm_core_bif::CoreBifRegistry::resolve_by_names(m, f, a).is_some(),
                "missing {m}:{f}/{a} in CoreBifRegistry"
            );
        }
    }
}
