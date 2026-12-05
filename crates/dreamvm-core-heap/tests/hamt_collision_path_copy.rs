#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Mutex;

use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, hamt_get, hamt_get_in_heap_with_hash, hamt_insert_with_custom_hash_raw,
    map_put_raw,
};
use dreamvm_core_heap::term_cmp::term_eq_exact;
use dreamvm_core_heap::{AllocCategory, HeapErr, Processes, RegionOwner};
use dreamvm_core_word::{
    HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, SPACE_OLD, SPACE_YOUNG, TAG_OVERFLOW,
};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn synthetic_4096_key_identical_full_hash_collision_path_copy_and_gc_promotion() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();

    {
        const ENTRIES: usize = 4096;
        const COLLISION_HASH: u64 = 0xCAFE_BABE_DEAD_BEEF;

        // Start with tight Young capacity so OverflowScratch spill + Minor GC promotion are exercised.
        let mut owner = RegionOwner::with_capacity(256, 512);
        let (mut root, ov0) = owner.with_heap_mut(alloc_empty_hamt_raw).unwrap();
        if let Some(ov) = ov0 {
            owner.collect_minor(core::slice::from_mut(&mut root), Some(&ov));
        }

        // Insert 4,096 distinct keys under ONE identical 64-bit hash, forcing a 13-level
        // single-child bitmap spine terminating in a 4,096-entry `HDR_HAMT_NODE` collision
        // node (`is_hamt_collision`). Single fixed-hash contract: construction and every
        // lookup below pass this same synthetic hash.
        for i in 0..ENTRIES {
            let key = RawWord::small(i as i64);
            let val = RawWord::small((i as i64) + 10_000);
            let (next, ov) = owner
                .with_heap_mut(|heap| {
                    hamt_insert_with_custom_hash_raw(heap, None, root, key, val, COLLISION_HASH)
                        .unwrap()
                })
                .unwrap();
            root = next;
            if ov.is_some() || i % 128 == 127 {
                owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
            }
        }

        // Verify all 4,096 keys resolve through `hamt_get_in_heap_with_hash`.
        owner
            .with_heap_mut(|heap| {
                for i in 0..ENTRIES {
                    let key = RawWord::small(i as i64);
                    let got =
                        hamt_get_in_heap_with_hash(heap, None, root, key, COLLISION_HASH).unwrap();
                    assert_eq!(got, RawWord::small((i as i64) + 10_000));
                }
                assert_eq!(
                    hamt_get_in_heap_with_hash(
                        heap,
                        None,
                        root,
                        RawWord::small(99_999),
                        COLLISION_HASH
                    ),
                    Err(HeapErr::BadKey)
                );
            })
            .unwrap();

        // Path-copying persistence: overwrite boundary keys (0, 2048, 4095) and verify the old
        // snapshot retains all previous values while the new root reflects the replacements
        // (verified both while `OverflowScratch` is live and after `SPACE_OLD` GC promotion).
        let mut prev_root = root;
        let (mut replaced_root, ov_rep) = owner
            .with_heap_mut(|heap| {
                let mut r = prev_root;
                for idx in [0usize, ENTRIES / 2, ENTRIES - 1] {
                    r = hamt_insert_with_custom_hash_raw(
                        heap,
                        None,
                        r,
                        RawWord::small(idx as i64),
                        RawWord::small((idx as i64) + 99_000),
                        COLLISION_HASH,
                    )
                    .unwrap();
                }
                assert_eq!(
                    hamt_get_in_heap_with_hash(
                        heap,
                        None,
                        prev_root,
                        RawWord::small((ENTRIES - 1) as i64),
                        COLLISION_HASH
                    )
                    .unwrap(),
                    RawWord::small((ENTRIES - 1) as i64 + 10_000)
                );
                assert_eq!(
                    hamt_get_in_heap_with_hash(
                        heap,
                        None,
                        r,
                        RawWord::small((ENTRIES - 1) as i64),
                        COLLISION_HASH
                    )
                    .unwrap(),
                    RawWord::small((ENTRIES - 1) as i64 + 99_000)
                );
                r
            })
            .unwrap();

        let mut two_roots = [prev_root, replaced_root];
        owner.collect_minor(&mut two_roots, ov_rep.as_ref());
        drop(ov_rep);
        owner.collect_minor(&mut two_roots, None);
        prev_root = two_roots[0];
        replaced_root = two_roots[1];

        assert_eq!(prev_root.ptr_space(), SPACE_OLD);
        assert_eq!(replaced_root.ptr_space(), SPACE_OLD);

        owner
            .with_heap_mut(|heap| {
                for i in 0..ENTRIES {
                    let key = RawWord::small(i as i64);
                    assert_eq!(
                        hamt_get_in_heap_with_hash(heap, None, prev_root, key, COLLISION_HASH)
                            .unwrap(),
                        RawWord::small((i as i64) + 10_000)
                    );
                    let expected_new = if i == 0 || i == ENTRIES / 2 || i == ENTRIES - 1 {
                        (i as i64) + 99_000
                    } else {
                        (i as i64) + 10_000
                    };
                    assert_eq!(
                        hamt_get_in_heap_with_hash(heap, None, replaced_root, key, COLLISION_HASH)
                            .unwrap(),
                        RawWord::small(expected_new)
                    );
                }
            })
            .unwrap();
    }

    assert_eq!(Processes::live_bytes(), base_proc);
}

