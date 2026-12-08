//! Readers resolve a term the same way whether it lives in `Young`, `Old`, overflow, or the
//! literal pool, including a literal newer than the scope's own snapshot.
#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::collections::BTreeMap;
use std::sync::Arc;

use dreamvm_core_heap::bigint::{BigInt, from_i128, read_bigint_view, view_bigint_in_heap};
use dreamvm_core_heap::binary::{
    BinBytes, alloc_binary_raw, alloc_sub_bin_raw, read_binary_any_offset, read_whole_byte_len,
    try_alloc_binary_raw,
};
use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, cold_handle_header};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
    flatmap_entries_in_heap, flatmap_keys_word, map_get_atom,
};
use dreamvm_core_heap::hamt::{
    HamtDfs, alloc_empty_hamt_raw, alloc_hamt_from_pairs, binary_key_hash, champ_header,
    dream_map_hash64, for_each_hamt_pair_raw, hamt_get, hamt_insert_with_custom_hash_raw,
    hamt_words_bound, map_put_raw,
};
use dreamvm_core_heap::literal_pool::{LiteralPool, MAX_PINNED_DESCRIPTOR_WORDS};
use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
use dreamvm_core_heap::region::for_each_cold_carrier;
use dreamvm_core_heap::{
    HeapErr, HeapMut, IsolateMemoryQuota, IsolateQuotaAccount, RegionOwner, with_isolate_quota,
};
use dreamvm_core_word::{AtomTable, RawWord, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_OVERFLOW};

