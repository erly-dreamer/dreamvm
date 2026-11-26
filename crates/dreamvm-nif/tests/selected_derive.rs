//! External-crate coverage for the `#[derive(Encode, Decode)]` boundary.

#![cfg(feature = "derive")]

use std::sync::Arc;

use dreamvm_core_word::AtomTable;
use dreamvm_nif::{Atom, Decode, Encode, TurnByteScratch, TurnDecoder, encode_to_detached_slab};

#[test]
fn selected_derives_choose_the_dependency_owned_backend() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui-selected/selected_nested.rs");
    cases.pass("tests/ui-selected/selected_named_variant.rs");
    cases.pass("tests/ui-selected/term_inferred_wire_name_legal.rs");
    cases.compile_fail("tests/ui-selected/term_untagged_removed.rs");
    cases.compile_fail("tests/ui-selected/term_wire_name_too_long.rs");
    cases.compile_fail("tests/ui-selected/term_inferred_wire_name_too_long.rs");
    cases.compile_fail("tests/ui-selected/inspect_container_attr_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_unnamed_field_rename_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_variant_redact_removed.rs");
}

#[derive(Debug, PartialEq, Encode, Decode)]
enum NamedProtocol<T> {
    #[term(rename = "data")]
    Data {
        #[term(rename = "payload")]
        value: T,
        optional: Option<u64>,
        #[term(default)]
        count: u64,
    },
    Other {
        enabled: bool,
    },
}

#[derive(Encode)]
struct NamedWirePayload {
    payload: u64,
    ignored: bool,
}

#[derive(Encode)]
struct NestedUnknownFields {
    a_ignored: Vec<Vec<u64>>,
    z_answer: u64,
}

#[derive(Debug, PartialEq, Decode)]
struct KnownAnswer {
    z_answer: u64,
}

fn roundtrip_decode<In: Encode, Out: for<'a> Decode<'a>>(payload: &In) -> Out {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let slab = encode_to_detached_slab(payload, Arc::clone(&atoms), None)
        .expect("encode to detached slab");
    let scratch = TurnByteScratch::new();
    slab.with_turn_read(&[], |read, root| {
        TurnDecoder::new(read, &atoms, &scratch).decode(root)
    })
    .expect("decode from detached slab")
}

#[test]
fn selected_derive_skips_nested_unknown_map_values_before_the_next_field() {
    let small: KnownAnswer = roundtrip_decode(&NestedUnknownFields {
        a_ignored: vec![vec![1, 2]],
        z_answer: 73,
    });
    let large: KnownAnswer = roundtrip_decode(&NestedUnknownFields {
        a_ignored: (0..2_048)
            .map(|value| vec![value, value + 1, value + 2])
            .collect(),
        z_answer: 73,
    });

    assert_eq!(small, KnownAnswer { z_answer: 73 });
    assert_eq!(large, small);
}

#[test]
fn selected_named_enum_maps_retain_bounded_field_semantics() {
    let value: NamedProtocol<u64> = roundtrip_decode(&(
        Atom::known("data"),
        NamedWirePayload {
            payload: 42,
            ignored: true,
        },
    ));
    assert_eq!(
        value,
        NamedProtocol::Data {
            value: 42,
            optional: None,
            count: 0,
        }
    );
}

#[derive(Debug, PartialEq, Encode, Decode)]
enum Command {
    Configure { retries: u64, note: Option<Atom> },
}

#[test]
fn named_variant_omits_a_none_field_and_round_trips() {
    let original = Command::Configure {
        retries: 3,
        note: None,
    };
    let value: Command = roundtrip_decode(&original);
    assert_eq!(value, original);
}
