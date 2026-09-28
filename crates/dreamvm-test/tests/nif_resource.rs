//! NIF-3 dogfood: a `Resource<T>` term survives a real `.beam` round trip and
//! decodes back typed, and `dreamvm:resource_info` dispatches from Erlang -- both
//! through a minimal VM against `nif_resource_fixture.beam` (ADR 0008, 0025).
//!
//! This is the Term / VM leg of NIF-3; the lifecycle mechanics (owner-down,
//! poison, drop-catch, counting) are constructed-input tested in
//! `dreamvm-resources/tests/nif_resource_lifecycle.rs`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::{Decode, EncodeExt, TermRef};
use dreamvm_nif::{Resource, resource, resource_info_all};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_test::LiveVm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test::Term;
use dreamvm_test::{OwnedTerm, Vm};
#[cfg(feature = "term-heap-kernel-migration")]
use std::time::Duration;

/// A first-party NIF resource, declared with the `#[resource]` attribute (which
/// generates the `NifResource` counting impl + the `dreamvm:resource_info`
/// registration -- dogfooding the macro).
#[resource(name = "test_ticket")]
struct Ticket {
    seat: i64,
}

/// A distinct counter used only by the multi-VM scope proof below.
#[resource(name = "multi_vm_resource_probe")]
struct MultiVmResourceProbeA;

/// A separately registered Rust type sharing the same observability label.
#[resource(name = "multi_vm_resource_probe")]
struct MultiVmResourceProbeB;

fn loaded_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("nif_resource_fixture"))
        .expect("nif_resource_fixture.beam must load");
    vm
}

#[cfg(feature = "term-heap-kernel-migration")]
fn loaded_live_vm() -> LiveVm {
    LiveVm::start(loaded_vm()).expect("resource fixture activates in the selected runtime")
}

/// Build a `Resource<Ticket>`, encode it to a term, pass it through the VM's
/// `echo/1`, and decode the returned term back to a typed `Resource<Ticket>` --
/// the handle survives real bytecode and the typed downcast recovers `T`.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn resource_term_round_trips_through_bytecode_and_decodes_typed() {
    let vm = loaded_vm();

    let ticket = Resource::new(Ticket { seat: 42 });
    let term = ticket.clone().to_term();
    assert!(term.is_resource(), "encoded to a resource term");

    let echoed = vm
        .call("nif_resource_fixture", "echo", &[term])
        .expect("echo/1");
    assert!(
        echoed.is_resource(),
        "the VM handed the resource back opaque"
    );

    let decoded = Resource::<Ticket>::decode(TermRef::new(&echoed)).expect("typed decode");
    let seat = decoded.with_value(|t| t.seat).expect("resource live");
    assert_eq!(
        seat, 42,
        "recovered the concrete state across the round trip"
    );
}

/// Decoding a resource term to the wrong `T` is a clean `badarg`-class decode
/// failure (`ConvError`), never a wrong-typed handle.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn wrong_typed_decode_of_resource_term_fails() {
    #[resource(name = "other_ticket")]
    struct Other;

    let vm = loaded_vm();
    let res = Resource::new(Ticket { seat: 1 });
    let echoed = vm
        .call("nif_resource_fixture", "echo", &[res.to_term()])
        .expect("echo/1");

    assert!(
        Resource::<Other>::decode(TermRef::new(&echoed)).is_err(),
        "a Ticket resource term must not decode as an Other resource"
    );
}

/// Selected typed sources and results preserve the same exact resource
/// allocation through the committed bytecode fixture.
#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_resource_round_trips_through_bytecode_and_decodes_typed() {
    let vm = loaded_live_vm();
    let ticket = Resource::new(Ticket { seat: 42 });
    let echoed: Resource<Ticket> = vm
        .node()
        .eval_blocking(
            "nif_resource_fixture",
            "echo",
            &[ticket.clone()],
            Duration::from_secs(2),
        )
        .expect("echo/1 preserves the selected resource owner");
    assert_eq!(echoed.with_value(|value| value.seat).unwrap(), 42);
    assert!(echoed.as_resource_ref().ptr_eq(&ticket.as_resource_ref()));
}

