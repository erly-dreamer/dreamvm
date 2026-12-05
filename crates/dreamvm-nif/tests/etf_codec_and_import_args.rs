//! Direct `erly_etf::Term` codec, `CachedAtomKey`, and `ImportArgPack` tests.

#![forbid(unsafe_code)]

use std::sync::Arc;

use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{ATOM_TRUE, AtomTable, NodeIdentityTable, RawWord};
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CachedAtomKey, HeapMutSink, OwnedTerm, TurnByteScratch, TurnDecoder,
};
use dreamvm_nif::imports::ImportArgBuilder;
use dreamvm_nif::types::{ByteList, Bytes};
use erly_etf::{BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term};
use erly_symbols::{Atom, Pid, Port, Ref};

fn roundtrip_etf_term(
    term: &Term,
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
    nodes: &Arc<NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
) -> Term {
    let mut owner = RegionOwner::with_capacity(256, 16);
    let from = owner.young_top;
    let (res, ov) = owner
        .with_heap_mut(|h| {
            let mut sink = HeapMutSink::new(h, atoms)
                .with_shared_cold_table(resources)
                .with_node_table(nodes)
                .with_local_node(local_node.as_str(), creation);
            term.encode_beam(&mut sink)
        })
        .expect("heap mut available");
    let mut root = res.expect("encode succeeds");
    if let Some(overflow) = ov {
        owner.absorb_overflow(overflow, from, core::slice::from_mut(&mut root));
    }

    owner
        .with_turn_read(root, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, atoms, &scratch)
                .with_shared_cold_table(resources)
                .with_node_table(nodes)
                .with_local_node(local_node, creation)
                .with_vm_arcs(atoms, Some(resources), Some(nodes));
            Term::decode_beam(&dec, bw).expect("decode succeeds")
        })
        .expect("turn read available")
}

#[test]
fn cached_atom_key_caches_by_atom_table_id_without_manual_domain() {
    static KEY: CachedAtomKey = CachedAtomKey::new("cached_atom_key_probe");
    let atoms_a = AtomTable::with_bootstrap();
    let atoms_b = AtomTable::with_bootstrap();
    // Seed an extra atom in `atoms_b` so the interned IDs differ between tables.
    let _ = atoms_b.intern("padding_before_probe");

    assert_eq!(KEY.lookup_existing(&atoms_a, 0), None);
    let id_a = KEY.intern(&atoms_a, 0).expect("intern in A");
    assert_eq!(KEY.intern(&atoms_a, 0).expect("repeat intern in A"), id_a);
    assert_eq!(KEY.lookup_existing(&atoms_a, 0), Some(id_a));

    assert_eq!(KEY.lookup_existing(&atoms_b, 0), None);
    let id_b = KEY.intern(&atoms_b, 0).expect("intern in B");
    assert_ne!(id_a, id_b);
    assert_eq!(KEY.intern(&atoms_b, 0).expect("repeat intern in B"), id_b);
    assert_eq!(KEY.lookup_existing(&atoms_b, 0), Some(id_b));
    assert_eq!(KEY.lookup_existing(&atoms_a, 0), Some(id_a));
}

