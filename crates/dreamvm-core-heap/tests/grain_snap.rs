#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;
use std::time::Instant;

use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::bigint::from_i128;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, read_binary, sub_binary_slice_raw, sub_bitstring_slice_raw,
};
use dreamvm_core_heap::compare::beam_eq_exact_in_heap;
use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap, encode_etf_v131,
};
use dreamvm_core_heap::flatmap::{alloc_flatmap_pairs_with_atoms_raw, flatmap_or_hamt_get_in_heap};
use dreamvm_core_heap::grain_snap::{
    DREAM_GRAIN_SNAP_MAGIC, DREAM_GRAIN_SNAP_VERSION, FLAG_HAS_FAST_LANE, FLAG_HAS_PORTABLE_ETF,
    GrainSnapError, GrainSnapPackMode, MAX_DELTA_ATOMS, MAX_REFC_BINS, SnapLane, crc32c,
    inspect_grain_snapshot_v1, pack_grain_snapshot_v1, restore_grain_snapshot_v1,
};
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_get_in_heap, hamt_insert_raw};
use dreamvm_core_heap::literal_pool::LiteralPool;
use dreamvm_core_heap::term_cmp::map_get_general;
use dreamvm_core_word::{
    ATOM_ERLANG, ATOM_OK, AtomLimit, AtomTable, CLOSURE_FLAG_EXT_FUN, FLATMAP_FLAG_ALL_ATOMS,
    HeaderSubtag, HeaderWord, NodeIdentityTable, RawWord, SPACE_DETACHED, SPACE_LITERAL, SPACE_OLD,
    SPACE_YOUNG, TAG_BOXED, TAG_HEADER, TAG_TUPLE,
};

fn make_vm_ctx() -> (Arc<AtomTable>, NodeIdentityTable, VmIdentity) {
    let atoms = Arc::new(AtomTable::new());
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "grain_test@127.0.0.1", 1);
    (atoms, nodes, local_id)
}

fn hash_a() -> [u8; 32] {
    [0xA5; 32]
}

fn hash_b() -> [u8; 32] {
    [0x5A; 32]
}

fn rewrite_crc(frame: &mut [u8]) {
    let split = frame.len() - 4;
    let c = crc32c(&frame[..split]);
    frame[split..].copy_from_slice(&c.to_le_bytes());
}

fn build_crafted_fast_lane_frame(
    root: RawWord,
    words: &[RawWord],
    delta_atoms: &[(u32, &str)],
    refc_bins: &[&[u8]],
    frozen_ceiling: u32,
) -> Vec<u8> {
    let mut fast = Vec::new();
    fast.extend_from_slice(&root.0.to_le_bytes());
    fast.extend_from_slice(&(words.len() as u32).to_le_bytes());
    fast.extend_from_slice(&(delta_atoms.len() as u32).to_le_bytes());
    fast.extend_from_slice(&(refc_bins.len() as u32).to_le_bytes());
    for &w in words {
        fast.extend_from_slice(&w.0.to_le_bytes());
    }
    for &(id, name) in delta_atoms {
        fast.extend_from_slice(&id.to_le_bytes());
        fast.extend_from_slice(&(name.len() as u16).to_le_bytes());
        fast.extend_from_slice(name.as_bytes());
    }
    for bin in refc_bins {
        fast.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        fast.extend_from_slice(bin);
    }

    let mut frame = Vec::new();
    frame.extend_from_slice(&DREAM_GRAIN_SNAP_MAGIC);
    frame.push(DREAM_GRAIN_SNAP_VERSION);
    frame.push(FLAG_HAS_FAST_LANE);
    frame.extend_from_slice(&7u32.to_le_bytes());
    frame.extend_from_slice(&hash_a());
    frame.extend_from_slice(&frozen_ceiling.to_le_bytes());
    frame.extend_from_slice(&(fast.len() as u32).to_le_bytes());
    frame.extend_from_slice(&0u32.to_le_bytes());
    frame.extend_from_slice(&fast);
    let c = crc32c(&frame);
    frame.extend_from_slice(&c.to_le_bytes());
    frame
}

