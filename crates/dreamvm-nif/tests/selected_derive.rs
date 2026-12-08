//! External-crate coverage for the `#[derive(Encode, Decode)]` boundary.

#![cfg(feature = "derive")]

use std::sync::Arc;

use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_nif::{
    Atom, Decode, Encode, Inspect, Pid, Ref, TurnByteScratch, TurnDecoder, encode_to_detached_slab,
    render_inspect_to_detached_slab,
};

#[test]
fn selected_derives_choose_the_dependency_owned_backend() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui-selected/selected_nested.rs");
    cases.pass("tests/ui-selected/selected_named_variant.rs");
    cases.pass("tests/ui-selected/term_inferred_wire_name_legal.rs");
    cases.compile_fail("tests/ui-selected/term_untagged_removed.rs");
    cases.compile_fail("tests/ui-selected/term_tag_on_positional_field_removed.rs");
    cases.compile_fail("tests/ui-selected/term_tuple_on_unit_variant_removed.rs");
    cases.compile_fail("tests/ui-selected/term_wire_name_too_long.rs");
    cases.compile_fail("tests/ui-selected/term_elixir_struct_invalid.rs");
    cases.compile_fail("tests/ui-selected/term_inferred_wire_name_too_long.rs");
    cases.compile_fail("tests/ui-selected/inspect_container_attr_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_unnamed_field_rename_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_variant_skip_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_variant_skip_redact_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_field_skip_redact_removed.rs");
    cases.compile_fail("tests/ui-selected/inspect_named_variant_duplicate_key.rs");
    cases.compile_fail("tests/ui-selected/inspect_unit_variant_redact_rename.rs");
    cases.compile_fail("tests/ui-selected/inspect_redacted_tuple_variant_field_rename.rs");
    cases.compile_fail("tests/ui-selected/inspect_redacted_named_variant_duplicate_key.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_field.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_tuple_struct.rs");
    cases.compile_fail("tests/ui-selected/term_keys_invalid_value.rs");
    cases.compile_fail("tests/ui-selected/term_keys_no_map_variants.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_tagged_struct.rs");
    cases.compile_fail("tests/ui-selected/term_keys_all_tuple_named_variants.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_unit_variant.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_tuple_variant.rs");
    cases.compile_fail("tests/ui-selected/term_keys_on_tuple_named_variant.rs");
    cases.compile_fail("tests/ui-selected/inspect_duplicate_visible_tag.rs");
    cases.compile_fail("tests/ui-selected/inspect_duplicate_redacted_tag.rs");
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

#[allow(dead_code)]
struct NonInspectSecret(&'static str);

#[allow(dead_code)]
#[derive(Inspect)]
enum InspectSecretEvent<T> {
    #[inspect(redact)]
    HiddenFlag,
    #[inspect(redact)]
    Xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx,
    #[inspect(redact)]
    SecretToken(T, u64),
    #[inspect(redact, rename = "auth_token")]
    RenamedTuple(NonInspectSecret),
    #[inspect(redact)]
    Credentials {
        user: String,
        secret: NonInspectSecret,
    },
    #[inspect(redact, rename = "vault")]
    RenamedCredentials { secret: T },
    PublicNamed {
        #[inspect(skip)]
        alias: NonInspectSecret,
        #[inspect(rename = "alias")]
        value: u64,
    },
}

fn inspect_decode<In: Inspect, Out: for<'a> Decode<'a>>(value: &In) -> Out {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let slab = render_inspect_to_detached_slab(value, Arc::clone(&atoms), None)
        .expect("render inspect to detached slab");
    let scratch = TurnByteScratch::new();
    slab.with_turn_read(&[], |read, root| {
        TurnDecoder::new(read, &atoms, &scratch).decode(root)
    })
    .expect("decode inspected detached slab")
}

#[test]
fn inspect_enum_variant_redact_hides_unit_tuple_and_named_payloads() {
    let redacted = Atom::known("$redacted");

    let unit_val: Atom = inspect_decode(&InspectSecretEvent::<NonInspectSecret>::HiddenFlag);
    assert_eq!(unit_val, redacted);

    let long_unit_val: Atom = inspect_decode(
        &InspectSecretEvent::<NonInspectSecret>::Xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx,
    );
    assert_eq!(long_unit_val, redacted);

    let tuple_val: (Atom, Atom) = inspect_decode(&InspectSecretEvent::SecretToken(
        NonInspectSecret("never-read"),
        99,
    ));
    assert_eq!(tuple_val, (Atom::known("secret_token"), redacted.clone()));

    let renamed_tuple: (Atom, Atom) = inspect_decode(
        &InspectSecretEvent::<NonInspectSecret>::RenamedTuple(NonInspectSecret("never-read")),
    );
    assert_eq!(renamed_tuple, (Atom::known("auth_token"), redacted.clone()));

    let named_val: (Atom, Atom) =
        inspect_decode(&InspectSecretEvent::<NonInspectSecret>::Credentials {
            user: "alice".to_owned(),
            secret: NonInspectSecret("never-read"),
        });
    assert_eq!(named_val, (Atom::known("credentials"), redacted.clone()));

    let renamed_named: (Atom, Atom) = inspect_decode(&InspectSecretEvent::RenamedCredentials {
        secret: NonInspectSecret("never-read"),
    });
    assert_eq!(renamed_named, (Atom::known("vault"), redacted));

    let public_val: (Atom, std::collections::BTreeMap<Atom, u64>) =
        inspect_decode(&InspectSecretEvent::<NonInspectSecret>::PublicNamed {
            alias: NonInspectSecret("skipped"),
            value: 42,
        });
    assert_eq!(public_val.0, Atom::known("public_named"));
    assert_eq!(public_val.1.get(&Atom::known("alias")), Some(&42));
    assert_eq!(public_val.1.len(), 1);
}

#[derive(Debug, PartialEq, Inspect, Decode)]
struct InspectedNodeState {
    owner: Pid,
    peer: Pid,
    token: Ref,
}

#[test]
fn inspect_detached_slab_preserves_attached_node_identity() {
    let nodes = Arc::new(NodeIdentityTable::new());
    nodes.set_local("app@127.0.0.1", 3);

    let atoms = AtomTable::with_bootstrap();
    atoms.attach_node_table(Arc::clone(&nodes));
    let atoms = Arc::new(atoms);

    let local_node = Atom::known("app@127.0.0.1");
    let state = InspectedNodeState {
        owner: Pid::new(local_node.clone(), 42, 0, 3),
        peer: Pid::new(Atom::known("peer@127.0.0.1"), 99, 1, 7),
        token: Ref::new(local_node.clone(), 3, &[11, 22, 33]).expect("valid local ref"),
    };

    let slab = render_inspect_to_detached_slab(&state, Arc::clone(&atoms), None)
        .expect("render inspect with attached node table");

    let scratch = TurnByteScratch::new();
    let decoded: InspectedNodeState = slab
        .with_turn_read(&[], |read, root| {
            TurnDecoder::new(read, &atoms, &scratch)
                .with_node_table(&nodes)
                .with_local_node(&local_node, 3)
                .decode(root)
        })
        .expect("decode inspected state with local node context");

    assert_eq!(decoded, state);
    assert_eq!(decoded.owner.node().as_str(), "app@127.0.0.1");
    assert_eq!(decoded.owner.creation(), 3);
    assert_eq!(decoded.token.node().as_str(), "app@127.0.0.1");
    assert_eq!(decoded.token.creation(), 3);
    assert_eq!(decoded.peer.node().as_str(), "peer@127.0.0.1");
    assert_eq!(decoded.peer.creation(), 7);
}