#[test]
fn erly_etf_term_roundtrips_all_seventeen_variants_and_deep_nesting() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let resources = Arc::new(SharedColdResourceTable::new());
    let nodes = Arc::new(NodeIdentityTable::new());
    let local_node = Atom::known("alpha@127.0.0.1");
    let remote_node = Atom::known("beta@127.0.0.1");
    let creation = 7;

    let mut hamt_pairs = Vec::new();
    for i in 0..40_u8 {
        hamt_pairs.push((
            Term::SmallInteger(i),
            Term::Binary(vec![i; if i == 39 { 96 } else { 4 }]),
        ));
    }

    let complex = Term::Tuple(vec![
        Term::SmallInteger(0),
        Term::SmallInteger(255),
        Term::Integer(-123_456),
        // Fits in 61-bit TAG_SMALL on BEAM, widens to BigInt in erly_etf::Term:
        Term::BigInt(erly_etf::BigInt {
            sign: Sign::Negative,
            digits: 10_000_000_000_u64.to_le_bytes()[..5].to_vec(),
        }),
        // Multi-limb BigInt (> 64 bits):
        Term::BigInt(erly_etf::BigInt {
            sign: Sign::Positive,
            digits: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        }),
        Term::Float(EtfFloat::try_from(-3.125).expect("finite")),
        Term::Atom(Atom::known("hello_world")),
        Term::Nil,
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::Atom(Atom::known("two"))],
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: vec![Term::Atom(Atom::known("improper_head"))],
            tail: Box::new(Term::SmallInteger(99)),
        },
        Term::Binary(b"short inline bin".to_vec()),
        Term::Binary(vec![0xAB; 256]),
        Term::BitBinary(BitBinary::new(vec![0b1010_1000, 0b1110_0000], 3).expect("valid bits")),
        Term::Map(vec![
            (Term::Atom(Atom::known("a")), Term::SmallInteger(1)),
            (Term::Atom(Atom::known("b")), Term::SmallInteger(2)),
        ]),
        Term::Map(hamt_pairs),
        Term::native_record(NativeRecord {
            module: Atom::known("rec_mod"),
            name: Atom::known("user"),
            is_exported: true,
            fields: vec![
                (Atom::known("id"), Term::SmallInteger(42)),
                (Atom::known("role"), Term::Atom(Atom::known("admin"))),
            ],
        }),
        Term::Pid(Pid::new(local_node.clone(), 12, 0, creation)),
        Term::Pid(Pid::new(remote_node.clone(), 99, 2, 3)),
        Term::Port(Port::new(local_node.clone(), 5, creation)),
        Term::Port(Port::new(remote_node.clone(), 88, 3)),
        Term::Reference(Ref::new(local_node.clone(), creation, &[11, 22, 33]).expect("ref")),
        Term::Reference(Ref::new(remote_node.clone(), 3, &[44, 55, 66, 77]).expect("wide ref")),
        Term::Export(Export {
            module: Atom::known("lists"),
            function: Atom::known("reverse"),
            arity: 1,
        }),
        Term::new_fun(NewFun {
            size: 0,
            arity: 2,
            uniq: [0x11; 16],
            index: 3,
            module: Atom::known("my_fun_mod"),
            old_index: 3,
            old_uniq: 0x1234_5678,
            pid: Pid::new(local_node.clone(), 7, 0, creation),
            free_vars: vec![Term::SmallInteger(9), Term::Atom(Atom::known("captured"))],
        }),
    ]);

    let decoded = roundtrip_etf_term(&complex, &atoms, &resources, &nodes, &local_node, creation);
    // Maps reorder keys into canonical BEAM order on heap, so equality between
    // the original and the decoded term is judged by OwnedTerm `=:=` (exact
    // term equality over canonical encodings), not by `Term` AST equality;
    // the deep-tuple round trip below still compares the AST directly.
    let orig_owned = OwnedTerm::encode(&complex).expect("owned encode");
    let dec_owned = OwnedTerm::encode(&decoded).expect("owned encode decoded");
    assert_eq!(orig_owned, dec_owned);

    // Verify 4,000-deep nested tuple does not overflow the Rust call stack.
    let mut deep = Term::SmallInteger(7);
    for _ in 0..4_000 {
        deep = Term::Tuple(vec![deep]);
    }
    let deep_rt = roundtrip_etf_term(&deep, &atoms, &resources, &nodes, &local_node, creation);
    assert_eq!(deep_rt, deep);
}

