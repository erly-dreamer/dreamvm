#![forbid(unsafe_code)]

//! Typed decode and inspect boundaries: corrupt term storage and key collisions come back
//! as typed errors, an unavailable resource table is not "closed", and diagnostic
//! rendering keeps the VM's own node identity.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_OK, AtomTable, NodeIdentityTable, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use dreamvm_nif::{
    CoreDecodeError, HeapMutSink, NifResource, TermSink, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab, render_inspect_to_detached_slab,
};
use dreamvm_resources::core_resource::CoreResource;
use erly_symbols::{Atom, Pid as ErlyPid};

fn decode<T: for<'a> dreamvm_nif::BeamDecode<'a>>(
    owner: &RegionOwner,
    root: RawWord,
) -> Result<T, CoreDecodeError> {
    let atoms = AtomTable::with_bootstrap();
    owner
        .with_turn_read(root, |read, bw| {
            let scratch = TurnByteScratch::new();
            TurnDecoder::new(read, &atoms, &scratch).decode(bw)
        })
        .expect("turn read")
}

/// A region holding `{ok, <missing>}`: the header says two elements, one word follows it.
fn truncated_tuple() -> (RegionOwner, RawWord) {
    let mut owner = RegionOwner::with_capacity(8, 0);
    owner.young[0] = RawWord::tuple_header(2);
    owner.young[1] = RawWord::atom(ATOM_OK);
    owner.young_top = 2;
    (owner, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0))
}

#[test]
fn tuple_decoders_refuse_a_header_whose_elements_are_not_all_present() {
    let (owner, root) = truncated_tuple();
    let truncated = CoreDecodeError::WrongType {
        expected: "tuple element",
        actual: "truncated tuple",
    };
    assert_eq!(
        decode::<Result<(), u64>>(&owner, root),
        Err(truncated.clone())
    );
    assert_eq!(decode::<(Atom, u64)>(&owner, root), Err(truncated));
}

#[test]
fn map_decoders_refuse_unreadable_storage_and_colliding_decoded_keys() {
    let atoms = AtomTable::with_bootstrap();
    // A flat map whose key tuple and values are not in storage.
    let mut owner = RegionOwner::with_capacity(8, 0);
    owner.young[0] = RawWord::flatmap_header(2, 0);
    owner.young[1] = RawWord::NIL;
    owner.young_top = 2;
    let corrupt = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0);
    let unreadable = CoreDecodeError::WrongType {
        expected: "map",
        actual: "corrupt map storage",
    };
    assert_eq!(
        decode::<HashMap<u64, u64>>(&owner, corrupt),
        Err(unreadable.clone())
    );
    assert_eq!(
        decode::<BTreeMap<u64, u64>>(&owner, corrupt),
        Err(unreadable)
    );

    // `ok` and `{}` are two wire forms of the unit key.
    let mut region = RegionOwner::with_capacity(256, 8);
    let (colliding, distinct) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let ok = RawWord::atom(ATOM_OK);
            let one = RawWord::small(1);
            let colliding =
                sink.write_map_pairs(&[(ok, one), (RawWord::EMPTY_TUPLE, RawWord::small(2))])?;
            let distinct = sink.write_map_pairs(&[(ok, one)])?;
            Ok::<_, dreamvm_nif::CoreEncodeError>((colliding, distinct))
        })
        .unwrap()
        .0
        .expect("build maps");
    let collision = CoreDecodeError::WrongType {
        expected: "map keys distinct after decoding",
        actual: "map keys that decode equal",
    };
    assert_eq!(
        decode::<HashMap<(), u64>>(&region, colliding),
        Err(collision.clone())
    );
    assert_eq!(
        decode::<BTreeMap<(), u64>>(&region, colliding),
        Err(collision)
    );
    assert_eq!(
        decode::<HashMap<(), u64>>(&region, distinct),
        Ok(HashMap::from([((), 1)]))
    );
}

struct Payload;

impl NifResource for Payload {
    const RESOURCE_NAME: &'static str = "decode_boundaries_payload";

    fn live_count() -> &'static std::sync::atomic::AtomicUsize {
        static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        &LIVE
    }
}

#[test]
fn resource_decode_without_a_table_reports_the_missing_table_not_a_closed_resource() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let table = Arc::new(SharedColdResourceTable::new());
    let handle = CoreResource::new(Payload);
    let slab = encode_to_detached_slab(&handle, Arc::clone(&atoms), Some(Arc::clone(&table)))
        .expect("encode handle");
    let scratch = TurnByteScratch::new();
    let without_table = slab.with_turn_read(&[], |read, root| {
        TurnDecoder::new(read, &atoms, &scratch).decode::<CoreResource<Payload>>(root)
    });
    assert!(matches!(
        without_table,
        Err(CoreDecodeError::MissingResourceTable)
    ));
    let with_table = slab.with_turn_read(&[], |read, root| {
        TurnDecoder::new(read, &atoms, &scratch)
            .with_shared_cold_table(&table)
            .decode::<CoreResource<Payload>>(root)
    });
    assert!(with_table.is_ok(), "the same handle decodes with its table");
}

#[test]
fn inspect_renders_identities_under_the_vms_node_context() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let nodes = Arc::new(NodeIdentityTable::new());
    nodes.set_local("inspect_vm@host", 3);
    atoms.attach_node_table(Arc::clone(&nodes));
    let node = Atom::known("inspect_vm@host");
    let pid = ErlyPid::new(node.clone(), 7, 0, 3);
    let slab = render_inspect_to_detached_slab(&pid, Arc::clone(&atoms), None).expect("render");
    let scratch = TurnByteScratch::new();
    let back: ErlyPid = slab
        .with_turn_read(&[], |read, root| {
            TurnDecoder::new(read, &atoms, &scratch)
                .with_node_table(&nodes)
                .with_local_node(&node, 3)
                .decode(root)
        })
        .expect("decode inspected pid");
    assert_eq!(back, pid);
}