/// A different resource type cannot decode the exact returned allocation.
#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_wrong_typed_decode_of_resource_term_fails() {
    #[resource(name = "other_ticket")]
    struct Other;

    let vm = loaded_live_vm();
    let ticket = Resource::new(Ticket { seat: 1 });
    let result = vm.node().eval_blocking::<Resource<Other>, _>(
        "nif_resource_fixture",
        "echo",
        &[ticket],
        Duration::from_secs(2),
    );
    assert!(result.is_err(), "a Ticket must not decode as Other");
}

/// `dreamvm:resource_info/0`, called from inside loaded bytecode, returns a map
/// keyed by resource-type name -- proving the native `dreamvm:*` BIF dispatch
/// route resolves and the live count reflects a resource created in this
/// process.
#[test]
fn dream_resource_info_dispatches_and_reflects_live_count() {
    let vm = loaded_vm();

    // Hold a live Ticket so its count is >= 1 while we query.
    let _held = Resource::new(Ticket { seat: 7 });

    let info = vm
        .call("nif_resource_fixture", "resource_info", &[])
        .expect("dreamvm:resource_info/0 dispatches");
    assert!(
        matches!(
            dreamvm_etf::owned_to_etf(info).unwrap(),
            erly_etf::Term::Map(_)
        ),
        "resource_info/0 returns a map"
    );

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
    let _held = Resource::new(Ticket { seat: 9 });

    let name = OwnedTerm::portable_atom(erly_symbols::Atom::known("test_ticket"));
    let count = vm
        .call("nif_resource_fixture", "resource_info", &[name])
        .expect("resource_info/1 for a known type");
    let n: i64 = vm.decode(&count).expect("count is an integer");
    assert!(n >= 1, "known type has a live count, got {n}");

    let unknown = OwnedTerm::portable_atom(erly_symbols::Atom::known("definitely_not_a_resource"));
    let undef = vm
        .call("nif_resource_fixture", "resource_info", &[unknown])
        .expect("resource_info/1 for an unknown type");
    assert_eq!(
        undef.as_portable_atom().map(|atom| atom.as_str()),
        Some("undefined")
    );

    // A non-atom argument is a caller type error.
    assert!(
        vm.call(
            "nif_resource_fixture",
            "resource_info",
            &[OwnedTerm::portable_small(123).unwrap()]
        )
        .is_err(),
        "a non-atom argument to resource_info/1 is badarg"
    );
}

/// Resource allocation counts belong to the host process, while owner
/// cleanup belongs to an individual VM. Two live VMs therefore report the
/// same allocations, and independently registered types sharing a diagnostic
/// label contribute to one count.
#[test]
fn resource_info_is_host_process_wide_across_vms() {
    let first = loaded_vm();
    let second = loaded_vm();
    let name = OwnedTerm::portable_atom(erly_symbols::Atom::known("multi_vm_resource_probe"));
    let read = |vm: &Vm| {
        let count = vm
            .call(
                "nif_resource_fixture",
                "resource_info",
                std::slice::from_ref(&name),
            )
            .expect("resource_info/1");
        vm.decode::<i64>(&count).expect("count is an integer")
    };

    assert_eq!(read(&first), 0);
    assert_eq!(read(&second), 0);

    let first_held = Resource::new(MultiVmResourceProbeA);
    let second_held = Resource::new(MultiVmResourceProbeB);
    assert_eq!(read(&first), 2);
    assert_eq!(read(&second), 2);

    drop(first_held);
    assert_eq!(read(&first), 1);
    assert_eq!(read(&second), 1);

    drop(second_held);
    assert_eq!(read(&first), 0);
    assert_eq!(read(&second), 0);
}