#[test]
fn import_arg_pack_inlines_immediates_and_packs_compounds_in_one_slab() {
    let atoms = AtomTable::with_bootstrap();
    let resources = SharedColdResourceTable::new();
    let nodes = NodeIdentityTable::new();
    let local_node = Atom::known("nonode@nohost");

    let mut imm_builder =
        ImportArgBuilder::new(3, &atoms, Some(&resources), Some(&nodes), &local_node, 0);
    imm_builder.push(&42_i64).expect("push i64");
    imm_builder.push(&true).expect("push bool");
    imm_builder.push(&Atom::known("fast")).expect("push atom");
    let imm_pack = imm_builder.finish().expect("finish inline pack");
    assert_eq!(imm_pack.len(), 3);
    let fast_id = atoms.lookup("fast").expect("atom interned");
    assert_eq!(
        imm_pack
            .inline_immediates()
            .expect("<= 8 immediate args stay inline without a detached slab"),
        &[
            RawWord::small(42),
            RawWord::atom(ATOM_TRUE),
            RawWord::atom(fast_id),
        ],
        "inline argument words must keep their values and order"
    );

    let mut comp_builder =
        ImportArgBuilder::new(2, &atoms, Some(&resources), Some(&nodes), &local_node, 0);
    comp_builder
        .push(&Bytes::copy_from_slice(b"payload"))
        .expect("push bytes");
    comp_builder
        .push(&ByteList::copy_from_slice(b"abc"))
        .expect("push byte list");
    let comp_pack = comp_builder.finish().expect("finish compound pack");
    assert_eq!(comp_pack.len(), 2);
    assert!(comp_pack.inline_immediates().is_none());

    let mut owner = RegionOwner::with_capacity(64, 8);
    let roots = comp_pack
        .materialize_onto(&mut owner)
        .expect("materialize onto owner");
    assert_eq!(roots.len(), 2);
    let [first, second] = roots.as_slice() else {
        panic!("two materialized argument roots expected");
    };
    owner
        .with_turn_read(*first, |read, first_bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            let binary: Bytes = dec.decode(first_bw).expect("decode first argument");
            assert_eq!(binary.as_slice(), b"payload");
            let byte_list: ByteList = dec
                .decode(read.brand(*second))
                .expect("decode second argument");
            assert_eq!(byte_list.as_slice(), b"abc");
        })
        .expect("turn read available");
}

