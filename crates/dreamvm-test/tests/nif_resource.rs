//! NIF-3 dogfood: a `Resource<T>` term survives a real `.beam` round trip and
//! decodes back typed, and `dreamvm:resource_info` dispatches from Erlang -- both
//! through a headless VM against `nif_resource_fixture.beam` (ADR 0008, 0025).
//!
//! This is the Term / VM leg of NIF-3; the lifecycle mechanics (owner-down,
//! poison, drop-catch, counting) are constructed-input tested in
//! `dreamvm-resources/tests/nif_resource_lifecycle.rs`.

use dreamvm_nif::{FromTerm, IntoTerm, Resource, resource, resource_info_all};
use dreamvm_test::{Term, Vm};

/// A first-party NIF resource, declared with the `#[resource]` attribute (which
/// generates the `NifResource` counting impl + the `dreamvm:resource_info`
/// registration -- dogfooding the macro).
#[resource(name = "test_ticket")]
struct Ticket {
    seat: i64,
}

fn loaded_vm() -> Vm {
    let mut vm = Vm::headless();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("nif_resource_fixture"))
        .expect("nif_resource_fixture.beam must load");
    vm
}

/// Build a `Resource<Ticket>`, encode it to a term, pass it through the VM's
/// `echo/1`, and decode the returned term back to a typed `Resource<Ticket>` --
/// the handle survives real bytecode and the typed downcast recovers `T`.
#[test]
fn resource_term_round_trips_through_bytecode_and_decodes_typed() {
    let vm = loaded_vm();

    let ticket = Resource::new_nif(Ticket { seat: 42 });
    let term = ticket.clone().into_term();
    assert!(term.is_resource(), "encoded to a resource term");

    let echoed = vm
        .call("nif_resource_fixture", "echo", &[term])
        .expect("echo/1");
    assert!(
        echoed.is_resource(),
        "the VM handed the resource back opaque"
    );

    let decoded = Resource::<Ticket>::from_term(&echoed).expect("typed decode");
    let seat = decoded.with_value(|t| t.seat).expect("resource live");
    assert_eq!(
        seat, 42,
        "recovered the concrete state across the round trip"
    );
}

/// Decoding a resource term to the wrong `T` is a clean `badarg`-class decode
/// failure (`TermError`), never a wrong-typed handle.
#[test]
fn wrong_typed_decode_of_resource_term_fails() {
    #[resource(name = "other_ticket")]
    struct Other;

    let vm = loaded_vm();
    let res = Resource::new_nif(Ticket { seat: 1 });
    let echoed = vm
        .call("nif_resource_fixture", "echo", &[res.into_term()])
        .expect("echo/1");

    assert!(
        Resource::<Other>::from_term(&echoed).is_err(),
        "a Ticket resource term must not decode as an Other resource"
    );
}

/// `dreamvm:resource_info/0`, called from inside loaded bytecode, returns a map
/// keyed by resource-type name -- proving the native `dreamvm:*` BIF dispatch
/// route resolves and the live count reflects a resource created in this
/// process.
#[test]
fn dream_resource_info_dispatches_and_reflects_live_count() {
    let vm = loaded_vm();

    // Hold a live Ticket so its count is >= 1 while we query.
    let _held = Resource::new_nif(Ticket { seat: 7 });

    let info = vm
        .call("nif_resource_fixture", "resource_info", &[])
        .expect("dreamvm:resource_info/0 dispatches");
    assert!(info.is_map(), "resource_info/0 returns a map, got {info:?}");

    // The Rust-side reader agrees the type is registered with a live instance;
    // the map from Erlang carries the same registry.
    let counts = resource_info_all();
    let ticket = counts
        .iter()
        .find(|(name, _)| *name == "test_ticket")
        .expect("test_ticket is a registered resource type");
    assert!(
        ticket.1 >= 1,
        "the held Ticket shows a live count, got {}",
        ticket.1
    );
}

/// `dreamvm:resource_info/1` with a known type name returns its integer count;
/// an unknown atom returns `undefined`; a non-atom argument is `badarg`.
#[test]
fn dream_resource_info_by_name() {
    let vm = loaded_vm();
    let _held = Resource::new_nif(Ticket { seat: 9 });

    let name = Term::atom(erly_symbols::Atom::known("test_ticket"));
    let count = vm
        .call("nif_resource_fixture", "resource_info", &[name])
        .expect("resource_info/1 for a known type");
    let n = i64::from_term(&count).expect("count is an integer");
    assert!(n >= 1, "known type has a live count, got {n}");

    let unknown = Term::atom(erly_symbols::Atom::known("definitely_not_a_resource"));
    let undef = vm
        .call("nif_resource_fixture", "resource_info", &[unknown])
        .expect("resource_info/1 for an unknown type");
    assert_eq!(
        undef,
        Term::atom(erly_symbols::Atom::known("undefined")),
        "an unknown type name answers `undefined`"
    );

    // A non-atom argument is a caller type error.
    assert!(
        vm.call(
            "nif_resource_fixture",
            "resource_info",
            &[123i64.into_term()]
        )
        .is_err(),
        "a non-atom argument to resource_info/1 is badarg"
    );
}
