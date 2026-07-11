//! NIF-2 dogfood: round-trip `dreamvm-nif`'s `Decode`/`Encode` through a
//! REAL headless VM and a committed `.beam` fixture (ADR 0008, ADR 0025). No
//! hand-built expected terms where a VM-built one proves more: `make_point/2`
//! constructs the map in Erlang, so decoding it exercises the derive against a
//! genuine VM-constructed term (its atoms tabled by the loader, not by Rust).
//!
//! A native-crate author can read this as the worked conversion example.

use dreamvm_nif::{Decode, DecodeRef, Encode, EncodeExt, TermRef};
use dreamvm_test::{Term, Vm};

#[derive(Debug, PartialEq, Decode, Encode)]
struct Point {
    x: i64,
    y: i64,
}

/// The SAME protocol as `Point`, evolved: a native author added an optional
/// `label` field. The field-addition mechanism (an `Option<T>` map field
/// decodes an absent key as `None`) means this reads the OLD `make_point/2`
/// map -- which has no `label` -- unchanged. That is the customer-facing
/// non-breaking-evolution story, proven against a genuine VM-built map.
#[derive(Debug, PartialEq, Decode, Encode)]
struct PointV2 {
    x: i64,
    y: i64,
    label: Option<String>,
}

fn loaded_vm() -> Vm {
    let mut vm = Vm::headless();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("nif_convert_fixture"))
        .expect("nif_convert_fixture.beam must load");
    vm
}

/// Encode a Rust value with `Encode`, pass it through `echo/1`, decode the
/// result with `Decode` -- the full boundary both ways over real bytecode.
#[test]
fn scalar_and_binary_round_trip_through_echo() {
    let vm = loaded_vm();

    let n = i64::decode(TermRef::new(
        &vm.call("nif_convert_fixture", "echo", &[1_234_567_890i64.to_term()])
            .expect("echo/1"),
    ))
    .expect("decode i64");
    assert_eq!(n, 1_234_567_890);

    let got = vm
        .call(
            "nif_convert_fixture",
            "echo",
            &["hello nif".to_owned().to_term()],
        )
        .expect("echo/1");
    // The VM handed back its own binary; decode it zero-copy as &str.
    assert_eq!(
        <&str>::decode_ref(TermRef::new(&got)).expect("decode &str"),
        "hello nif"
    );
    assert_eq!(
        <&[u8]>::decode_ref(TermRef::new(&got)).expect("decode &[u8]"),
        b"hello nif"
    );
}

/// Decode a map the Erlang side built (`make_point/2`) with the derived
/// `Decode` -- proves the derive's map-key atom matching works against real
/// VM-tabled atoms, not just Rust-constructed ones.
#[test]
fn derived_decode_reads_a_vm_constructed_map() {
    let vm = loaded_vm();

    let map = vm
        .call(
            "nif_convert_fixture",
            "make_point",
            &[3i64.to_term(), 4i64.to_term()],
        )
        .expect("make_point/2");
    assert!(map.is_map(), "Erlang built a map");

    let point = Point::decode(TermRef::new(&map)).expect("derive decodes the VM map");
    assert_eq!(point, Point { x: 3, y: 4 });
}

/// Field addition is non-breaking: `PointV2` adds an optional `label`, yet it
/// decodes the OLD `make_point/2` map (no `label`) as `label: None` -- against a
/// real VM-tabled map, not a Rust-built one.
#[test]
fn added_option_field_tolerates_the_older_vm_map() {
    let vm = loaded_vm();

    let map = vm
        .call(
            "nif_convert_fixture",
            "make_point",
            &[3i64.to_term(), 4i64.to_term()],
        )
        .expect("make_point/2");

    let point = PointV2::decode(TermRef::new(&map)).expect("derive tolerates the absent field");
    assert_eq!(
        point,
        PointV2 {
            x: 3,
            y: 4,
            label: None,
        }
    );
}

/// Encode a Rust struct with the derived `Encode` and hand it to Erlang,
/// which pattern-matches the map (`sum_point/1`) -- proves the encoded map
/// SHAPE is what Erlang expects, closing the round trip from the other side.
#[test]
fn derived_encode_is_consumed_by_erlang() {
    let vm = loaded_vm();

    let arg = Point { x: 20, y: 22 }.to_term();
    let sum = vm
        .call("nif_convert_fixture", "sum_point", &[arg])
        .expect("sum_point/1 must accept the derived map");
    assert_eq!(sum, Term::from(42i64));
}

/// The container codec (v0.8 B2) against a REAL VM: `pairs/0` returns an
/// Erlang list of `{Int, Binary}` tuples, decoded in one shot as owned
/// `Vec<(i64, String)>` -- the demo-blocking "return a list of tuples" shape,
/// proven against a genuine VM-built proper list (its cons spine and binaries
/// constructed by bytecode, not by Rust).
#[test]
fn container_codec_decodes_a_vm_built_list_of_tuples() {
    let vm = loaded_vm();

    let list = vm
        .call("nif_convert_fixture", "pairs", &[])
        .expect("pairs/0");

    let pairs: Vec<(i64, String)> =
        Vec::<(i64, String)>::decode(TermRef::new(&list)).expect("decode Vec<(i64, String)>");
    assert_eq!(
        pairs,
        vec![
            (1, "one".to_string()),
            (2, "two".to_string()),
            (3, "three".to_string()),
        ]
    );
}