#[test]
fn owned_term_cross_table_remap_rebuilds_hamt_and_remaps_closure_and_native_record_atoms() {
    use dreamvm_core_heap::term_cmp::map_get_general;
    use dreamvm_core_word::{NATIVE_FUN_WIRE_MAGIC, RawWord};

    let local_node = Atom::known("alpha@127.0.0.1");
    let remote_node = Atom::known("remote_peer@127.0.0.1");
    let creation = 5;

    // 40-atom-key root HAMT (`> 32` keys) + nested 36-key HAMT (including an ExternalId Pid key)
    // inside a tuple/list alongside `Export`, `NewFun` (`WIRE_FUN` + `NATIVE_FUN`), and `NativeRecord`.
    let outer_pairs: Vec<(Term, Term)> = (0..40_u32)
        .map(|i| {
            (
                Term::Atom(Atom::from_utf8(format!("outer_hamt_key_{i}").as_bytes()).unwrap()),
                Term::SmallInteger((i as u8).wrapping_add(10)),
            )
        })
        .collect();

    let ext_pid = Pid::new(remote_node.clone(), 42, 1, 9);
    let mut nested_pairs: Vec<(Term, Term)> = (0..36_u32)
        .map(|i| {
            (
                Term::Atom(Atom::from_utf8(format!("nested_hamt_key_{i}").as_bytes()).unwrap()),
                Term::Integer((i as i32) * 100),
            )
        })
        .collect();
    nested_pairs.push((Term::Pid(ext_pid.clone()), Term::SmallInteger(222)));

    let export_term = Term::Export(Export {
        module: Atom::known("shifted_export_mod"),
        function: Atom::known("shifted_export_fn"),
        arity: 3,
    });
    let wire_fun_term = Term::new_fun(NewFun {
        size: 0,
        arity: 2,
        uniq: [0x5A; 16],
        index: 7,
        module: Atom::known("shifted_wire_fun_mod"),
        old_index: 7,
        old_uniq: 0x0BAD_F00D,
        pid: Pid::new(local_node.clone(), 1, 0, creation),
        free_vars: vec![
            Term::Atom(Atom::known("shifted_captured_atom")),
            Term::SmallInteger(77),
        ],
    });
    let native_fun_term = Term::new_fun(NewFun {
        size: 0,
        arity: 1,
        uniq: NATIVE_FUN_WIRE_MAGIC,
        index: 0,
        module: Atom::known("shifted_native_fun_mod"),
        old_index: 1,
        old_uniq: 0,
        pid: Pid::new(local_node.clone(), 1, 0, creation),
        free_vars: vec![Term::SmallInteger(99)],
    });
    let native_rec_term = Term::native_record(NativeRecord {
        module: Atom::known("shifted_rec_mod"),
        name: Atom::known("shifted_rec_name"),
        is_exported: true,
        fields: vec![
            (Atom::known("alpha_field"), Term::SmallInteger(11)),
            (
                Atom::known("beta_field"),
                Term::Atom(Atom::known("shifted_field_val")),
            ),
        ],
    });

    let inverted_flatmap = Term::Map(vec![
        (Term::Atom(Atom::known("z_flat_key")), Term::SmallInteger(1)),
        (Term::Atom(Atom::known("a_flat_key")), Term::SmallInteger(2)),
    ]);
    let inverted_tuple_key_flatmap = Term::Map(vec![
        (
            Term::Tuple(vec![
                Term::Atom(Atom::known("z_tuple_key")),
                Term::SmallInteger(1),
            ]),
            Term::SmallInteger(10),
        ),
        (
            Term::Tuple(vec![
                Term::Atom(Atom::known("a_tuple_key")),
                Term::SmallInteger(2),
            ]),
            Term::SmallInteger(20),
        ),
    ]);

    let payload = Term::Tuple(vec![
        Term::Map(outer_pairs),
        Term::List {
            elements: vec![Term::Map(nested_pairs)],
            tail: Box::new(Term::Nil),
        },
        export_term.clone(),
        wire_fun_term.clone(),
        native_fun_term.clone(),
        native_rec_term.clone(),
        inverted_flatmap,
        inverted_tuple_key_flatmap,
    ]);

    let owned = OwnedTerm::encode(&payload).expect("encode composite OwnedTerm");

    // Fresh destination `AtomTable` and `NodeIdentityTable` pre-seeded with padding entries
    // AND inverted atom-ID order (`a_*` interned before `z_*`) so both CHAMP hashes and FlatMap
    // key sort order shift across tables!
    let dst_atoms = Arc::new(AtomTable::with_bootstrap());
    let _ = dst_atoms.intern("a_flat_key");
    let _ = dst_atoms.intern("z_flat_key");
    let _ = dst_atoms.intern("a_tuple_key");
    let _ = dst_atoms.intern("z_tuple_key");
    for i in 0..64 {
        let _ = dst_atoms.intern(&format!("dst_padding_atom_{i}"));
    }
    let dst_nodes = Arc::new(NodeIdentityTable::new());
    for i in 0..8 {
        let _ = dst_nodes.intern(&format!("pad{i}@127.0.0.1"), i + 1);
    }
    let dst_resources = Arc::new(SharedColdResourceTable::new());

    let mut dst_owner = RegionOwner::with_capacity(512, 16);
    let from = dst_owner.young_top;
    let (res, ov) = dst_owner
        .with_heap_mut(|h| {
            let mut sink = HeapMutSink::new(h, &dst_atoms)
                .with_shared_cold_table(&dst_resources)
                .with_node_table(&dst_nodes)
                .with_local_node(local_node.as_str(), creation);
            owned.encode_beam(&mut sink)
        })
        .expect("heap mut available");
    let mut dst_root = res.expect("cross-table OwnedTerm encode succeeds");
    if let Some(overflow) = ov {
        dst_owner.absorb_overflow(overflow, from, core::slice::from_mut(&mut dst_root));
    }

    // Encode `ext_pid` onto `dst_owner` as well so we can probe `map_get_general` with it!
    let from_pid = dst_owner.young_top;
    let (pid_res, pid_ov) = dst_owner
        .with_heap_mut(|h| {
            let mut sink = HeapMutSink::new(h, &dst_atoms)
                .with_node_table(&dst_nodes)
                .with_local_node(local_node.as_str(), creation);
            ext_pid.encode_beam(&mut sink)
        })
        .expect("heap mut available");
    let mut dst_ext_pid_word = pid_res.expect("encode ext_pid");
    if let Some(overflow) = pid_ov {
        dst_owner.absorb_overflow(
            overflow,
            from_pid,
            core::slice::from_mut(&mut dst_ext_pid_word),
        );
    }

    // Also encode native `#{a_flat_key => 2, z_flat_key => 1}` and tuple-key flatmap directly on
    // `dst_owner` to prove `beam_eq_exact_in_heap` (`=:=`) holds after cross-table re-sorting!
    let native_flat_expected = Term::Map(vec![
        (Term::Atom(Atom::known("a_flat_key")), Term::SmallInteger(2)),
        (Term::Atom(Atom::known("z_flat_key")), Term::SmallInteger(1)),
    ]);
    let native_tuple_flat_expected = Term::Map(vec![
        (
            Term::Tuple(vec![
                Term::Atom(Atom::known("a_tuple_key")),
                Term::SmallInteger(2),
            ]),
            Term::SmallInteger(20),
        ),
        (
            Term::Tuple(vec![
                Term::Atom(Atom::known("z_tuple_key")),
                Term::SmallInteger(1),
            ]),
            Term::SmallInteger(10),
        ),
    ]);
    let from_expected = dst_owner.young_top;
    let (exp_res, exp_ov) = dst_owner
        .with_heap_mut(|h| {
            let mut sink = HeapMutSink::new(h, &dst_atoms)
                .with_node_table(&dst_nodes)
                .with_local_node(local_node.as_str(), creation);
            let a = native_flat_expected.encode_beam(&mut sink)?;
            let b = native_tuple_flat_expected.encode_beam(&mut sink)?;
            Ok::<_, dreamvm_nif::core_codec::CoreEncodeError>((a, b))
        })
        .expect("heap mut available");
    let (mut exp_flat_w, mut exp_tuple_flat_w) = exp_res.expect("encode expected flatmaps");
    if let Some(overflow) = exp_ov {
        let mut roots = [exp_flat_w, exp_tuple_flat_w];
        dst_owner.absorb_overflow(overflow, from_expected, &mut roots);
        [exp_flat_w, exp_tuple_flat_w] = roots;
    }

    let (remapped_flat_raw, remapped_tuple_flat_raw) = dst_owner
        .with_turn_read(dst_root, |read, bw| {
            // 1. Verify `map_get_general` (`maps:get`) succeeds for all 40 outer HAMT keys!
            let outer_map = read.tuple_element_1based(bw, 1).expect("outer map elem");
            for i in 0..40_u32 {
                let key_name = format!("outer_hamt_key_{i}");
                let atom_id = dst_atoms.lookup(&key_name).expect("outer key interned");
                let found =
                    map_get_general(read, None, outer_map.raw(), RawWord::atom(atom_id), None)
                        .expect("valid HAMT")
                        .unwrap_or_else(|| panic!("missing remapped outer HAMT key {key_name}"));
                assert_eq!(found, RawWord::small(i64::from((i as u8).wrapping_add(10))));
            }

            // 2. Verify `map_get_general` succeeds for all 36 atom keys + 1 ExternalId Pid key
            // in the nested `[Map]` element!
            let list_bw = read.tuple_element_1based(bw, 2).expect("nested list elem");
            let (nested_map, _tail) = read.as_cons(list_bw).expect("non-empty list");
            for i in 0..36_u32 {
                let key_name = format!("nested_hamt_key_{i}");
                let atom_id = dst_atoms.lookup(&key_name).expect("nested key interned");
                let found =
                    map_get_general(read, None, nested_map.raw(), RawWord::atom(atom_id), None)
                        .expect("valid nested HAMT")
                        .unwrap_or_else(|| panic!("missing remapped nested HAMT key {key_name}"));
                assert_eq!(found, RawWord::small(i64::from(i) * 100));
            }
            let pid_found = map_get_general(read, None, nested_map.raw(), dst_ext_pid_word, None)
                .expect("valid nested HAMT for pid")
                .expect("remapped ExternalId Pid key must hash to canonical CHAMP bucket");
            assert_eq!(pid_found, RawWord::small(222));

            let remapped_flat = read
                .tuple_element_1based(bw, 7)
                .expect("flatmap elem")
                .raw();
            let remapped_tuple_flat = read
                .tuple_element_1based(bw, 8)
                .expect("tuple-key flatmap elem")
                .raw();

            // 4. Verify `Export`, `NewFun` (`WIRE_FUN` & `NATIVE_FUN`), and `NativeRecord`
            // decode back with exact remapped atoms!
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &dst_atoms, &scratch)
                .with_shared_cold_table(&dst_resources)
                .with_node_table(&dst_nodes)
                .with_local_node(&local_node, creation)
                .with_vm_arcs(&dst_atoms, Some(&dst_resources), Some(&dst_nodes));
            let decoded = Term::decode_beam(&dec, bw).expect("decode remapped composite Term");
            let Term::Tuple(ref elems) = decoded else {
                panic!("expected 8-tuple, got {decoded:?}");
            };
            assert_eq!(elems.len(), 8);
            assert_eq!(elems[2], export_term);
            assert_eq!(elems[3], wire_fun_term);
            assert_eq!(elems[4], native_fun_term);
            assert_eq!(elems[5], native_rec_term);
            (remapped_flat, remapped_tuple_flat)
        })
        .expect("turn read available");

    // 3. Verify `FlatMap` (`<= 32` keys) re-sorts both immediate atom keys and compound
    // tuple keys in destination `AtomTable` order so `=:=` (`beam_eq_exact_in_heap`) is true!
    let _ = dst_owner
        .with_heap_mut(|h| {
            use dreamvm_core_heap::compare::beam_eq_exact_in_heap;
            assert!(
                beam_eq_exact_in_heap(h, None, remapped_flat_raw, exp_flat_w),
                "remapped all-atom FlatMap must re-sort keys to match destination AtomTable =:="
            );
            assert!(
                beam_eq_exact_in_heap(h, None, remapped_tuple_flat_raw, exp_tuple_flat_w),
                "remapped compound-key FlatMap must re-sort keys in destination AtomTable order"
            );
        })
        .expect("heap mut available");
}