#[test]
fn pure_data_fast_lane_and_dual_lane_roundtrip_all_types() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let dyn_key = RawWord::atom(atoms.intern("grain_counter"));
    let dyn_tag = RawWord::atom(atoms.intern("device_twin"));

    let mut owner = RegionOwner::with_capacity(4096, 0);
    let mut root = RawWord::nil();

    owner
        .with_heap_mut(|heap| {
            let shared_sub = heap.alloc_tuple(&[dyn_tag, RawWord::small(12345), RawWord::NIL]);
            let neg_zero = heap.alloc_float(-0.0);
            let pos_zero = heap.alloc_float(0.0);
            let big_pos = from_i128(heap, i128::MAX);
            let big_neg = from_i128(heap, i128::MIN);
            let hbin = alloc_binary_raw(heap, b"small-heap-bin");
            let rbin = alloc_binary_raw(heap, &[0xAB; 128]);
            let sub_byte = sub_binary_slice_raw(heap, rbin, 10, 32).unwrap();
            let sub_bits = sub_bitstring_slice_raw(heap, hbin, 3, 19).unwrap();

            let fmap = alloc_flatmap_pairs_with_atoms_raw(
                heap,
                Some(&atoms),
                &[
                    (RawWord::atom(ATOM_OK), RawWord::small(1)),
                    (dyn_key, shared_sub),
                    (neg_zero, RawWord::small(-1)),
                    (pos_zero, RawWord::small(1)),
                ],
            )
            .unwrap();

            let mut hamt = alloc_empty_hamt_raw(heap);
            for i in 0..48i64 {
                let k = if i % 2 == 0 {
                    RawWord::small(i)
                } else {
                    heap.alloc_tuple(&[dyn_key, RawWord::small(i)])
                };
                hamt =
                    hamt_insert_raw(heap, Some(&atoms), hamt, k, RawWord::small(i * 10)).unwrap();
            }
            hamt = hamt_insert_raw(heap, Some(&atoms), hamt, dyn_key, big_pos).unwrap();

            let improper = heap.alloc_cons(shared_sub, big_neg);
            let proper = heap.alloc_word_list(&[hbin, rbin, sub_byte, sub_bits, shared_sub]);
            root = heap.alloc_tuple(&[fmap, hamt, improper, proper, neg_zero, pos_zero]);
        })
        .unwrap();

    // 1. TeleportOnly emits ONLY fast lane (zero ETF bytes).
    let (teleport_bytes, teleport_fast) = pack_grain_snapshot_v1(
        &owner,
        None,
        root,
        3,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap();
    assert!(teleport_fast);
    let hdr_tp = inspect_grain_snapshot_v1(&teleport_bytes).unwrap();
    assert_eq!(hdr_tp.flags, FLAG_HAS_FAST_LANE);
    assert_eq!(hdr_tp.etf_lane_len, 0);
    assert_eq!(hdr_tp.schema, 3);

    let mut target_tp = RegionOwner::with_capacity(64, 0);
    let res_tp = restore_grain_snapshot_v1(
        &teleport_bytes,
        &mut target_tp,
        hash_a(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(res_tp.lane, SnapLane::FastLane);
    assert_eq!(res_tp.schema, 3);

    // 2. DurableDualLane emits BOTH lanes and wakes on FastLane when hash matches.
    let dual_bytes = pack_grain_snapshot_v1(
        &owner,
        None,
        root,
        4,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;
    let hdr_dl = inspect_grain_snapshot_v1(&dual_bytes).unwrap();
    assert_eq!(hdr_dl.flags, FLAG_HAS_FAST_LANE | FLAG_HAS_PORTABLE_ETF);
    assert!(hdr_dl.fast_lane_len > 0);
    assert!(hdr_dl.etf_lane_len > 0);

    let mut target_dl = RegionOwner::with_capacity(64, 0);
    let res_dl = restore_grain_snapshot_v1(
        &dual_bytes,
        &mut target_dl,
        hash_a(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(res_dl.lane, SnapLane::FastLane);
    assert_eq!(res_dl.schema, 4);

    // Verify RefcBin deduplication on restored heap before decoding reference ETF into it.
    assert_eq!(target_tp.bins.active_count(), 1);
    assert_eq!(target_dl.bins.active_count(), 1);

    // Exact structural equality across both restored heaps (`-0.0 =/= +0.0`, bigints, maps, bitstrings).
    let src_etf = owner
        .with_turn_read(root, |src_read, _| {
            encode_etf_v131(
                src_read,
                root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();
    for (tgt, r_word) in [(&mut target_tp, res_tp.root), (&mut target_dl, res_dl.root)] {
        tgt.with_heap_mut(|heap| {
            let decoded_src = decode_etf_v131_to_heap(
                &src_etf,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap()
            .root;
            assert!(beam_eq_exact_in_heap(
                heap,
                Some(&atoms),
                r_word,
                decoded_src,
            ));
        })
        .unwrap();
    }

    target_tp
        .with_turn_read(res_tp.root, |read, root_brand| {
            let restored_fmap = read.tuple_element_1based(root_brand, 1).unwrap().raw();
            let restored_hamt = read.tuple_element_1based(root_brand, 2).unwrap().raw();
            assert!(
                map_get_general(read, Some(&atoms), restored_fmap, dyn_key, None)
                    .unwrap()
                    .is_some()
            );
            assert!(
                map_get_general(read, Some(&atoms), restored_hamt, dyn_key, None)
                    .unwrap()
                    .is_some()
            );
        })
        .unwrap();
}

#[test]
fn evacuates_space_literal_and_space_old_and_relocates_onto_non_empty_young() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let pool = LiteralPool::new();
    let lit_dyn = RawWord::atom(atoms.intern("lit_atom"));

    let lit_tup = pool.insert(4, Arc::from([]), |_, w| {
        w[0] = RawWord::tuple_header(3);
        w[1] = lit_dyn;
        w[2] = RawWord::small(999);
        w[3] = RawWord::atom(ATOM_OK);
    });
    // Large (>64 B) literal binary stored inline as HDR_HEAP_BIN in SPACE_LITERAL.
    let large_payload = [0xCDu8; 100];
    let data_words = large_payload.len().div_ceil(8);
    let lit_bin = pool.insert(1 + data_words, Arc::from([]), |_, w| {
        w[0] = RawWord::heap_bin_header(large_payload.len());
        dreamvm_core_heap::pack_bytes_le_into_slice(&mut w[1..], &large_payload);
    });

    let mut owner = RegionOwner::with_literals(128, 128, pool.covering(lit_bin.version));
    let lit_tup_w = RawWord::direct(TAG_TUPLE, SPACE_LITERAL, lit_tup.base);
    let lit_bin_w = RawWord::direct(TAG_BOXED, SPACE_LITERAL, lit_bin.base);

    // Put a tuple directly in SPACE_OLD too.
    let old_vec = owner.old.make_owned_mut(0);
    old_vec.resize(3, RawWord::nil());
    old_vec[0] = RawWord::tuple_header(2);
    old_vec[1] = lit_tup_w;
    old_vec[2] = RawWord::small(77);
    owner.old_top = 3;
    let old_tup_w = RawWord::direct(TAG_TUPLE, SPACE_OLD, 0);

    let mut root = RawWord::nil();
    owner
        .with_heap_mut(|heap| {
            let sub_lit = sub_binary_slice_raw(heap, lit_bin_w, 12, 40).unwrap();
            root = heap.alloc_tuple(&[old_tup_w, lit_tup_w, lit_bin_w, sub_lit]);
        })
        .unwrap();

    let snap = pack_grain_snapshot_v1(
        &owner,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;

    // Drop source owner & retire literal pool blocks completely before restoring!
    pool.retire(lit_tup.base);
    pool.retire(lit_bin.base);
    let _ = pool.switch_area();

    // Target has non-empty pre-existing young words AND empty LiteralSnapshot.
    let mut target = RegionOwner::with_capacity(64, 0);
    let pre_idx = target.alloc_young(3);
    target.young[pre_idx] = RawWord::tuple_header(2);
    target.young[pre_idx + 1] = RawWord::small(111);
    target.young[pre_idx + 2] = RawWord::small(222);
    let pre_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, pre_idx);

    let restored = restore_grain_snapshot_v1(
        &snap,
        &mut target,
        hash_a(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(restored.lane, SnapLane::FastLane);

    // Pre-existing object intact, no SPACE_LITERAL or SPACE_OLD traced pointers in target.young.
    assert_eq!(target.young[pre_tup.ptr_index() + 1], RawWord::small(111));
    let mut scan = 0usize;
    while scan < target.young_top {
        let w = target.young[scan];
        if w.tag() != TAG_HEADER {
            if w.is_direct_ptr() {
                assert_eq!(w.ptr_space(), SPACE_YOUNG);
            }
            if target.young[scan + 1].is_direct_ptr() {
                assert_eq!(target.young[scan + 1].ptr_space(), SPACE_YOUNG);
            }
            scan += 2;
        } else {
            let layout = dreamvm_core_heap::decode_header_layout(w.0).unwrap();
            for off in layout.traced_start..layout.traced_end {
                let child = target.young[scan + off];
                if child.is_direct_ptr() {
                    assert_eq!(child.ptr_space(), SPACE_YOUNG);
                }
            }
            scan += layout.total_words;
        }
    }

    target
        .with_heap_mut(|heap| {
            let expected_tup =
                heap.alloc_tuple(&[lit_dyn, RawWord::small(999), RawWord::atom(ATOM_OK)]);
            let expected_old = heap.alloc_tuple(&[expected_tup, RawWord::small(77)]);
            let expected_bin = alloc_binary_raw(heap, &large_payload);
            let expected_sub = sub_binary_slice_raw(heap, expected_bin, 12, 40).unwrap();
            let expected_root =
                heap.alloc_tuple(&[expected_old, expected_tup, expected_bin, expected_sub]);
            assert!(beam_eq_exact_in_heap(
                heap,
                Some(&atoms),
                restored.root,
                expected_root,
            ));
        })
        .unwrap();
    target
        .with_turn_read(restored.root, |read, root_brand| {
            let sub_lit = read.tuple_element_1based(root_brand, 4).unwrap();
            assert_eq!(
                read_binary(read, sub_lit).unwrap().as_slice(),
                &large_payload[12..52]
            );
        })
        .unwrap();
}

#[test]
fn cross_vm_delta_atom_remapping_preserves_flatmap_and_hamt_lookups() {
    let atoms_a = AtomTable::new();
    let nodes_a = NodeIdentityTable::new();
    let local_a = VmIdentity::new(&atoms_a, "node_a@127.0.0.1", 1);

    let a_alpha = RawWord::atom(atoms_a.intern("alpha"));
    let a_beta = RawWord::atom(atoms_a.intern("beta"));
    let a_gamma = RawWord::atom(atoms_a.intern("gamma"));

    let mut src = RegionOwner::with_capacity(4096, 0);
    let mut root = RawWord::nil();
    src.with_heap_mut(|heap| {
        let all_atom_fmap = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            Some(&atoms_a),
            &[
                (a_alpha, RawWord::small(10)),
                (a_beta, RawWord::small(20)),
                (RawWord::atom(ATOM_OK), RawWord::small(30)),
            ],
        )
        .unwrap();

        let mixed_fmap = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            Some(&atoms_a),
            &[
                (a_alpha, RawWord::small(100)),
                (RawWord::small(7), a_beta),
                (a_gamma, RawWord::small(300)),
            ],
        )
        .unwrap();

        let mut hamt = alloc_empty_hamt_raw(heap);
        for i in 0..40i64 {
            hamt = hamt_insert_raw(
                heap,
                Some(&atoms_a),
                hamt,
                RawWord::small(i),
                RawWord::small(i),
            )
            .unwrap();
        }
        hamt = hamt_insert_raw(heap, Some(&atoms_a), hamt, a_alpha, RawWord::small(111)).unwrap();
        hamt = hamt_insert_raw(heap, Some(&atoms_a), hamt, a_beta, RawWord::small(222)).unwrap();
        let compound_key = heap.alloc_tuple(&[a_alpha, RawWord::small(1)]);
        hamt = hamt_insert_raw(
            heap,
            Some(&atoms_a),
            hamt,
            compound_key,
            RawWord::small(333),
        )
        .unwrap();

        root = heap.alloc_tuple(&[all_atom_fmap, mixed_fmap, hamt, a_alpha, a_beta]);
    })
    .unwrap();

    let snap = pack_grain_snapshot_v1(
        &src,
        None,
        root,
        2,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms_a,
        &nodes_a,
        &local_a,
    )
    .unwrap()
    .0;

    // Target VM B interns dynamic atoms in a completely different order!
    let atoms_b = AtomTable::new();
    let nodes_b = NodeIdentityTable::new();
    let local_b = VmIdentity::new(&atoms_b, "node_b@127.0.0.1", 2);
    let _b_noise1 = atoms_b.intern("unrelated_first");
    let _b_noise2 = atoms_b.intern("unrelated_second");
    let _b_noise3 = atoms_b.intern("unrelated_third");
    let b_beta_pre = RawWord::atom(atoms_b.intern("beta"));
    let b_gamma_pre = RawWord::atom(atoms_b.intern("gamma"));
    let _b_noise4 = atoms_b.intern("unrelated_fourth");
    let b_alpha_pre = RawWord::atom(atoms_b.intern("alpha"));
    assert_ne!(b_alpha_pre, a_alpha);
    assert_ne!(b_beta_pre, a_beta);
    assert_ne!(b_gamma_pre, a_gamma);

    let mut dst = RegionOwner::with_capacity(4096, 0);
    let restored = restore_grain_snapshot_v1(
        &snap,
        &mut dst,
        hash_a(),
        &atoms_b,
        &nodes_b,
        &local_b,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(restored.lane, SnapLane::FastLane);

    dst.with_heap_mut(|heap| {
        let root_tail = heap.object_tail(restored.root, TAG_TUPLE).unwrap().to_vec();
        let all_atom_fmap = root_tail[1];
        let mixed_fmap = root_tail[2];
        let hamt = root_tail[3];
        assert_eq!(root_tail[4], b_alpha_pre);
        assert_eq!(root_tail[5], b_beta_pre);

        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), all_atom_fmap, b_alpha_pre),
            Ok(RawWord::small(10))
        );
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), all_atom_fmap, b_beta_pre),
            Ok(RawWord::small(20))
        );
        assert_eq!(
            flatmap_or_hamt_get_in_heap(
                heap,
                Some(&atoms_b),
                all_atom_fmap,
                RawWord::atom(ATOM_OK)
            ),
            Ok(RawWord::small(30))
        );
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), mixed_fmap, b_alpha_pre),
            Ok(RawWord::small(100))
        );
        assert_eq!(
            flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), mixed_fmap, b_gamma_pre),
            Ok(RawWord::small(300))
        );
        assert_eq!(
            hamt_get_in_heap(heap, Some(&atoms_b), hamt, b_alpha_pre),
            Ok(RawWord::small(111))
        );
        assert_eq!(
            hamt_get_in_heap(heap, Some(&atoms_b), hamt, b_beta_pre),
            Ok(RawWord::small(222))
        );
        let compound_b = heap.alloc_tuple(&[b_alpha_pre, RawWord::small(1)]);
        assert_eq!(
            hamt_get_in_heap(heap, Some(&atoms_b), hamt, compound_b),
            Ok(RawWord::small(333))
        );
    })
    .unwrap();

    // Also verify TurnRead `map_get_general`.
    dst.with_turn_read(restored.root, |read, r| {
        let all_atom = read.tuple_element_1based(r, 1).unwrap().raw();
        let hamt = read.tuple_element_1based(r, 3).unwrap().raw();
        assert_eq!(
            map_get_general(read, Some(&atoms_b), all_atom, b_alpha_pre, None),
            Ok(Some(RawWord::small(10)))
        );
        assert_eq!(
            map_get_general(read, Some(&atoms_b), hamt, b_beta_pre, None),
            Ok(Some(RawWord::small(222)))
        );
    })
    .unwrap();
}

