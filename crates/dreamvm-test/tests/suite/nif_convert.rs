//! NIF-2 dogfood: round-trip `dreamvm-nif`'s `Decode`/`Encode` through a
//! real minimal VM and a committed `.beam` fixture (ADR 0008, ADR 0025). No
//! hand-built expected terms where a VM-built one proves more: `make_point/2`
//! constructs the map in Erlang, so decoding it exercises the derive against a
//! genuine VM-constructed term (its atoms tabled by the loader, not by Rust).
//!
//! A native-crate author can read this as the worked conversion example.

use std::time::Duration;

use dreamvm_nif::{Decode, Encode};
use dreamvm_test::{LiveVm, OwnedTerm, Vm};
use std::collections::HashMap;

use dreamvm_test::Atom;

#[derive(Clone, Debug, PartialEq, Decode, Encode)]
struct Point {
    x: i64,
    y: i64,
}

/// The SAME protocol as `Point`, evolved: a native author added an optional
/// `label` field. The field-addition mechanism (an `Option<T>` map field
/// decodes an absent key as `None`) means this reads the OLD `make_point/2`
/// map -- which has no `label` -- unchanged. That is the customer-facing
/// non-breaking-evolution story, proven against a genuine VM-built map.
#[derive(Clone, Debug, PartialEq, Decode, Encode)]
struct PointV2 {
    x: i64,
    y: i64,
    label: Option<String>,
}

fn loaded_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes(
        "nif_convert_fixture",
    ))
    .expect("nif_convert_fixture.beam must load");
    vm
}

/// Encode a Rust value with `Encode`, pass it through `echo/1`, decode the
/// result with `Decode` -- the full boundary both ways over real bytecode.
#[test]
fn scalar_and_binary_round_trip_through_echo() {
    let vm = loaded_vm();

    let result = vm
        .call(
            "nif_convert_fixture",
            "echo",
            &[OwnedTerm::portable_small(1_234_567_890).unwrap()],
        )
        .expect("echo/1");
    let n: i64 = vm.decode(&result).expect("decode i64");
    assert_eq!(n, 1_234_567_890);

    let binary = OwnedTerm::encode(&"hello nif".to_owned()).expect("encode a binary");
    let got = vm
        .call("nif_convert_fixture", "echo", &[binary])
        .expect("echo/1");
    assert_eq!(
        vm.decode::<String>(&got).expect("decode string"),
        "hello nif"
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
            &[
                OwnedTerm::portable_small(3).unwrap(),
                OwnedTerm::portable_small(4).unwrap(),
            ],
        )
        .expect("make_point/2");
    let fields: HashMap<Atom, i64> = vm.decode(&map).expect("Erlang built a map");
    assert_eq!(fields.len(), 2, "the map has exactly the x and y keys");

    let point: Point = vm.decode(&map).expect("derive decodes the VM map");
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
            &[
                OwnedTerm::portable_small(3).unwrap(),
                OwnedTerm::portable_small(4).unwrap(),
            ],
        )
        .expect("make_point/2");

    let point: PointV2 = vm.decode(&map).expect("derive tolerates the absent field");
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
/// whose `sum_point/1` map pattern requires the `x` and `y` keys (`:=`) and
/// adds them. This checks required-key consumption from the Erlang side of
/// the boundary; extra keys in the map stay invisible to this consumer.
#[test]
fn derived_encode_is_consumed_by_erlang() {
    let vm = LiveVm::start(loaded_vm()).expect("start selected runtime");
    let sum: i64 = vm
        .node()
        .eval_blocking(
            "nif_convert_fixture",
            "sum_point",
            &[Point { x: 20, y: 22 }],
            Duration::from_secs(2),
        )
        .expect("sum_point/1 must accept the derived map");
    assert_eq!(sum, 42);
}

/// Decode a VM-built Erlang list of `{Integer, Binary}` tuples directly into
/// an owned `Vec<(i64, String)>`. Erlang bytecode constructs both the cons
/// cells and binaries, so this covers the actual VM boundary rather than a
/// Rust-constructed term.
#[test]
fn container_codec_decodes_a_vm_built_list_of_tuples() {
    let vm = loaded_vm();

    let list = vm
        .call("nif_convert_fixture", "pairs", &[])
        .expect("pairs/0");

    let pairs: Vec<(i64, String)> = vm.decode(&list).expect("decode Vec<(i64, String)>");
    assert_eq!(
        pairs,
        vec![
            (1, "one".to_string()),
            (2, "two".to_string()),
            (3, "three".to_string()),
        ]
    );
}