fn envelope_reply(
    envelope: impl BeamEncode,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
) -> dreamvm_nif::imports::ImportReply {
    let local_node = Atom::known("nonode@nohost");
    let slab = dreamvm_nif::core_codec::encode_to_detached_slab_with_node(
        &envelope,
        Arc::clone(&atoms),
        Some(Arc::clone(&resources)),
        None,
        &local_node,
        0,
    )
    .expect("envelope encodes onto a detached slab");
    dreamvm_nif::imports::ImportReply {
        slab,
        atoms,
        resources: Some(resources),
        nodes: None,
        local_node,
        creation: 0,
    }
}

#[test]
fn result_reply_decode_paths_are_relative_to_the_retained_envelope() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let resources = Arc::new(SharedColdResourceTable::new());

    // A payload-root failure reports the envelope element that failed, not "".
    let err = dreamvm_nif::imports::decode_import_result_reply::<String, String>(envelope_reply(
        (Atom::known("ok"), 42_i64),
        Arc::clone(&atoms),
        Arc::clone(&resources),
    ))
    .expect_err("integer payload does not decode as String");
    let failure = err.decode_failure().expect("ResultDecode failure");
    assert_eq!(
        failure.path(),
        "[1]",
        "path must address the retained envelope root"
    );

    // An unknown tag reports the tag element.
    let err = dreamvm_nif::imports::decode_import_result_reply::<String, String>(envelope_reply(
        (42_i64, "unused"),
        Arc::clone(&atoms),
        Arc::clone(&resources),
    ))
    .expect_err("unknown envelope tag");
    let failure = err.decode_failure().expect("ResultDecode failure");
    assert_eq!(
        failure.path(),
        "[0]",
        "tag errors address envelope element 0"
    );

    // A non-2-tuple reply decodes from the retained root, so the path stays "".
    let err = dreamvm_nif::imports::decode_import_result_reply::<String, String>(envelope_reply(
        7_i64,
        Arc::clone(&atoms),
        resources,
    ))
    .expect_err("non-tuple reply");
    let failure = err.decode_failure().expect("ResultDecode failure");
    assert_eq!(failure.path(), "");
}