#[test]
fn atom_refusal_keeps_interned_prefix_and_leaves_target_heap_untouched() {
    let (atoms_a, nodes_a, local_a) = make_vm_ctx();
    let first = RawWord::atom(atoms_a.intern("accepted_atom"));
    let second = RawWord::atom(atoms_a.intern("refused_atom"));

    let mut src = RegionOwner::with_capacity(64, 0);
    let mut root = RawWord::nil();
    src.with_heap_mut(|heap| {
        let binary = alloc_binary_raw(heap, &[0xC0; 256]);
        root = heap.alloc_tuple(&[first, second, binary]);
    })
    .unwrap();

    let snap = pack_grain_snapshot_v1(
        &src,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms_a,
        &nodes_a,
        &local_a,
    )
    .unwrap()
    .0;

    // Bootstrap and the local node name use 49 slots.
    let limited = AtomTable::with_limit(AtomLimit::from_exact_cap(50));
    let nodes_b = NodeIdentityTable::new();
    let local_b = VmIdentity::new(&limited, "limited@127.0.0.1", 1);
    let mut target = RegionOwner::with_capacity(64, 0);

    let err = restore_grain_snapshot_v1(
        &snap,
        &mut target,
        hash_a(),
        &limited,
        &nodes_b,
        &local_b,
        EtfDecodeOpts::default(),
    )
    .unwrap_err();
    assert_eq!(err, GrainSnapError::AtomTableFull);
    assert!(limited.lookup("accepted_atom").is_some());
    assert_eq!(limited.lookup("refused_atom"), None);
    assert_eq!(target.young_top, 0);
    assert_eq!(target.offheap_bin_count(), 0);
}