/// Builds a term in each space and checks it inside the scope that can name it.
fn in_each_space(
    build: impl Fn(&mut HeapMut<'_>) -> RawWord,
    check: impl Fn(&mut HeapMut<'_>, RawWord),
) {
    let mut owner = RegionOwner::with_capacity(32_768, 4096);
    let (mut root, spilled) = owner
        .with_heap_mut(|heap| {
            let root = build(heap);
            assert_eq!(root.ptr_space(), SPACE_YOUNG);
            check(heap, root);
            root
        })
        .unwrap();
    assert!(spilled.is_none());

    for _ in 0..3 {
        owner.collect_minor(core::slice::from_mut(&mut root), None);
    }
    assert_eq!(root.ptr_space(), SPACE_OLD);
    owner.with_heap_mut(|heap| check(heap, root)).unwrap();

    // `get` hands back a literal this scope's own snapshot does not cover yet.
    let atoms = AtomTable::new();
    let terms = CorePersistentTermTable::new();
    let key = RawWord::small(1);
    owner
        .with_heap_mut(|heap| terms.put(heap, &atoms, key, root).unwrap())
        .unwrap();
    owner
        .with_heap_mut(|heap| {
            let literal = terms.get(heap, &atoms, key).unwrap();
            assert_eq!(literal.ptr_space(), SPACE_LITERAL);
            assert!(literal.ptr_index() >= heap.lit.len());
            check(heap, literal);
        })
        .unwrap();

    let mut full = RegionOwner::with_capacity(8, 0);
    full.with_heap_mut(|heap| {
        while !heap.has_overflow() {
            heap.alloc_cons(RawWord::small(0), RawWord::NIL);
        }
        let _ = heap.alloc_float(0.0);
        let root = build(heap);
        assert_eq!(root.tag(), TAG_OVERFLOW);
        check(heap, root);
    })
    .unwrap();
}

fn assert_bytes(heap: &HeapMut<'_>, bin: RawWord, expect: &[u8]) {
    let bytes = BinBytes::in_heap(heap, bin).unwrap();
    assert_eq!(bytes.len(), expect.len());
    assert!((0..expect.len()).all(|i| bytes.get(i) == Some(expect[i])));
    assert_eq!(bytes.get(expect.len()), None);
    assert_eq!(bytes.read().unwrap().as_slice(), expect);
    if let Some(slice) = bytes.borrowed() {
        assert_eq!(slice, expect);
    }

    let read = heap.turn_read();
    let word = read.brand(bin);
    assert_eq!(read_whole_byte_len(&read, word), Some(expect.len()));
    assert_eq!(
        read_binary_any_offset(&read, word).unwrap().as_slice(),
        expect
    );
    let in_turn = BinBytes::in_turn(&read, word).unwrap();
    for bytes in [&bytes, &in_turn] {
        let mut copied = vec![0xAA; expect.len()];
        bytes.copy_to(&mut copied);
        assert_eq!(copied, expect);
    }
}

#[test]
fn binaries_and_sub_binaries_read_in_every_space() {
    let data: Vec<u8> = (0..200u8).map(|b| b.wrapping_mul(37)).collect();
    // 60 bytes stay on the heap; 200 go off it.
    for root_len in [60usize, 200] {
        let root = &data[..root_len];
        in_each_space(
            |heap| alloc_binary_raw(heap, root),
            |heap, bin| assert_bytes(heap, bin, root),
        );
        in_each_space(
            |heap| {
                let bin = alloc_binary_raw(heap, root);
                alloc_sub_bin_raw(heap, 0, 0, bin, 3, root_len - 5).unwrap()
            },
            |heap, bin| assert_bytes(heap, bin, &root[3..root_len - 2]),
        );
        let shifted: Vec<u8> = root[2..]
            .windows(2)
            .map(|w| (w[0] << 3) | (w[1] >> 5))
            .collect();
        in_each_space(
            |heap| {
                let bin = alloc_binary_raw(heap, root);
                alloc_sub_bin_raw(heap, 0, 3, bin, 2, root_len - 3).unwrap()
            },
            |heap, bin| assert_bytes(heap, bin, &shifted),
        );
        // Empty, and starting mid-byte at the very end of the root.
        in_each_space(
            |heap| {
                let bin = alloc_binary_raw(heap, root);
                alloc_sub_bin_raw(heap, 0, 3, bin, root_len - 1, 0).unwrap()
            },
            |heap, bin| assert_bytes(heap, bin, &[]),
        );
    }
}

#[test]
fn bin_bytes_borrows_only_aligned_off_heap_bytes_and_rejects_bitstrings() {
    let mut owner = RegionOwner::with_capacity(256, 0);
    owner
        .with_heap_mut(|heap| {
            let long = alloc_binary_raw(heap, &[7; 100]);
            let short = alloc_binary_raw(heap, &[7; 10]);
            let shifted = alloc_sub_bin_raw(heap, 0, 1, long, 0, 90).unwrap();
            let empty = alloc_binary_raw(heap, &[]);
            let bits = alloc_sub_bin_raw(heap, 3, 0, long, 0, 4).unwrap();
            let borrows = |raw| BinBytes::in_heap(heap, raw).unwrap().borrowed().is_some();
            assert!(borrows(long));
            assert!(borrows(empty));
            assert!(!borrows(short));
            assert!(!borrows(shifted));
            assert!(BinBytes::in_heap(heap, bits).is_none());
            assert!(BinBytes::in_heap(heap, RawWord::small(1)).is_none());
        })
        .unwrap();
}

#[test]
fn bigints_floats_tuples_and_lists_read_in_every_space() {
    for value in [i128::MAX, i128::MIN + 1, 1i128 << 64, -(1i128 << 61)] {
        in_each_space(
            |heap| from_i128(heap, value),
            |heap, big| {
                let view = view_bigint_in_heap(heap, big).unwrap();
                assert_eq!(view.to_bigint(), BigInt::from(value));
                let read = heap.turn_read();
                let view = read_bigint_view(&read, read.brand(big)).unwrap();
                assert_eq!(view.to_bigint(), BigInt::from(value));
            },
        );
    }
    in_each_space(
        |heap| {
            let float = heap.alloc_float(2.5);
            let list = heap.alloc_word_list(&[float]);
            heap.alloc_tuple(&[RawWord::small(1), list])
        },
        |heap, tuple| {
            let read = heap.turn_read();
            let tuple = read.brand(tuple);
            assert_eq!(read.tuple_arity(tuple), Some(2));
            let list = read.tuple_element_1based(tuple, 2).unwrap();
            assert!(read.tuple_element_1based(tuple, 3).is_none());
            let [head, tail] = read.cons_pair(list.raw()).unwrap();
            assert_eq!(read.as_float(read.brand(head)), Some(2.5));
            assert_eq!(tail, RawWord::NIL);
        },
    );
}

#[test]
fn flatmaps_read_in_every_space() {
    in_each_space(
        |heap| {
            let pairs: Vec<_> = (1..=5u32)
                .map(|k| (RawWord::atom(k), RawWord::small(i64::from(k) * 10)))
                .collect();
            alloc_flatmap_pairs_raw(heap, &pairs).unwrap()
        },
        |heap, map| {
            let (keys, vals) = flatmap_entries_in_heap(heap, map).unwrap();
            assert_eq!((keys.len(), vals.len()), (5, 5));
            let read = heap.turn_read();
            let mut ic = 0;
            for _ in 0..2 {
                let got = map_get_atom(&read, read.brand(map), 4, &mut ic);
                assert_eq!(got.map(|w| w.raw()), Some(RawWord::small(40)));
            }
            assert!(map_get_atom(&read, read.brand(map), 9, &mut 0).is_none());
        },
    );
}

#[test]
fn large_maps_look_up_and_walk_in_every_space() {
    const N: i64 = 300;
    in_each_space(
        |heap| {
            let mut map = alloc_flatmap_pairs_raw(heap, &[]).unwrap();
            for i in 0..N {
                let key = if i % 3 == 0 {
                    heap.alloc_tuple(&[RawWord::small(i)])
                } else {
                    RawWord::small(i)
                };
                map = map_put_raw(heap, None, map, key, RawWord::small(i)).unwrap();
            }
            map
        },
        |heap, map| {
            let boxed = heap.alloc_tuple(&[RawWord::small(150)]);
            let absent = heap.alloc_tuple(&[RawWord::small(151)]);
            let read = heap.turn_read();
            let get = |key| hamt_get(&read, None, read.brand(map), read.brand(key));
            assert_eq!(get(boxed).map(|w| w.raw()), Some(RawWord::small(150)));
            assert_eq!(
                get(RawWord::small(151)).map(|w| w.raw()),
                Some(RawWord::small(151))
            );
            assert!(get(absent).is_none());

            let mut from_heap = Vec::new();
            for_each_hamt_pair_raw(&*heap, map, |_, v| from_heap.push(v.as_small().unwrap()))
                .unwrap();
            let mut from_read = Vec::new();
            for_each_hamt_pair_raw(&read.objects(), map, |_, v| {
                from_read.push(v.as_small().unwrap());
            })
            .unwrap();
            assert_eq!(from_heap, from_read);
            from_heap.sort_unstable();
            assert!(from_heap.into_iter().eq(0..N));
        },
    );
}

/// Every key shares one hash, so the trie is as deep as a canonical trie gets.
#[test]
fn hamt_walk_covers_the_deepest_canonical_trie() {
    let mut owner = RegionOwner::with_capacity(8, 0);
    owner
        .with_heap_mut(|heap| {
            let mut map = alloc_empty_hamt_raw(heap);
            let mut expect = BTreeMap::new();
            for (k, hash) in (0..40i64)
                .map(|k| (k, u64::MAX))
                .chain((40..80).map(|k| (k, u64::MAX >> (k - 39))))
            {
                let (key, val) = (RawWord::small(k), RawWord::small(k + 1));
                map = hamt_insert_with_custom_hash_raw(heap, None, map, key, val, hash).unwrap();
                expect.insert(k, k + 1);
            }
            assert!(heap.has_overflow());
            let mut got = BTreeMap::new();
            let mut nodes = 0;
            let mut walk = HamtDfs::new(&*heap, &map);
            while let Some(kvs) = walk.next_pairs().unwrap() {
                nodes += 1;
                for &[k, v] in kvs.as_chunks::<2>().0 {
                    assert!(
                        got.insert(k.as_small().unwrap(), v.as_small().unwrap())
                            .is_none()
                    );
                }
            }
            assert_eq!(got, expect);
            assert!(nodes >= 14, "{nodes} nodes");
            assert_eq!(
                HamtDfs::new(&*heap, &RawWord::small(1)).next_pairs(),
                Err(HeapErr::BadMap)
            );
        })
        .unwrap();
}

/// The bound a builder admits before it writes a large map covers the words the map takes.
#[test]
fn hamt_words_bound_covers_the_built_map() {
    for len in [33usize, 100, 1000, 20_000] {
        let pairs: Vec<_> = (0..len as i64)
            .map(|k| (RawWord::small(k * 7919), RawWord::small(k)))
            .collect();
        let mut owner = RegionOwner::with_capacity(len * 8, 0);
        owner
            .with_heap_mut(|heap| {
                let mut hashes: Vec<_> = pairs
                    .iter()
                    .map(|&(key, _)| dream_map_hash64(&*heap, key, None))
                    .collect();
                let bound = hamt_words_bound(&mut hashes);
                let before = heap.young_top;
                alloc_hamt_from_pairs(heap, None, &pairs);
                assert!(!heap.has_overflow());
                let used = heap.young_top - before;
                assert!(used <= bound, "{len} pairs: {used} words over {bound}");
                assert!(bound <= used * 2, "{len} pairs: {bound} for {used} words");
            })
            .unwrap();
    }
    // Two keys with one hash: the head, 13 nodes below it, and both pairs.
    assert_eq!(hamt_words_bound(&mut [5, 5]), 3 + 4 + 3 * 13);
    assert_eq!(hamt_words_bound(&mut [1, 2]), 3 + 4);
}

fn atom_run(first: u32, len: u32) -> Vec<RawWord> {
    (first..first + len).map(RawWord::atom).collect()
}

#[test]
fn pinned_descriptors_are_shared_permanent_and_usable_by_flatmaps() {
    let pool = LiteralPool::new();
    assert_ne!(pool.pool_id(), LiteralPool::new().pool_id());

    let keys = atom_run(3, 4);
    let pinned = pool.pin_flatmap_descriptor(&keys).unwrap();
    let inserts = pool.stats().inserts;
    assert_eq!(pool.pin_flatmap_descriptor(&keys), Ok(pinned));
    assert_eq!(pool.stats().inserts, inserts);
    let other = pool.pin_flatmap_descriptor(&keys[..3]).unwrap();
    assert_ne!(other.keys_word, pinned.keys_word);

    let lits = pool.covering(pinned.version);
    assert_eq!(lits.pool_id(), Some(pool.pool_id()));
    let mut owner = RegionOwner::with_capacity(64, 0);
    owner
        .with_heap_mut(|heap| {
            let pairs: Vec<_> = keys.iter().map(|&k| (k, k)).collect();
            let built = alloc_flatmap_pairs_raw(heap, &pairs).unwrap();
            let (flags, _, _) = flatmap_keys_word(heap, built).unwrap();
            assert_eq!(flags, pinned.flags);
            heap.request_literals(&lits);
            let map =
                alloc_flatmap_with_descriptor_raw(heap, pinned.flags, pinned.keys_word, &keys)
                    .unwrap();
            assert_eq!(
                flatmap_entries_in_heap(heap, map),
                Some((&keys[..], &keys[..]))
            );
        })
        .unwrap();
}

#[test]
fn pinning_refuses_bad_keys_and_exhausted_quotas_without_storing() {
    let pool = LiteralPool::new();
    let a = RawWord::atom(1);
    for bad in [
        &[][..],
        &[a, a],
        &[RawWord::atom(2), a],
        &[RawWord::small(1)],
    ] {
        assert_eq!(pool.pin_flatmap_descriptor(bad), Err(HeapErr::BadArg));
    }
    assert_eq!(
        pool.pin_flatmap_descriptor(&atom_run(1, MAX_FLATMAP_ARITY as u32 + 1)),
        Err(HeapErr::SystemLimit)
    );

    let keys = atom_run(1, 32);
    let tiny = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes: 64,
        ..IsolateMemoryQuota::unlimited()
    });
    let refused = with_isolate_quota(Some(&tiny), || pool.pin_flatmap_descriptor(&keys));
    assert_eq!(refused, Err(HeapErr::SystemLimit));
    assert_eq!(pool.stats().inserts, 0);

    // The pool's own cap: each distinct run takes 33 words.
    let runs = (MAX_PINNED_DESCRIPTOR_WORDS / 33) as u32;
    for first in 1..=runs {
        pool.pin_flatmap_descriptor(&atom_run(first, 32)).unwrap();
    }
    assert_eq!(
        pool.pin_flatmap_descriptor(&atom_run(runs + 1, 32)),
        Err(HeapErr::SystemLimit)
    );
    assert_eq!(pool.stats().inserts, u64::from(runs));
    assert!(pool.pin_flatmap_descriptor(&keys).is_ok());
}

