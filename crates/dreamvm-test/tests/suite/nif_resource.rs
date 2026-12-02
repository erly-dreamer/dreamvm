//! NIF-3 dogfood: a `Resource<T>` term survives a real `.beam` round trip and
//! decodes back typed, and `dreamvm:resource_info` dispatches from Erlang -- both
//! through a minimal VM against `nif_resource_fixture.beam` (ADR 0008, 0025).
//!
//! This is the Term / VM leg of NIF-3; the lifecycle mechanics (owner-down,
//! poison, drop-catch, counting) are constructed-input tested in
//! `dreamvm-resources/tests/nif_resource_lifecycle.rs`.

use dreamvm_nif::{Resource, resource, resource_info_all};

use dreamvm_test::{LiveVm, OwnedTerm, SimCluster, SimVm, Vm};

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
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes(
        "nif_resource_fixture",
    ))
    .expect("nif_resource_fixture.beam must load");
    vm
}

fn loaded_live_vm() -> LiveVm {
    LiveVm::start(loaded_vm()).expect("resource fixture activates in the selected runtime")
}

/// Selected typed sources and results preserve the same exact resource
/// allocation through the committed bytecode fixture.
#[test]

fn selected_resource_round_trips_through_bytecode_and_decodes_typed() {
    let vm = loaded_live_vm();
    let ticket = Resource::new(Ticket { seat: 42 });
    let echoed: Resource<Ticket> = vm
        .node()
        .eval_blocking(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&ticket),
            Duration::from_secs(2),
        )
        .expect("echo/1 preserves the selected resource owner");
    assert_eq!(echoed.with_value(|value| value.seat).unwrap(), 42);
    // Same allocation: a write through the echoed handle is visible through
    // the original one.
    echoed.with_value_mut(|value| value.seat = 43).unwrap();
    assert_eq!(ticket.with_value(|value| value.seat).unwrap(), 43);
}

/// A different resource type cannot decode the exact returned allocation.
#[test]

fn selected_wrong_typed_decode_of_resource_term_fails() {
    #[resource(name = "other_ticket")]
    struct Other;

    let vm = loaded_live_vm();
    let ticket = Resource::new(Ticket { seat: 1 });
    let result = vm.node().eval_blocking::<_, Resource<Other>>(
        "nif_resource_fixture",
        "echo",
        &[ticket],
        Duration::from_secs(2),
    );
    assert!(result.is_err(), "a Ticket must not decode as Other");
}

/// A label isolated to the dispatch smoke below, so sibling allocations of
/// other types in the same process cannot satisfy its counts.
#[resource(name = "resource_info_smoke_probe")]
struct ResourceInfoSmokeProbe;

/// `dreamvm_native:resource_info/0,1`, called from inside loaded bytecode,
/// dispatch through the native `dreamvm_native:*` BIF route and agree with the
/// Rust-side reader on the exact allocation transition of this test's own
/// label: 0 registered instances, 1 while the handle is held, and 0 after the
/// drop.
#[test]
fn dream_resource_info_dispatches_and_reflects_live_count() {
    let vm = loaded_vm();
    let label = erly_symbols::Atom::known("resource_info_smoke_probe");
    let live_key = erly_symbols::Atom::known("live");

    // `resource_info/1` from bytecode answers one label's exact stats map.
    let erlang_count = |vm: &Vm| {
        let name = OwnedTerm::portable_atom(label.clone());
        let stats = vm
            .call("nif_resource_fixture", "resource_info", &[name])
            .expect("resource_info/1 dispatches");
        let map: std::collections::HashMap<erly_symbols::Atom, i64> =
            vm.decode(&stats).expect("stats is a map");
        map.get(&live_key).copied().expect("live key present")
    };
    // The Rust reader reads the same host-process-wide registry.
    let rust_count = || {
        resource_info_all()
            .iter()
            .find(|(name, _)| *name == "resource_info_smoke_probe")
            .map(|(_, count)| *count)
            .expect("the smoke label is a registered resource type")
    };

    assert_eq!(erlang_count(&vm), 0, "the isolated label starts empty");
    assert_eq!(rust_count(), 0);

    let held = Resource::new(ResourceInfoSmokeProbe);
    assert_eq!(erlang_count(&vm), 1, "the held allocation is counted");
    assert_eq!(rust_count(), 1);

    // `resource_info/0` returns the full keyed map with the same exact count.
    let info = vm
        .call("nif_resource_fixture", "resource_info", &[])
        .expect("resource_info/0 dispatches");
    let by_name: std::collections::HashMap<
        erly_symbols::Atom,
        std::collections::HashMap<erly_symbols::Atom, i64>,
    > = vm
        .decode(&info)
        .expect("resource_info/0 returns a map of stats maps");
    assert_eq!(
        by_name.get(&label).and_then(|m| m.get(&live_key)).copied(),
        Some(1),
        "the Erlang-side map reports the held allocation exactly, got {by_name:?}"
    );

    drop(held);
    assert_eq!(erlang_count(&vm), 0, "the drop returns the label to empty");
    assert_eq!(rust_count(), 0);
}