#[test]
fn non_fast_lane_terms_and_code_hash_mismatch_use_portable_etf_fallback() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let mut owner = RegionOwner::with_capacity(256, 0);

    let pid = RawWord::local_pid(0, 1, 77);
    let port = RawWord::port(12, 1);
    let mut closure_root = RawWord::nil();
    let mut ref_root = RawWord::nil();
    let mut pure_root = RawWord::nil();
    let self_fn_atom = atoms.intern("self");
    owner
        .with_heap_mut(|heap| {
            let r = heap.alloc_local_ref(dreamvm_core_word::alloc_ref_id());
            let clos = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                (u64::from(ATOM_ERLANG) << 32) | u64::from(self_fn_atom),
                &[RawWord::small(0)],
            );
            closure_root = heap.alloc_tuple(&[pid, clos]);
            ref_root = heap.alloc_tuple(&[port, r]);
            pure_root = heap.alloc_tuple(&[RawWord::atom(ATOM_OK), RawWord::small(555)]);
        })
        .unwrap();

    // Even in TeleportOnly mode, Pid/Port/Ref/Closure omit fast lane and emit PortableEtf.
    for term in [pid, port, closure_root, ref_root] {
        let (snap, has_fast) = pack_grain_snapshot_v1(
            &owner,
            None,
            term,
            9,
            hash_a(),
            GrainSnapPackMode::TeleportOnly,
            &atoms,
            &nodes,
            &local_id,
        )
        .unwrap();
        assert!(!has_fast);
        let hdr = inspect_grain_snapshot_v1(&snap).unwrap();
        assert_eq!(hdr.flags, FLAG_HAS_PORTABLE_ETF);
        assert_eq!(hdr.fast_lane_len, 0);

        let mut dst = RegionOwner::with_capacity(64, 0);
        let res = restore_grain_snapshot_v1(
            &snap,
            &mut dst,
            hash_a(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        )
        .unwrap();
        assert_eq!(res.lane, SnapLane::PortableEtf);
        assert_eq!(res.schema, 9);
    }

    // DurableDualLane with mismatched code_digest falls back to PortableEtf.
    let dual = pack_grain_snapshot_v1(
        &owner,
        None,
        pure_root,
        5,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;
    let mut dst_hash_mismatch = RegionOwner::with_capacity(64, 0);
    let res_fallback = restore_grain_snapshot_v1(
        &dual,
        &mut dst_hash_mismatch,
        hash_b(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(res_fallback.lane, SnapLane::PortableEtf);
    assert_eq!(res_fallback.schema, 5);

    // TeleportOnly with mismatched code_digest returns IncompatibleFastLane.
    let tp = pack_grain_snapshot_v1(
        &owner,
        None,
        pure_root,
        5,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;
    let mut dst_tp_err = RegionOwner::with_capacity(64, 0);
    let err = restore_grain_snapshot_v1(
        &tp,
        &mut dst_tp_err,
        hash_b(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap_err();
    assert_eq!(err, GrainSnapError::IncompatibleFastLane);
}

#[test]
fn grain_snapshot_rejects_noncanonical_immediates() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let mut target = RegionOwner::with_capacity(64, 0);
    for canonical in [RawWord::NIL, RawWord::EMPTY_TUPLE, RawWord::atom(ATOM_OK)] {
        let forged = RawWord(canonical.0 | (1 << 40));
        for (root, words) in [
            (forged, &[][..]),
            (
                RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0),
                &[RawWord::tuple_header(1), forged][..],
            ),
        ] {
            let frame =
                build_crafted_fast_lane_frame(root, words, &[], &[], atoms.frozen_len() as u32);
            let result = restore_grain_snapshot_v1(
                &frame,
                &mut target,
                hash_a(),
                &atoms,
                &nodes,
                &local_id,
                EtfDecodeOpts::default(),
            );
            assert!(
                matches!(result, Err(GrainSnapError::CorruptSnapshot(_))),
                "{result:?}"
            );
            assert_eq!(target.young_top, 0);
        }
    }
}

#[test]
fn resilience_verifier_rejects_corrupt_truncated_and_forged_snapshots() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let mut owner = RegionOwner::with_capacity(256, 0);
    let mut root = RawWord::nil();
    owner
        .with_heap_mut(|heap| {
            let rbin = alloc_binary_raw(heap, &[1u8; 100]);
            let sub = sub_binary_slice_raw(heap, rbin, 5, 20).unwrap();
            root = heap.alloc_tuple(&[RawWord::small(1), sub]);
        })
        .unwrap();

    let valid = pack_grain_snapshot_v1(
        &owner,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;

    let try_restore = |bytes: &[u8]| {
        let mut target = RegionOwner::with_capacity(64, 0);
        let res = restore_grain_snapshot_v1(
            bytes,
            &mut target,
            hash_a(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        );
        assert!(
            matches!(res, Err(GrainSnapError::CorruptSnapshot(_))),
            "expected CorruptSnapshot, got {res:?}"
        );
        assert_eq!(target.young_top, 0, "failed restore must not mutate target");
    };

    // 1. Every truncation prefix must return CorruptSnapshot.
    for len in 0..valid.len() {
        try_restore(&valid[..len]);
    }

    // 2. Trailing byte.
    let mut trailing = valid.clone();
    trailing.push(0);
    try_restore(&trailing);

    // 3. Single-bit flip at every byte position in the frame.
    for pos in 0..valid.len() {
        let mut flipped = valid.clone();
        flipped[pos] ^= 0x01;
        try_restore(&flipped);
    }

    // 4. Forged valid-CRC frames covering every structural invariant.
    let ceiling = atoms.frozen_len() as u32;

    // 4a. Out-of-bounds SPACE_YOUNG pointer.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 99),
        &[RawWord::tuple_header(1), RawWord::small(1)],
        &[],
        &[],
        ceiling,
    ));

    // 4b. Non-young pointers (SPACE_LITERAL, SPACE_OLD, SPACE_DETACHED, TAG_OVERFLOW).
    for bad_ptr in [
        RawWord::direct(TAG_TUPLE, SPACE_LITERAL, 0),
        RawWord::direct(TAG_TUPLE, SPACE_OLD, 0),
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
        RawWord::overflow_ref(TAG_TUPLE, 0),
    ] {
        try_restore(&build_crafted_fast_lane_frame(
            bad_ptr,
            &[RawWord::tuple_header(1), RawWord::small(1)],
            &[],
            &[],
            ceiling,
        ));
    }

    // 4c. Pointer tag mismatch (TAG_TUPLE pointing to Cons cell) & interior pointer.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0),
        &[RawWord::small(1), RawWord::NIL],
        &[],
        &[],
        ceiling,
    ));
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 1),
        &[RawWord::tuple_header(1), RawWord::small(1)],
        &[],
        &[],
        ceiling,
    ));

    // 4d. Smuggled TAG_HEADER inside Tuple element & smuggled HDR_CLOSURE.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0),
        &[RawWord::tuple_header(1), RawWord::tuple_header(0)],
        &[],
        &[],
        ceiling,
    ));
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[RawWord::closure_header(0, 0), RawWord(0)],
        &[],
        &[],
        ceiling,
    ));

    // 4e. RefcBin index out of range & RefcBin byte_len exceeding payload.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[RawWord::refc_bin_header(10), RawWord(0)],
        &[],
        &[],
        ceiling,
    ));
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[RawWord::refc_bin_header(100), RawWord(0)],
        &[],
        &[b"short"],
        ceiling,
    ));

    // 4f. SubBin out-of-range & SubBin -> SubBin chain.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            RawWord::sub_bin_header(0, 0),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
            RawWord(4),
            RawWord(4),
            RawWord::heap_bin_header(4),
            RawWord(0),
        ],
        &[],
        &[],
        ceiling,
    ));
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            RawWord::sub_bin_header(0, 0),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
            RawWord(0),
            RawWord(1),
            RawWord::sub_bin_header(0, 0),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 8),
            RawWord(0),
            RawWord(1),
            RawWord::heap_bin_header(4),
            RawWord(0),
        ],
        &[],
        &[],
        ceiling,
    ));

    // 4g. Unknown dynamic atom ID.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::atom(ceiling + 99),
        &[],
        &[],
        &[],
        ceiling,
    ));

    // 4h. Cyclic HAMT subnode pointer.
    let inner_hdr = dreamvm_core_heap::hamt::champ_header(false, 0, 1);
    let head_hdr = dreamvm_core_heap::hamt::champ_header(true, 0, 1);
    let meta = dreamvm_core_heap::hamt::champ_meta_word(1);
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            head_hdr,
            RawWord::small(1),
            meta,
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
            inner_hdr,
            meta,
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
        ],
        &[],
        &[],
        ceiling,
    ));

    // 4i. Cyclic Tuple & Cyclic Cons self-pointers must fail verification.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0),
        &[
            RawWord::tuple_header(1),
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0),
        ],
        &[],
        &[],
        ceiling,
    ));
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_YOUNG, 0),
        &[
            RawWord::small(1),
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_YOUNG, 0),
        ],
        &[],
        &[],
        ceiling,
    ));

    // 4j. Invalid header CRC rewrite check helper didn't pass invalid CRC accidentally.
    let mut bad_magic = valid;
    bad_magic[0] = b'X';
    rewrite_crc(&mut bad_magic);
    try_restore(&bad_magic);

    // 4k. TAG_BOXED pointing directly to an interior HAMT node (`ObjKind::HamtInner`) must fail.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[inner_hdr, meta, RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0)],
        &[],
        &[],
        ceiling,
    ));

    // 4l. Oversized HDR_HEAP_BIN (`> 64` bytes) must be rejected.
    let oversized_words = [
        RawWord::heap_bin_header(65),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
        RawWord(0),
    ];
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &oversized_words,
        &[],
        &[],
        ceiling,
    ));

    // 4m. HDR_FLATMAP with forged FLATMAP_FLAG_ALL_ATOMS on a non-atom key must be rejected.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            RawWord::flatmap_header(1, FLATMAP_FLAG_ALL_ATOMS),
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 3),
            RawWord::atom(ATOM_OK),
            RawWord::tuple_header(1),
            RawWord::small(1),
        ],
        &[],
        &[],
        ceiling,
    ));

    // 4n. A CHAMP head declaring two entries while holding one pair must be rejected.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            dreamvm_core_heap::hamt::champ_header(true, 1, 0),
            RawWord::small(2),
            RawWord::small(1),
            RawWord::small(7),
        ],
        &[],
        &[],
        ceiling,
    ));

    // 4o. A boxed integer whose top limb is zero must be rejected.
    try_restore(&build_crafted_fast_lane_frame(
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0),
        &[
            RawWord(HeaderWord::new(HeaderSubtag::BigInt, 0, 2).0),
            RawWord(0x1234),
            RawWord(0),
        ],
        &[],
        &[],
        ceiling,
    ));
}