#[test]
fn concurrent_pins_of_one_key_set_agree() {
    let pool = LiteralPool::new();
    let keys = atom_run(1, 8);
    let pins: Vec<_> = std::thread::scope(|s| {
        let pin = || pool.pin_flatmap_descriptor(&keys).unwrap();
        let threads: Vec<_> = (0..8).map(|_| s.spawn(pin)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(pins.iter().all(|pin| *pin == pins[0]));
    assert_eq!(pool.stats().inserts, 1);
}

#[test]
fn pinned_descriptors_stay_charged_until_the_pool_drops() {
    // 8 keys: a 9-word tuple and the index's 8-word copy.
    const PIN_BYTES: usize = 17 * 8;
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes: 10 * PIN_BYTES,
        ..IsolateMemoryQuota::unlimited()
    });
    let pool = LiteralPool::new();
    let pin = |first| {
        with_isolate_quota(Some(&quota), || {
            pool.pin_flatmap_descriptor(&atom_run(first, 8))
        })
    };
    for n in 1..=10 {
        pin(n).unwrap();
        pin(n).unwrap();
        assert_eq!(quota.total_live_bytes(), n as usize * PIN_BYTES);
    }
    assert_eq!(pin(11), Err(HeapErr::SystemLimit));
    assert_eq!(quota.total_live_bytes(), 10 * PIN_BYTES);
    assert_eq!(pool.stats().inserts, 10);
    drop(pool);
    assert_eq!(quota.total_live_bytes(), 0);
}

#[test]
fn a_pin_that_stores_nothing_is_not_charged() {
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota::unlimited());
    let pool = LiteralPool::new();
    let keys = atom_run(1, 8);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                with_isolate_quota(Some(&quota), || pool.pin_flatmap_descriptor(&keys)).unwrap();
            });
        }
    });
    assert_eq!(quota.total_live_bytes(), 17 * 8);

    // Fill the pool on nobody's account, so only its own cap can refuse.
    let full = (2..).find(|&first| pool.pin_flatmap_descriptor(&atom_run(first, 32)).is_err());
    let refused = with_isolate_quota(Some(&quota), || {
        pool.pin_flatmap_descriptor(&atom_run(full.unwrap(), 32))
    });
    assert_eq!(refused, Err(HeapErr::SystemLimit));
    assert_eq!(quota.total_live_bytes(), 17 * 8);
}

