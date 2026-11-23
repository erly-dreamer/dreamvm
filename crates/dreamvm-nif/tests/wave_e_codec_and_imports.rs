//! Direct `erly_etf::Term` codec, `CachedAtomKey`, and `ImportArgPack` tests.

#![forbid(unsafe_code)]

use std::sync::Arc;

use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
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
    static KEY: CachedAtomKey = CachedAtomKey::new("wave_e_cached_atom_probe");
    let atoms_a = AtomTable::with_bootstrap();
    let atoms_b = AtomTable::with_bootstrap();
    // Seed an extra atom in `atoms_b` so the interned IDs differ between tables.
    let _ = atoms_b.intern("padding_before_probe");

    assert_eq!(KEY.lookup_existing(&atoms_a, 0), None);
    let id_a = KEY.intern(&atoms_a, 0).expect("intern in A");
    assert_eq!(KEY.intern(&atoms_a, 0).expect("cached hit in A"), id_a);
    assert_eq!(KEY.lookup_existing(&atoms_a, 0), Some(id_a));

    assert_eq!(KEY.lookup_existing(&atoms_b, 0), None);
    let id_b = KEY.intern(&atoms_b, 0).expect("intern in B");
    assert_ne!(id_a, id_b);
    assert_eq!(KEY.intern(&atoms_b, 0).expect("cached hit in B"), id_b);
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
    // Maps reorder keys into canonical BEAM order on heap; compare via OwnedTerm `=:=`
    // and verify exact non-map structural equality.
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
    assert!(
        imm_pack.inline_immediates().is_some(),
        "<= 8 immediate args must require zero slab allocations"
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
}