#[test]
fn fast_lane_rejects_declared_metadata_counts_before_staging() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let ceiling = atoms.frozen_len() as u32;
    let mut target = RegionOwner::with_capacity(64, 0);
    // The fast lane starts at the outer header (58 bytes), then root + word count.
    const COUNTS: usize = 58 + 8;
    let restore = |frame: &[u8], target: &mut RegionOwner| {
        restore_grain_snapshot_v1(
            frame,
            target,
            hash_a(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        )
    };

    // Both declared counts fit the hard caps, but their minimum metadata extent cannot
    // fit the remaining lane bytes, so verification refuses before staging allocation.
    let mut frame =
        build_crafted_fast_lane_frame(RawWord::small(1), &[RawWord::small(7)], &[], &[], ceiling);
    frame[COUNTS + 4..COUNTS + 8].copy_from_slice(&(MAX_DELTA_ATOMS as u32).to_le_bytes());
    rewrite_crc(&mut frame);
    assert_eq!(
        restore(&frame, &mut target).unwrap_err(),
        GrainSnapError::CorruptSnapshot("atom table extent exceeds lane")
    );
    assert_eq!(target.young_top, 0);

    let mut frame =
        build_crafted_fast_lane_frame(RawWord::small(1), &[RawWord::small(7)], &[], &[], ceiling);
    frame[COUNTS + 8..COUNTS + 12].copy_from_slice(&(MAX_REFC_BINS as u32).to_le_bytes());
    rewrite_crc(&mut frame);
    assert_eq!(
        restore(&frame, &mut target).unwrap_err(),
        GrainSnapError::CorruptSnapshot("refc table extent exceeds lane")
    );
    assert_eq!(target.young_top, 0);
}