/// `dreamvm_native:resource_info/1` with a known type name returns its stats
/// map; an unknown atom returns `undefined`; a non-atom argument is `badarg`.
#[test]
fn dream_resource_info_by_name() {
    let vm = loaded_vm();
    let _held = Resource::new(Ticket { seat: 9 });
    let live_key = erly_symbols::Atom::known("live");

    let name = OwnedTerm::portable_atom(erly_symbols::Atom::known("test_ticket"));
    let stats = vm
        .call("nif_resource_fixture", "resource_info", &[name])
        .expect("resource_info/1 for a known type");
    let map: std::collections::HashMap<erly_symbols::Atom, i64> =
        vm.decode(&stats).expect("stats is a map");
    let n = map.get(&live_key).copied().expect("live key present");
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
    let live_key = erly_symbols::Atom::known("live");
    let read = |vm: &Vm| {
        let stats = vm
            .call(
                "nif_resource_fixture",
                "resource_info",
                std::slice::from_ref(&name),
            )
            .expect("resource_info/1");
        let map: std::collections::HashMap<erly_symbols::Atom, i64> =
            vm.decode(&stats).expect("stats is a map");
        map.get(&live_key).copied().expect("live key present")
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

/// `CallArgs` preserves the target runtime's `SharedColdResourceTable` context
/// across `Vm::call_typed`, `LiveVm::call_typed`, `SimVm::call`, and
/// `SimCluster::call_on` for both `&Resource<T>` (tuple and slice) and
/// resource-bearing `OwnedTerm` values.
#[test]
fn call_args_preserve_live_resources_across_vm_live_sim_and_cluster() {
    let beam = dreamvm_test_support::fixtures::fixture_bytes("nif_resource_fixture");

    // 1. Stateless `Vm::call_typed`: `&Resource<T>` in tuple and slice decodes
    // back to the exact same allocation while the per-call runtime is live.
    let vm = loaded_vm();
    let vm_ticket = Resource::new(Ticket { seat: 10 });
    let echoed_tuple: Resource<Ticket> = vm
        .call_typed("nif_resource_fixture", "echo", (&vm_ticket,))
        .expect("Vm::call_typed tuple (&Resource,) must preserve live resource");
    echoed_tuple.with_value_mut(|t| t.seat = 11).unwrap();
    assert_eq!(vm_ticket.with_value(|t| t.seat).unwrap(), 11);

    let echoed_slice: Resource<Ticket> = vm
        .call_typed(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&vm_ticket),
        )
        .expect("Vm::call_typed slice &[Resource] must preserve live resource");
    echoed_slice.with_value_mut(|t| t.seat = 12).unwrap();
    assert_eq!(vm_ticket.with_value(|t| t.seat).unwrap(), 12);

    // 2. Persistent `LiveVm::call_typed`: `&Resource<T>` and resource-bearing
    // `OwnedTerm` in tuple, slice, and Vec all keep the live cold handle.
    let live = loaded_live_vm();
    let live_ticket = Resource::new(Ticket { seat: 20 });
    let live_tuple: Resource<Ticket> = live
        .call_typed("nif_resource_fixture", "echo", (&live_ticket,))
        .expect("LiveVm::call_typed tuple (&Resource,)");
    live_tuple.with_value_mut(|t| t.seat = 21).unwrap();
    assert_eq!(live_ticket.with_value(|t| t.seat).unwrap(), 21);

    let live_slice: Resource<Ticket> = live
        .call_typed(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&live_ticket),
        )
        .expect("LiveVm::call_typed slice &[Resource]");
    live_slice.with_value_mut(|t| t.seat = 22).unwrap();
    assert_eq!(live_ticket.with_value(|t| t.seat).unwrap(), 22);

    let live_owned: OwnedTerm = live
        .call_typed("nif_resource_fixture", "echo", (&live_ticket,))
        .expect("LiveVm::call_typed returns resource-bearing OwnedTerm");
    let from_owned_tuple: Resource<Ticket> = live
        .call_typed("nif_resource_fixture", "echo", (&live_owned,))
        .expect("LiveVm::call_typed tuple (&OwnedTerm,) preserves live resource");
    from_owned_tuple.with_value_mut(|t| t.seat = 23).unwrap();
    assert_eq!(live_ticket.with_value(|t| t.seat).unwrap(), 23);

    let from_owned_slice: Resource<Ticket> = live
        .call_typed(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&live_owned),
        )
        .expect("LiveVm::call_typed slice &[OwnedTerm] preserves live resource");
    from_owned_slice.with_value_mut(|t| t.seat = 24).unwrap();
    assert_eq!(live_ticket.with_value(|t| t.seat).unwrap(), 24);

    let from_owned_vec: Resource<Ticket> = live
        .call_typed("nif_resource_fixture", "echo", vec![live_owned.clone()])
        .expect("LiveVm::call_typed Vec<OwnedTerm> preserves live resource");
    from_owned_vec.with_value_mut(|t| t.seat = 25).unwrap();
    assert_eq!(live_ticket.with_value(|t| t.seat).unwrap(), 25);

    // Passing a resource-bearing OwnedTerm to a fresh stateless Vm::call_typed
    // succeeds cleanly without MissingResourceTable (cross-VM resource degrades
    // to a reference per isolation semantics).
    let cross_vm_out: OwnedTerm = vm
        .call_typed("nif_resource_fixture", "echo", (&live_owned,))
        .expect("Vm::call_typed accepts resource-bearing OwnedTerm without encode failure");
    assert!(
        cross_vm_out.decode::<Resource<Ticket>>().is_err(),
        "cross-VM resource handle must not leak into a different VM's table"
    );

    // 3. `SimVm::call`: `&Resource<T>` and resource-bearing `OwnedTerm`.
    let mut sim = SimVm::new(2, 0xBEEF);
    sim.load_beam(beam).expect("load fixture in SimVm");
    let sim_ticket = Resource::new(Ticket { seat: 30 });
    let sim_tuple: Resource<Ticket> = sim
        .call("nif_resource_fixture", "echo", (&sim_ticket,), 500)
        .expect("SimVm::call tuple (&Resource,)");
    sim_tuple.with_value_mut(|t| t.seat = 31).unwrap();
    assert_eq!(sim_ticket.with_value(|t| t.seat).unwrap(), 31);

    let sim_slice: Resource<Ticket> = sim
        .call(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&sim_ticket),
            500,
        )
        .expect("SimVm::call slice &[Resource]");
    sim_slice.with_value_mut(|t| t.seat = 32).unwrap();
    assert_eq!(sim_ticket.with_value(|t| t.seat).unwrap(), 32);

    let sim_owned: OwnedTerm = sim
        .call("nif_resource_fixture", "echo", (&sim_ticket,), 500)
        .expect("SimVm::call returns resource-bearing OwnedTerm");
    let sim_from_owned_tuple: Resource<Ticket> = sim
        .call("nif_resource_fixture", "echo", (&sim_owned,), 500)
        .expect("SimVm::call tuple (&OwnedTerm,) preserves live resource");
    sim_from_owned_tuple
        .with_value_mut(|t| t.seat = 33)
        .unwrap();
    assert_eq!(sim_ticket.with_value(|t| t.seat).unwrap(), 33);

    let sim_from_owned_slice: Resource<Ticket> = sim
        .call(
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&sim_owned),
            500,
        )
        .expect("SimVm::call slice &[OwnedTerm] preserves live resource");
    sim_from_owned_slice
        .with_value_mut(|t| t.seat = 34)
        .unwrap();
    assert_eq!(sim_ticket.with_value(|t| t.seat).unwrap(), 34);

    // 4. `SimCluster::call_on`: `&Resource<T>` and resource-bearing `OwnedTerm`.
    let mut cluster = SimCluster::new(&["a", "b"], 2, 0xCAFE);
    cluster.load_beam(beam).expect("load fixture in SimCluster");
    let cluster_ticket = Resource::new(Ticket { seat: 40 });
    let cluster_tuple: Resource<Ticket> = cluster
        .call_on("a", "nif_resource_fixture", "echo", (&cluster_ticket,), 500)
        .expect("SimCluster::call_on tuple (&Resource,)");
    cluster_tuple.with_value_mut(|t| t.seat = 41).unwrap();
    assert_eq!(cluster_ticket.with_value(|t| t.seat).unwrap(), 41);

    let cluster_slice: Resource<Ticket> = cluster
        .call_on(
            "a",
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&cluster_ticket),
            500,
        )
        .expect("SimCluster::call_on slice &[Resource]");
    cluster_slice.with_value_mut(|t| t.seat = 42).unwrap();
    assert_eq!(cluster_ticket.with_value(|t| t.seat).unwrap(), 42);

    let cluster_owned: OwnedTerm = cluster
        .call_on("a", "nif_resource_fixture", "echo", (&cluster_ticket,), 500)
        .expect("SimCluster::call_on returns resource-bearing OwnedTerm");
    let cluster_from_owned_tuple: Resource<Ticket> = cluster
        .call_on("a", "nif_resource_fixture", "echo", (&cluster_owned,), 500)
        .expect("SimCluster::call_on tuple (&OwnedTerm,) preserves live resource");
    cluster_from_owned_tuple
        .with_value_mut(|t| t.seat = 43)
        .unwrap();
    assert_eq!(cluster_ticket.with_value(|t| t.seat).unwrap(), 43);

    let cluster_from_owned_slice: Resource<Ticket> = cluster
        .call_on(
            "a",
            "nif_resource_fixture",
            "echo",
            std::slice::from_ref(&cluster_owned),
            500,
        )
        .expect("SimCluster::call_on slice &[OwnedTerm] preserves live resource");
    cluster_from_owned_slice
        .with_value_mut(|t| t.seat = 44)
        .unwrap();
    assert_eq!(cluster_ticket.with_value(|t| t.seat).unwrap(), 44);
}