#[test]
fn import_arg_builder_caps_oversized_reservation_hints() {
    let atoms = AtomTable::with_bootstrap();
    let resources = SharedColdResourceTable::new();
    let nodes = NodeIdentityTable::new();
    let local_node = Atom::known("nonode@nohost");

    for hint in [usize::MAX, usize::MAX / 8] {
        let mut builder =
            ImportArgBuilder::new(hint, &atoms, Some(&resources), Some(&nodes), &local_node, 0);
        builder.push(&42_i64).expect("push i64");
        builder
            .push(&Bytes::copy_from_slice(b"ok"))
            .expect("push bytes");
        let pack = builder.finish().expect("finish pack");
        assert_eq!(pack.len(), 2);
    }
}

#[test]
fn retire_import_argument_contains_duplicate_and_nested_panic_disposal() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // A `catch_unwind` payload can own a panicking `Drop` whose own panic
    // payload ALSO has a panicking `Drop` (via `panic_any`). Disposing a
    // discarded retirement outcome must stay contained so every later argument
    // still retires and `finish_import_retirement` resumes the first panic.
    struct InnerPayload;
    impl Drop for InnerPayload {
        fn drop(&mut self) {
            panic!("inner payload disposal boom");
        }
    }
    struct OuterPayload;
    impl Drop for OuterPayload {
        fn drop(&mut self) {
            std::panic::panic_any(InnerPayload);
        }
    }
    struct PanicsWithNestedPayloadDrop;
    impl Drop for PanicsWithNestedPayloadDrop {
        fn drop(&mut self) {
            std::panic::panic_any(OuterPayload);
        }
    }
    struct PanicsFirst;
    impl Drop for PanicsFirst {
        fn drop(&mut self) {
            panic!("first argument drop boom");
        }
    }
    struct RecordsDrop(Arc<AtomicBool>);
    impl Drop for RecordsDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let third_retired = Arc::new(AtomicBool::new(false));
    let mut first_panic: Option<Box<dyn std::any::Any + Send>> = None;
    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dreamvm_nif::imports::retire_import_argument(PanicsFirst, &mut first_panic);
        dreamvm_nif::imports::retire_import_argument(PanicsWithNestedPayloadDrop, &mut first_panic);
        dreamvm_nif::imports::retire_import_argument(
            RecordsDrop(Arc::clone(&third_retired)),
            &mut first_panic,
        );
    }));
    assert!(
        retired.is_ok(),
        "nested payload disposal must stay contained inside retire_import_argument"
    );
    assert!(
        third_retired.load(Ordering::SeqCst),
        "arguments after a nested-panic drop must still be retired"
    );
    assert!(
        first_panic.is_some(),
        "the first panic is preserved for re-raise"
    );

    let resumed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dreamvm_nif::imports::finish_import_retirement(first_panic);
    }));
    let payload = resumed.expect_err("finish_import_retirement re-raises the held panic");
    assert_eq!(
        payload.downcast_ref::<&'static str>().copied(),
        Some("first argument drop boom"),
        "the first panic payload must be preserved"
    );
}

/// A hand-written encoder that names one record field but supplies no values.
struct MismatchedRecord;

impl BeamEncode for MismatchedRecord {
    fn encode_beam<S: dreamvm_nif::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, dreamvm_nif::CoreEncodeError> {
        let module = sink.atoms().intern("shapes");
        let field = sink.atoms().intern("x");
        sink.write_native_record(module, module, true, &[field], &[])
    }
}

#[test]
fn rejected_native_record_leaves_immediate_import_arguments_inline() {
    let atoms = AtomTable::with_bootstrap();
    let local_node = Atom::known("nonode@nohost");
    let mut builder = ImportArgBuilder::new(2, &atoms, None, None, &local_node, 0);
    builder.push_encode(&1_i64).expect("push first immediate");
    assert_eq!(
        builder.push_encode(&MismatchedRecord),
        Err(dreamvm_nif::CoreEncodeError::SystemLimit)
    );
    builder.push_encode(&2_i64).expect("push second immediate");
    let pack = builder.finish_encode().expect("finish pack");
    assert_eq!(pack.len(), 2);
    assert!(
        pack.inline_immediates().is_some(),
        "a refused record must not spill the immediate arguments"
    );
}