#[test]
fn fast_lane_restore_meets_sub_50us_latency_budget() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let k_state = RawWord::atom(atoms.intern("state"));
    let k_items = RawWord::atom(atoms.intern("items"));

    let mut owner = RegionOwner::with_capacity(4096, 0);
    let mut root = RawWord::nil();
    owner
        .with_heap_mut(|heap| {
            let mut list = RawWord::nil();
            for i in (0..40i64).rev() {
                let entry_bin = alloc_binary_raw(heap, b"payload-entry-0123456789");
                let item = heap.alloc_tuple(&[RawWord::small(i), entry_bin]);
                list = heap.alloc_cons(item, list);
            }
            let rbin = alloc_binary_raw(heap, &[0x42u8; 512]);
            let fmap = alloc_flatmap_pairs_with_atoms_raw(
                heap,
                Some(&atoms),
                &[
                    (RawWord::atom(ATOM_OK), RawWord::small(1)),
                    (k_state, rbin),
                    (k_items, list),
                ],
            )
            .unwrap();
            root = heap.alloc_tuple(&[RawWord::atom(ATOM_OK), fmap]);
        })
        .unwrap();

    let snap = pack_grain_snapshot_v1(
        &owner,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;

    // Warm up once, then measure 1,000 restores of this one warmed, pre-sized state. The
    // `50 us` average bound applies under `acceptance_strict_perf`; every other build
    // checks the `2,000 us` sanity bound instead.
    let mut target = RegionOwner::with_capacity(1024, 0);
    let first = restore_grain_snapshot_v1(
        &snap,
        &mut target,
        hash_a(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(first.lane, SnapLane::FastLane);

    const ITERS: u32 = 1_000;
    let start = Instant::now();
    for _ in 0..ITERS {
        target.young_top = 0;
        target.bins = dreamvm_core_heap::region::OffHeapBinTable::new();
        target.bin_vheap_young = 0;
        let res = restore_grain_snapshot_v1(
            &snap,
            &mut target,
            hash_a(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        )
        .unwrap();
        core::hint::black_box(res.root);
    }
    let avg_us = start.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(ITERS);
    eprintln!(
        "grain_snap fast-lane restore avg latency: {avg_us:.2} us ({} bytes)",
        snap.len()
    );
    #[cfg(acceptance_strict_perf)]
    assert!(
        avg_us < 50.0,
        "fast-lane restore avg {avg_us:.2} us exceeded 50 us budget"
    );
    #[cfg(not(acceptance_strict_perf))]
    assert!(
        avg_us < 2_000.0,
        "fast-lane restore avg {avg_us:.2} us exceeded 2000 us sanity bound"
    );
}

#[test]
fn nested_remapped_maps_on_non_empty_target_preserve_lookups_and_survive_gc() {
    let atoms_a = AtomTable::new();
    let nodes_a = NodeIdentityTable::new();
    let local_a = VmIdentity::new(&atoms_a, "nested_a@127.0.0.1", 1);
    let a_dx = RawWord::atom(atoms_a.intern("delta_x"));
    let a_dy = RawWord::atom(atoms_a.intern("delta_y"));
    let a_dz = RawWord::atom(atoms_a.intern("delta_z"));

    let mut src = RegionOwner::with_capacity(4096, 0);
    let mut root = RawWord::nil();
    src.with_heap_mut(|heap| {
        // Shared inner HAMT with >32 entries + dynamic atom keys.
        let mut h_child = alloc_empty_hamt_raw(heap);
        for i in 0..40i64 {
            h_child = hamt_insert_raw(
                heap,
                Some(&atoms_a),
                h_child,
                RawWord::small(i),
                RawWord::small(i + 100),
            )
            .unwrap();
        }
        h_child =
            hamt_insert_raw(heap, Some(&atoms_a), h_child, a_dx, RawWord::small(701)).unwrap();
        h_child =
            hamt_insert_raw(heap, Some(&atoms_a), h_child, a_dy, RawWord::small(702)).unwrap();

        // Single-entry FlatMap whose sole key is `h_child`.
        let single_fmap =
            alloc_flatmap_pairs_with_atoms_raw(heap, Some(&atoms_a), &[(h_child, a_dz)]).unwrap();

        // Multi-entry FlatMap containing `h_child` as a key and inside a tuple value.
        let nested_val = heap.alloc_tuple(&[a_dy, h_child]);
        let outer_fmap = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            Some(&atoms_a),
            &[
                (a_dx, single_fmap),
                (h_child, nested_val),
                (a_dz, RawWord::small(55)),
            ],
        )
        .unwrap();

        // Outer HAMT containing `h_child` BOTH as a direct key and inside a value, plus >32 entries.
        let mut h_parent = alloc_empty_hamt_raw(heap);
        for i in 0..40i64 {
            h_parent = hamt_insert_raw(
                heap,
                Some(&atoms_a),
                h_parent,
                RawWord::small(1000 + i),
                RawWord::small(i),
            )
            .unwrap();
        }
        h_parent =
            hamt_insert_raw(heap, Some(&atoms_a), h_parent, h_child, RawWord::small(900)).unwrap();
        let parent_val = heap.alloc_tuple(&[h_child, outer_fmap]);
        h_parent = hamt_insert_raw(heap, Some(&atoms_a), h_parent, a_dz, parent_val).unwrap();
        h_parent = hamt_insert_raw(
            heap,
            Some(&atoms_a),
            h_parent,
            outer_fmap,
            RawWord::small(901),
        )
        .unwrap();

        // Place `h_child` earlier in the root tuple than `h_parent` so reverse-offset
        // heuristics would have rebuilt `h_parent` first if not using true topological order!
        root = heap.alloc_tuple(&[h_child, single_fmap, outer_fmap, h_parent]);
    })
    .unwrap();

    let snap = pack_grain_snapshot_v1(
        &src,
        None,
        root,
        7,
        hash_a(),
        GrainSnapPackMode::TeleportOnly,
        &atoms_a,
        &nodes_a,
        &local_a,
    )
    .unwrap()
    .0;

    // Target VM B has reversed/shifted dynamic atom IDs and a small pre-populated heap (`base_idx > 0`)
    // that forces young growth during `rekey_remapped_maps_in_young` without running `collect_minor`.
    let atoms_b = AtomTable::new();
    let nodes_b = NodeIdentityTable::new();
    let local_b = VmIdentity::new(&atoms_b, "nested_b@127.0.0.1", 2);
    for n in ["pad_0", "pad_1", "pad_2", "pad_3", "pad_4"] {
        atoms_b.intern(n);
    }
    let b_dz = RawWord::atom(atoms_b.intern("delta_z"));
    let b_dy = RawWord::atom(atoms_b.intern("delta_y"));
    let b_dx = RawWord::atom(atoms_b.intern("delta_x"));
    assert_ne!(b_dx, a_dx);
    assert_ne!(b_dy, a_dy);
    assert_ne!(b_dz, a_dz);

    let mut target = RegionOwner::with_capacity(64, 0);
    let mut pre_root = RawWord::nil();
    target
        .with_heap_mut(|heap| {
            let b = alloc_binary_raw(heap, b"pre-existing-live-data");
            pre_root = heap.alloc_tuple(&[RawWord::atom(ATOM_OK), RawWord::small(4242), b]);
        })
        .unwrap();
    let base_idx = target.young_top;
    assert!(base_idx > 0);

    let restored = restore_grain_snapshot_v1(
        &snap,
        &mut target,
        hash_a(),
        &atoms_b,
        &nodes_b,
        &local_b,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(restored.lane, SnapLane::FastLane);

    let verify_all = |region: &mut RegionOwner, r_pre: RawWord, r_snap: RawWord| {
        region.reserve_young(64);
        region
            .with_heap_mut(|heap| {
                // Pre-existing term from `0..base_idx` stayed completely intact!
                let expected_b = alloc_binary_raw(heap, b"pre-existing-live-data");
                let expected_pre =
                    heap.alloc_tuple(&[RawWord::atom(ATOM_OK), RawWord::small(4242), expected_b]);
                assert!(beam_eq_exact_in_heap(
                    heap,
                    Some(&atoms_b),
                    r_pre,
                    expected_pre,
                ));

                let t = heap.object_tail(r_snap, TAG_TUPLE).unwrap().to_vec();
                let h_child = t[1];
                let single_fmap = t[2];
                let outer_fmap = t[3];
                let h_parent = t[4];

                assert_eq!(
                    hamt_get_in_heap(heap, Some(&atoms_b), h_child, b_dx),
                    Ok(RawWord::small(701))
                );
                assert_eq!(
                    hamt_get_in_heap(heap, Some(&atoms_b), h_child, b_dy),
                    Ok(RawWord::small(702))
                );
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), single_fmap, h_child),
                    Ok(b_dz)
                );
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), outer_fmap, b_dz),
                    Ok(RawWord::small(55))
                );
                let got_outer =
                    flatmap_or_hamt_get_in_heap(heap, Some(&atoms_b), outer_fmap, h_child).unwrap();
                let exp_outer = heap.alloc_tuple(&[b_dy, h_child]);
                assert!(beam_eq_exact_in_heap(
                    heap,
                    Some(&atoms_b),
                    got_outer,
                    exp_outer,
                ));
                assert_eq!(
                    hamt_get_in_heap(heap, Some(&atoms_b), h_parent, h_child),
                    Ok(RawWord::small(900))
                );
                assert_eq!(
                    hamt_get_in_heap(heap, Some(&atoms_b), h_parent, outer_fmap),
                    Ok(RawWord::small(901))
                );
                let got_parent = hamt_get_in_heap(heap, Some(&atoms_b), h_parent, b_dz).unwrap();
                let exp_parent = heap.alloc_tuple(&[h_child, outer_fmap]);
                assert!(beam_eq_exact_in_heap(
                    heap,
                    Some(&atoms_b),
                    got_parent,
                    exp_parent,
                ));
            })
            .unwrap();
    };

    let mut roots = [pre_root, restored.root];
    verify_all(&mut target, roots[0], roots[1]);

    // Survive minor GC then full GC after restore.
    target.collect_minor(&mut roots, None);
    verify_all(&mut target, roots[0], roots[1]);

    target.collect_full(&mut roots, None, true);
    verify_all(&mut target, roots[0], roots[1]);
}