/// The first spill allocates a whole buffer, so the quota has to admit the buffer.
#[test]
fn reserving_a_spill_asks_the_quota_for_the_whole_buffer() {
    let mut owner = RegionOwner::with_capacity(4, 0);
    owner
        .with_heap_mut(|heap| {
            let reserve = |heap: &mut HeapMut<'_>, max_total_bytes, words| {
                let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_total_bytes,
                    ..IsolateMemoryQuota::unlimited()
                });
                let fits = with_isolate_quota(Some(&quota), || heap.try_reserve_words(words));
                assert!(quota.total_live_bytes() <= max_total_bytes);
                fits
            };
            assert!(reserve(heap, 16, 4));
            assert!(!reserve(heap, 16, 5));
            assert!(!heap.has_overflow());
            assert!(!reserve(heap, 1 << 20, usize::MAX));
            assert!(reserve(heap, 512, 64));
            // Already reserved, so it costs nothing more.
            assert!(reserve(heap, 16, 64));
        })
        .unwrap();
}

/// A handle read through a requested snapshot still yields its carrier to a copier that
/// asks with the scope's older one.
#[test]
fn a_literal_newer_than_the_snapshot_still_yields_its_cold_carrier() {
    let resources = SharedColdResourceTable::new();
    let cold = resources.alloc_resource(17u64);
    let id = cold.id();
    let pool = LiteralPool::new();
    let mut owner = RegionOwner::with_capacity(16, 0);
    owner.set_literals(pool.snapshot());
    let block = pool.insert(2, Arc::from([cold]), |_, words| {
        words.copy_from_slice(&[
            cold_handle_header(id.kind, id.generation),
            RawWord(u64::from(id.slot_idx)),
        ]);
    });
    let word = RawWord::direct(dreamvm_core_word::TAG_BOXED, SPACE_LITERAL, block.base);
    owner
        .with_heap_mut(|heap| {
            let mut carriers = 0;
            for_each_cold_carrier(heap.lit, heap.cold, word, id.slot_idx, id.generation, |c| {
                assert_eq!(c.id(), id);
                carriers += 1;
            });
            assert_eq!(carriers, 1);
        })
        .unwrap();
}