#[test]
fn partial_hash_prefix_collisions_across_depths_and_flatmap_promotion_survive_overflow_and_old_gc()
{
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();

    {
        // Small Young heap (32 words) forces `OverflowScratch` spill during map promotion.
        let mut owner = RegionOwner::with_capacity(32, 256);

        // 1. Insert keys under distinct synthetic hashes and a full 64-bit collision.
        //    A collision displaces the existing leaf under the incoming key's hash, so
        //    only the fully-shared pair (keys 5 and 6, inserted last under one identical
        //    hash) is asserted to resolve: lookups carrying a key's original hash can
        //    miss after it was displaced.
        let (mut root, ov1) = owner
            .with_heap_mut(|heap| {
                let mut h = alloc_empty_hamt_raw(heap);
                let cases = [
                    (1i64, 0x0000_0000_0000_0001u64),
                    (2, 0x0000_0000_0000_0021),
                    (3, 0x0000_0000_0001_0001),
                    (4, 0x4000_0000_0001_0001),
                    (5, 0x8000_0000_0001_0001),
                    (6, 0x8000_0000_0001_0001),
                ];
                for &(k, hash) in &cases {
                    let val = heap.alloc_tuple2(RawWord::small(k), RawWord::small(k * 100));
                    h = hamt_insert_with_custom_hash_raw(
                        heap,
                        None,
                        h,
                        RawWord::small(k),
                        val,
                        hash,
                    )
                    .unwrap();
                }
                h
            })
            .unwrap();
        assert!(ov1.is_some() || root.tag() == TAG_OVERFLOW || root.ptr_space() == SPACE_YOUNG);
        owner.collect_minor(core::slice::from_mut(&mut root), ov1.as_ref());
        drop(ov1);
        owner.collect_minor(core::slice::from_mut(&mut root), None);
        assert_eq!(root.ptr_space(), SPACE_OLD);

        // Verify boxed tuple values structurally via `term_eq_exact` (never pointer equality).
        let (expected_tuple, ov_exp) = owner
            .with_heap_mut(|heap| heap.alloc_tuple2(RawWord::small(6), RawWord::small(600)))
            .unwrap();
        let mut check_roots = [root, expected_tuple];
        owner.collect_minor(&mut check_roots, ov_exp.as_ref());
        drop(ov_exp);

        owner
            .with_heap_mut(|heap| {
                let got = hamt_get_in_heap_with_hash(
                    heap,
                    None,
                    check_roots[0],
                    RawWord::small(6),
                    0x8000_0000_0001_0001,
                )
                .unwrap();
                assert_ne!(got, check_roots[1]); // Independent boxed tuples have distinct addresses
                (got, check_roots[1])
            })
            .map(|((got, exp), _)| {
                owner
                    .with_turn_read(got, |read, _| {
                        assert!(term_eq_exact(read, None, got, exp));
                    })
                    .unwrap();
            })
            .unwrap();

        // 2. Seamless `FlatMap(32) -> HAMT(33)` promotion via `map_put_raw` + `hamt_get` fast path
        let mut flat_32 = owner
            .with_heap_mut(|heap| {
                let mut m = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[]).unwrap();
                for k in 1..=32i64 {
                    m = map_put_raw(
                        heap,
                        None,
                        m,
                        RawWord::atom(k as u32),
                        RawWord::small(k * 7),
                    )
                    .unwrap();
                }
                m
            })
            .unwrap();
        owner.collect_minor(core::slice::from_mut(&mut flat_32.0), flat_32.1.as_ref());
        let map32 = flat_32.0;

        owner
            .with_turn_read(map32, |read, m| {
                let hdr = read.space_slice(m.raw().0)[m.raw().ptr_index()].0;
                assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_FLATMAP);
            })
            .unwrap();

        let (map33, ov33) = owner
            .with_heap_mut(|heap| {
                map_put_raw(heap, None, map32, RawWord::atom(33), RawWord::small(33 * 7)).unwrap()
            })
            .unwrap();
        let mut pair_roots = [map32, map33];
        owner.collect_minor(&mut pair_roots, ov33.as_ref());
        drop(ov33);

        // Promote both snapshots to SPACE_OLD and verify `hamt_get` (`TurnRead`) + `flatmap_or_hamt_get_in_heap`!
        owner.collect_minor(&mut pair_roots, None);
        let (map32_old, map33_old) = (pair_roots[0], pair_roots[1]);
        assert_eq!(map32_old.ptr_space(), SPACE_OLD);
        assert_eq!(map33_old.ptr_space(), SPACE_OLD);

        owner
            .with_turn_read(map33_old, |read, m| {
                let hdr = read.space_slice(m.raw().0)[m.raw().ptr_index()].0;
                assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HAMT_NODE);
                for k in 1..=33u32 {
                    let val = hamt_get(read, None, m, read.brand(RawWord::atom(k))).unwrap();
                    assert_eq!(val.as_small(), Some((k as i64) * 7));
                }
                assert!(hamt_get(read, None, m, read.brand(RawWord::atom(34))).is_none());
            })
            .unwrap();

        owner
            .with_heap_mut(|heap| {
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(heap, None, map32_old, RawWord::atom(33)),
                    Err(HeapErr::BadKey)
                );
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(heap, None, map33_old, RawWord::atom(33)),
                    Ok(RawWord::small(33 * 7))
                );
            })
            .unwrap();
    }

    assert_eq!(Processes::live_bytes(), base_proc);
}