#[test]
fn restored_snapshot_survives_minor_and_full_gc_across_all_types() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let k_dyn = RawWord::atom(atoms.intern("gc_dyn_atom"));

    let mut src = RegionOwner::with_capacity(4096, 0);
    let mut root = RawWord::nil();
    src.with_heap_mut(|heap| {
        let hbin = alloc_binary_raw(heap, b"inline-gc-bin");
        let rbin_bytes = vec![0x7Eu8; 256];
        let rbin = alloc_binary_raw(heap, &rbin_bytes);
        let sub_r = sub_binary_slice_raw(heap, rbin, 16, 48).unwrap();
        let big = from_i128(heap, -123_456_789_012_345_678_901_234_567_890_i128);
        let flt = heap.alloc_float(123.456_789);
        let fmap = alloc_flatmap_pairs_with_atoms_raw(
            heap,
            Some(&atoms),
            &[(k_dyn, sub_r), (RawWord::small(7), hbin)],
        )
        .unwrap();
        let mut hamt = alloc_empty_hamt_raw(heap);
        for i in 0..45i64 {
            hamt = hamt_insert_raw(
                heap,
                Some(&atoms),
                hamt,
                RawWord::small(i),
                RawWord::small(i * 3),
            )
            .unwrap();
        }
        hamt = hamt_insert_raw(heap, Some(&atoms), hamt, k_dyn, rbin).unwrap();
        let tup = heap.alloc_tuple(&[hbin, rbin, sub_r, big, flt, fmap, hamt]);
        let tail = heap.alloc_cons(k_dyn, RawWord::NIL);
        root = heap.alloc_cons(tup, tail);
    })
    .unwrap();

    let snap = pack_grain_snapshot_v1(
        &src,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;

    let mut target = RegionOwner::with_capacity(4096, 0);
    let restored = restore_grain_snapshot_v1(
        &snap,
        &mut target,
        hash_a(),
        &atoms,
        &nodes,
        &local_id,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(restored.lane, SnapLane::FastLane);

    let mut roots = [restored.root];
    target.collect_minor(&mut roots, None);
    target.collect_full(&mut roots, None, true);

    // Verify directly against source ETF round-tripped back onto target after minor + full GC.
    let src_etf = src
        .with_turn_read(root, |s_read, _| {
            encode_etf_v131(
                s_read,
                root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();
    target.reserve_young(1024);
    let expected = target
        .with_heap_mut(|heap| {
            decode_etf_v131_to_heap(
                &src_etf,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
        })
        .unwrap()
        .0
        .unwrap();
    let final_ok = target
        .with_heap_mut(|heap| beam_eq_exact_in_heap(heap, Some(&atoms), roots[0], expected.root))
        .unwrap()
        .0;
    assert!(final_ok);
}

#[test]
fn portable_restore_requires_an_empty_target() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let mut target = RegionOwner::with_capacity(64, 0);
    let (root, _) = target
        .with_heap_mut(|heap| heap.alloc_tuple2(RawWord::small(1), RawWord::small(2)))
        .unwrap();
    let frame = pack_grain_snapshot_v1(
        &target,
        None,
        root,
        1,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;
    let before = target.young_top;
    assert_eq!(
        restore_grain_snapshot_v1(
            &frame,
            &mut target,
            hash_b(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        ),
        Err(GrainSnapError::HeapInvalid)
    );
    assert_eq!(target.young_top, before);
}

#[test]
fn invalid_portable_term_does_not_reserve_for_the_frame_length() {
    let (atoms, nodes, local_id) = make_vm_ctx();
    let owner = RegionOwner::with_capacity(64, 0);
    let mut frame = pack_grain_snapshot_v1(
        &owner,
        None,
        RawWord::small(1),
        1,
        hash_a(),
        GrainSnapPackMode::DurableDualLane,
        &atoms,
        &nodes,
        &local_id,
    )
    .unwrap()
    .0;
    let etf_len = inspect_grain_snapshot_v1(&frame).unwrap().etf_lane_len as usize;
    let etf_tag = frame.len() - 4 - etf_len + 1;
    frame[etf_tag] = 0;
    rewrite_crc(&mut frame);

    let mut target = RegionOwner::with_capacity(1, 0);
    let before = target.young_words();
    assert!(matches!(
        restore_grain_snapshot_v1(
            &frame,
            &mut target,
            hash_b(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        ),
        Err(GrainSnapError::EtfDecode(_))
    ));
    assert_eq!(target.young_words(), before);
}

#[test]
fn frozen_atom_slots_must_have_the_same_names_for_fast_restore() {
    use dreamvm_core_word::frozen_atoms::FrozenAtomBase;

    let source = AtomTable::with_frozen_base(Arc::new(
        FrozenAtomBase::from_atoms(["source_state"]).unwrap(),
    ));
    let destination = AtomTable::with_frozen_base(Arc::new(
        FrozenAtomBase::from_atoms(["other_state"]).unwrap(),
    ));
    let nodes = NodeIdentityTable::new();
    let local_source = VmIdentity::new(&source, "grain_source", 1);
    let local_destination = VmIdentity::new(&destination, "grain_destination", 1);
    let owner = RegionOwner::with_capacity(64, 0);
    let root = RawWord::atom(source.intern("source_state"));
    let restore = |mode, destination: &AtomTable, local_destination: &VmIdentity| {
        let frame = pack_grain_snapshot_v1(
            &owner,
            None,
            root,
            1,
            hash_a(),
            mode,
            &source,
            &nodes,
            &local_source,
        )
        .unwrap()
        .0;
        restore_grain_snapshot_v1(
            &frame,
            &mut RegionOwner::with_capacity(64, 0),
            hash_a(),
            destination,
            &nodes,
            local_destination,
            EtfDecodeOpts::default(),
        )
    };
    assert_eq!(
        restore(
            GrainSnapPackMode::TeleportOnly,
            &destination,
            &local_destination
        ),
        Err(GrainSnapError::IncompatibleFastLane)
    );
    let restored = restore(
        GrainSnapPackMode::DurableDualLane,
        &destination,
        &local_destination,
    )
    .unwrap();
    assert_eq!(restored.lane, SnapLane::PortableEtf);
    assert_eq!(
        destination
            .resolve(restored.root.as_atom().unwrap())
            .as_deref(),
        Some("source_state")
    );

    let compatible = restore(GrainSnapPackMode::TeleportOnly, &source, &local_source).unwrap();
    assert_eq!(compatible.lane, SnapLane::FastLane);
    assert_eq!(compatible.root, root);
}

#[test]
fn shared_hamt_subtree_must_fit_each_path() {
    use dreamvm_core_heap::hamt::{HAMT_MAX_PATH, champ_header, champ_meta_word};

    let (atoms, nodes, local_id) = make_vm_ctx();
    let ptr = |idx| RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
    let mut words = vec![
        champ_header(true, 0, 0b11),
        RawWord::small(2),
        champ_meta_word(0b11),
        ptr(11),
        ptr(5),
        champ_header(false, 0, 1),
        champ_meta_word(1),
        ptr(8),
        champ_header(false, 1, 0),
        RawWord::small(1),
        RawWord::small(2),
    ];
    // The shared subtree fits under the first edge. At maximum depth on the
    // second path its own child would exceed the walker's limit.
    for _ in 1..HAMT_MAX_PATH {
        let next = words.len() + 3;
        words.extend([champ_header(false, 0, 1), champ_meta_word(1), ptr(next)]);
    }
    let last = words.len() - 1;
    words[last] = ptr(5);
    let frame = build_crafted_fast_lane_frame(ptr(0), &words, &[], &[], atoms.frozen_len() as u32);
    assert_eq!(
        restore_grain_snapshot_v1(
            &frame,
            &mut RegionOwner::with_capacity(64, 0),
            hash_a(),
            &atoms,
            &nodes,
            &local_id,
            EtfDecodeOpts::default(),
        ),
        Err(GrainSnapError::CorruptSnapshot("hamt depth exceeds limit"))
    );
}