#[test]
fn try_alloc_binary_reports_a_refused_quota() {
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_binary_bytes: 128,
        ..IsolateMemoryQuota::unlimited()
    });
    let mut owner = RegionOwner::with_capacity(64, 0);
    owner
        .with_heap_mut(|heap| {
            with_isolate_quota(Some(&quota), || {
                assert!(try_alloc_binary_raw(heap, &[1; 64]).is_ok());
                assert_eq!(
                    try_alloc_binary_raw(heap, &[1; 4096]),
                    Err(HeapErr::SystemLimit)
                );
            });
        })
        .unwrap();
}

// ===========================================================================
// binary_eq_bytes and map_get_binary_in_turn
// ===========================================================================

use dreamvm_core_heap::binary::{MapLookupErr, binary_eq_bytes};
use dreamvm_core_heap::hamt::map_get_binary_in_turn;

#[test]
fn binary_eq_bytes_heap_bin() {
    in_each_space(
        |heap| alloc_binary_raw(heap, b"hello"),
        |heap, raw| {
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, raw, b"hello"), Ok(true));
            assert_eq!(binary_eq_bytes(&read, raw, b"hell"), Ok(false));
            assert_eq!(binary_eq_bytes(&read, raw, b"hello!"), Ok(false));
        },
    );
}

#[test]
fn binary_eq_bytes_refc_bin() {
    let big = vec![0xABu8; 128];
    let big2 = big.clone();
    in_each_space(
        |heap| alloc_binary_raw(heap, &big),
        |heap, raw| {
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, raw, &big2), Ok(true));
            assert_eq!(binary_eq_bytes(&read, raw, &big2[..127]), Ok(false));
        },
    );
}

#[test]
fn binary_eq_bytes_sub_bin_aligned() {
    in_each_space(
        |heap| {
            let root = alloc_binary_raw(heap, b"abcdef");
            alloc_sub_bin_raw(heap, 0, 0, root, 0, 3).unwrap()
        },
        |heap, raw| {
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, raw, b"abc"), Ok(true));
            assert_eq!(binary_eq_bytes(&read, raw, b"abd"), Ok(false));
        },
    );
}

#[test]
fn binary_eq_bytes_sub_bin_shifted() {
    in_each_space(
        |heap| {
            let root = alloc_binary_raw(heap, &[0xFF, 0x0F, 0xF0]);
            alloc_sub_bin_raw(heap, 0, 4, root, 0, 2).unwrap()
        },
        |heap, raw| {
            let read = heap.turn_read();
            let expected = [0xFFu8 << 4, (0x0Fu8 << 4) | (0xF0u8 >> 4)];
            assert_eq!(binary_eq_bytes(&read, raw, &expected), Ok(true));
            assert_eq!(binary_eq_bytes(&read, raw, &[0, 0]), Ok(false));
        },
    );
}

#[test]
fn binary_eq_bytes_non_byte_bitstring() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let root = alloc_binary_raw(heap, b"abc");
            let sub = alloc_sub_bin_raw(heap, 4, 0, root, 0, 2).unwrap();
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, sub, b"ab"), Ok(false));
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_match_ctx_returns_false() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let bin = alloc_binary_raw(heap, b"test");
            let mc = dreamvm_core_heap::bs_match::bs_start_match_raw(heap, bin).unwrap();
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, mc, b"test"), Ok(false));
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_non_binary_returns_false() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, RawWord::small(42), b"42"), Ok(false));
            assert_eq!(binary_eq_bytes(&read, RawWord::NIL, b""), Ok(false));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_empty_flatmap() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[]).unwrap();
            let read = heap.turn_read();
            assert_eq!(map_get_binary_in_turn(&read, map, b"key"), Ok(None));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_flatmap() {
    in_each_space(
        |heap| {
            let k1 = alloc_binary_raw(heap, b"name");
            let v1 = RawWord::small(1);
            let k2 = alloc_binary_raw(heap, b"age");
            let v2 = RawWord::small(25);
            dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[(k1, v1), (k2, v2)])
                .unwrap()
        },
        |heap, map| {
            let read = heap.turn_read();
            let found = map_get_binary_in_turn(&read, map, b"name");
            assert!(found.unwrap().is_some_and(|v| v.as_small() == Some(1)));
            let found = map_get_binary_in_turn(&read, map, b"age");
            assert!(found.unwrap().is_some_and(|v| v.as_small() == Some(25)));
            assert_eq!(map_get_binary_in_turn(&read, map, b"nope"), Ok(None));
        },
    );
}

#[test]
fn map_get_binary_in_turn_hamt() {
    let mut owner = RegionOwner::with_capacity(65_536, 4096);
    owner
        .with_heap_mut(|heap| {
            let atoms = AtomTable::new();
            let mut pairs = Vec::new();
            for i in 0..40u32 {
                let key_bytes = format!("key_{i}");
                let k = alloc_binary_raw(heap, key_bytes.as_bytes());
                let v = RawWord::small(i as i64);
                pairs.push((k, v));
            }
            let map = dreamvm_core_heap::hamt::alloc_hamt_from_pairs(heap, Some(&atoms), &pairs);

            let read = heap.turn_read();
            for i in 0..40u32 {
                let key_bytes = format!("key_{i}");
                let result = map_get_binary_in_turn(&read, map, key_bytes.as_bytes());
                assert!(
                    result
                        .unwrap()
                        .is_some_and(|v| v.as_small() == Some(i as i64)),
                    "key_{i} not found"
                );
            }
            assert_eq!(map_get_binary_in_turn(&read, map, b"nonexistent"), Ok(None));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_not_a_map() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, RawWord::small(42), b"k"),
                Err(MapLookupErr::NotAMap)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_refc_bin_key() {
    let mut owner = RegionOwner::with_capacity(4096, 256);
    owner
        .with_heap_mut(|heap| {
            let big_key = vec![0xCDu8; 100];
            let k = alloc_binary_raw(heap, &big_key);
            let v = RawWord::small(99);
            let map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[(k, v)]).unwrap();
            let read = heap.turn_read();
            let result = map_get_binary_in_turn(&read, map, &big_key);
            assert!(result.unwrap().is_some_and(|v| v.as_small() == Some(99)));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_shifted_sub_bin_key() {
    let mut owner = RegionOwner::with_capacity(4096, 256);
    owner
        .with_heap_mut(|heap| {
            let root = alloc_binary_raw(heap, &[0xFF, 0x0F, 0xF0, 0x00]);
            let k = alloc_sub_bin_raw(heap, 0, 4, root, 0, 2).unwrap();
            let v = RawWord::small(77);
            let map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[(k, v)]).unwrap();
            let read = heap.turn_read();
            let expected = [0xFFu8 << 4, (0x0Fu8 << 4) | (0xF0u8 >> 4)];
            let result = map_get_binary_in_turn(&read, map, &expected);
            assert!(result.unwrap().is_some_and(|v| v.as_small() == Some(77)));
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_corrupt_same_len_refc_bin() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let corrupt = heap.overflow_mut().alloc_refc_bin(5, 0xDEAD);
            let read = heap.turn_read();
            assert_eq!(
                binary_eq_bytes(&read, corrupt, b"hello"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_corrupt_zero_len_refc_bin() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let corrupt = heap.overflow_mut().alloc_refc_bin(0, 0xDEAD);
            let read = heap.turn_read();
            assert_eq!(
                binary_eq_bytes(&read, corrupt, b""),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_corrupt_zero_len_sub_bin() {
    use dreamvm_core_word::TAG_BOXED;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let bad_root = RawWord::overflow_ref(TAG_BOXED, 0xFFFF);
            let sub = heap.overflow_mut().alloc_sub_bin(0, 0, bad_root, 0, 0);
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, sub, b""), Err(MapLookupErr::Corrupt));
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_corrupt_non_empty_backing() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let corrupt = heap.overflow_mut().alloc_refc_bin(3, 0xDEAD);
            let read = heap.turn_read();
            assert_eq!(
                binary_eq_bytes(&read, corrupt, b"abc"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_corrupt_flatmap_no_keys_tuple() {
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let corrupt_map = heap.overflow_mut().alloc_flatmap(0, RawWord::small(0), &[]);
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, corrupt_map, b"k"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_header_only_flatmap() {
    use dreamvm_core_word::TAG_BOXED;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words.push(RawWord::flatmap_header(0, 0));
            let corrupt_map = RawWord::overflow_ref(TAG_BOXED, idx);
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, corrupt_map, b"k"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_header_only_hamt_root() {
    use dreamvm_core_heap::hamt::champ_header;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let corrupt_root = heap
                .overflow_mut()
                .alloc_hamt_node(champ_header(true, 0, 0), &[]);
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, corrupt_root, b"k"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_overflow_hamt_root() {
    use dreamvm_core_heap::hamt::alloc_hamt_from_pairs;
    let mut owner = RegionOwner::with_capacity(1, 0);
    owner
        .with_heap_mut(|heap| {
            heap.young_top = 1;
            let atoms = AtomTable::new();
            let mut pairs = Vec::new();
            for i in 0..40u32 {
                let key_bytes = format!("oflow_{i}");
                let k = alloc_binary_raw(heap, key_bytes.as_bytes());
                pairs.push((k, RawWord::small(i as i64)));
            }
            let map = alloc_hamt_from_pairs(heap, Some(&atoms), &pairs);
            assert_eq!(map.tag(), TAG_OVERFLOW);
            let read = heap.turn_read();
            let result = map_get_binary_in_turn(&read, map, b"oflow_7");
            assert!(result.unwrap().is_some_and(|v| v.as_small() == Some(7)));
            assert_eq!(map_get_binary_in_turn(&read, map, b"nope"), Ok(None));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_overflow_hamt_child() {
    use dreamvm_core_heap::hamt::alloc_hamt_from_pairs;
    let mut owner = RegionOwner::with_capacity(1, 0);
    owner
        .with_heap_mut(|heap| {
            heap.young_top = 1;
            let atoms = AtomTable::new();
            let mut pairs = Vec::new();
            for i in 0..100u32 {
                let key_bytes = format!("child_{i:03}");
                let k = alloc_binary_raw(heap, key_bytes.as_bytes());
                pairs.push((k, RawWord::small(i as i64)));
            }
            let map = alloc_hamt_from_pairs(heap, Some(&atoms), &pairs);
            let read = heap.turn_read();
            let result = map_get_binary_in_turn(&read, map, b"child_042");
            assert!(result.unwrap().is_some_and(|v| v.as_small() == Some(42)));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_long_shifted_sub_bin_overflow_backing() {
    let mut owner = RegionOwner::with_capacity(1, 0);
    owner
        .with_heap_mut(|heap| {
            heap.young_top = 1;
            let big_data: Vec<u8> = (0..80u8).collect();
            let root = alloc_binary_raw(heap, &big_data);
            assert_eq!(root.tag(), TAG_OVERFLOW);
            let k = alloc_sub_bin_raw(heap, 0, 4, root, 1, 65).unwrap();
            let v = RawWord::small(88);
            let map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, &[(k, v)]).unwrap();
            let read = heap.turn_read();
            let mut expected = vec![0u8; 65];
            for i in 0..65 {
                let hi = big_data[1 + i];
                let lo = big_data[2 + i];
                expected[i] = (hi << 4) | (lo >> 4);
            }
            let result = map_get_binary_in_turn(&read, map, &expected);
            assert!(result.unwrap().is_some_and(|v| v.as_small() == Some(88)));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_collision_lookup() {
    let mut owner = RegionOwner::with_capacity(65_536, 4096);
    owner
        .with_heap_mut(|heap| {
            let atoms = AtomTable::new();
            let mut pairs = Vec::new();
            for i in 0..100u32 {
                let key_bytes = format!("coll_{i:04}");
                let k = alloc_binary_raw(heap, key_bytes.as_bytes());
                pairs.push((k, RawWord::small(i as i64)));
            }
            let map = dreamvm_core_heap::hamt::alloc_hamt_from_pairs(heap, Some(&atoms), &pairs);
            let read = heap.turn_read();
            for i in 0..100u32 {
                let key_bytes = format!("coll_{i:04}");
                let result = map_get_binary_in_turn(&read, map, key_bytes.as_bytes());
                assert!(
                    result
                        .unwrap()
                        .is_some_and(|v| v.as_small() == Some(i as i64)),
                    "coll_{i:04} not found"
                );
            }
            assert_eq!(map_get_binary_in_turn(&read, map, b"coll_9999"), Ok(None));
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_real_collision_node() {
    let mut owner = RegionOwner::with_capacity(65_536, 4096);
    owner
        .with_heap_mut(|heap| {
            let atoms = AtomTable::new();
            let hash = binary_key_hash(b"target");
            let ka = alloc_binary_raw(heap, b"target");
            let kb = alloc_binary_raw(heap, b"other_");
            let kc = alloc_binary_raw(heap, b"third_");
            let mut map = alloc_empty_hamt_raw(heap);
            for (k, v) in [(ka, 1i64), (kb, 2), (kc, 3)] {
                map = hamt_insert_with_custom_hash_raw(
                    heap,
                    Some(&atoms),
                    map,
                    k,
                    RawWord::small(v),
                    hash,
                )
                .unwrap();
            }
            let miss_hash = binary_key_hash(b"missing");
            let mut miss_map = alloc_empty_hamt_raw(heap);
            for (k, v) in [(kb, 2i64), (kc, 3)] {
                miss_map = hamt_insert_with_custom_hash_raw(
                    heap,
                    Some(&atoms),
                    miss_map,
                    k,
                    RawWord::small(v),
                    miss_hash,
                )
                .unwrap();
            }
            let read = heap.turn_read();
            let found = map_get_binary_in_turn(&read, map, b"target");
            assert!(
                found.unwrap().is_some_and(|v| v.as_small() == Some(1)),
                "hit in collision bucket"
            );
            assert_eq!(
                map_get_binary_in_turn(&read, miss_map, b"missing"),
                Ok(None),
                "miss inside terminal collision bucket"
            );
            assert_eq!(
                map_get_binary_in_turn(&read, map, b"absent"),
                Ok(None),
                "miss via bitmap (hash differs)"
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_shift65_bitmap_corrupt() {
    use dreamvm_core_heap::hamt::champ_meta_word;
    let mut owner = RegionOwner::with_capacity(65_536, 4096);
    owner
        .with_heap_mut(|heap| {
            let hash = binary_key_hash(b"probe");
            let ov = heap.overflow_mut();
            let leaf_bit = 1u32 << ((hash >> 60) & 31);
            let leaf = ov.alloc_hamt_node(
                champ_header(false, leaf_bit, 0),
                &[RawWord::small(0), RawWord::small(1)],
            );
            let mut child = leaf;
            for level in (1..13).rev() {
                let shift = level * 5;
                let bit = 1u32 << ((hash >> shift) & 31);
                child =
                    ov.alloc_hamt_node(champ_header(false, 0, bit), &[champ_meta_word(bit), child]);
            }
            let root_bit = 1u32 << (hash & 31);
            let root = ov.alloc_hamt_node(
                champ_header(true, 0, root_bit),
                &[RawWord::small(1), champ_meta_word(root_bit), child],
            );
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, root, b"probe"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_corrupt_hamt_root_atom_size() {
    use dreamvm_core_word::TAG_BOXED;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words.push(champ_header(true, 0, 0));
            ov.words.push(RawWord::atom(7));
            let root = RawWord::overflow_ref(TAG_BOXED, idx);
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, root, b"k"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn map_get_binary_in_turn_corrupt_hamt_root_negative_size() {
    use dreamvm_core_word::TAG_BOXED;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words.push(champ_header(true, 0, 0));
            ov.words.push(RawWord::small(-1));
            let root = RawWord::overflow_ref(TAG_BOXED, idx);
            let read = heap.turn_read();
            assert_eq!(
                map_get_binary_in_turn(&read, root, b"k"),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}

#[test]
fn binary_eq_bytes_corrupt_refc_bin_slot_above_u32_max() {
    use dreamvm_core_word::TAG_BOXED;
    let mut owner = RegionOwner::with_capacity(2048, 128);
    owner
        .with_heap_mut(|heap| {
            // Allocate a real RefcBin (> 64 bytes) so its low-32 slot is live;
            // setting bit 32 must return Corrupt rather than truncating and aliasing it.
            let payload = [b'x'; 80];
            let live = alloc_binary_raw(heap, &payload);
            let live_slot = heap
                .turn_read()
                .object_slice(live, TAG_BOXED)
                .expect("live refc bin")[1]
                .0;
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words.push(RawWord::refc_bin_header(payload.len()));
            ov.words.push(RawWord((1u64 << 32) | live_slot));
            let corrupt = RawWord::overflow_ref(TAG_BOXED, idx);
            let read = heap.turn_read();
            assert_eq!(binary_eq_bytes(&read, live, &payload), Ok(true));
            assert_eq!(
                binary_eq_bytes(&read, corrupt, &payload),
                Err(MapLookupErr::Corrupt)
            );
        })
        .unwrap();
}
