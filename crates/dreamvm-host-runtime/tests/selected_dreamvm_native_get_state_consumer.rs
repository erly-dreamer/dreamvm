//! Selected typed-host consumers of `dreamvm_native:get_state/1,2`.
//!
//! The default typed-gen-server integration target exercises the legacy
//! borrowed codec. This focused target keeps the selected owned codec active
//! while running the same committed BEAM probe through a real scheduler.

#![cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]

mod common;

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_error::{BifCostMetadata, BifVisibility};
use dreamvm_host_runtime::{NoMessage, SchedulerRuntime, TypedGenServer, spawn_typed_gen_server};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;
use dreamvm_term::{BifResolver, OwnedTerm};
use erly_symbols::Atom;
use tokio::runtime::Runtime;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

fn unexpected_fixture_bif<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("fixture-only selected terminal installs")
}

fn get_state_bif_table() -> BifTable {
    // Keep the concrete provider linked into this focused integration binary.
    let _process_table_anchor = dreamvm_bif_erlang::process::ProcessBifTable::new();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            let module = Atom::from_utf8(module.as_bytes()).unwrap();
            let function = Atom::from_utf8(function.as_bytes()).unwrap();
            bifs.resolve_bif(&module, &function, arity).is_none()
                && bifs
                    .resolve_process_bif_index(&module, &function, arity)
                    .is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    bifs.extend_entries(missing);
    bifs
}

fn load_get_state_probe(scheduler: &mut Scheduler) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("native_get_state_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse probe fixture");
    let module: DreamModule = lower(&repr, &get_state_bif_table()).expect("lower probe fixture");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate get-state probe through the canonical module owner");
}

fn scheduler(node: &str) -> Scheduler {
    let scheduler =
        common::scheduler_on_node(AtomTable::default(), get_state_bif_table(), Some(node));
    scheduler
}

struct InspectableService;

impl TypedGenServer for InspectableService {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn inspect_state(&self) -> Option<OwnedTerm> {
        Some(OwnedTerm::portable_atom(atom("selected_visible_state")))
    }
}

struct OpaqueService;

impl TypedGenServer for OpaqueService {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

#[test]
fn dreamvm_native_get_state_returns_the_rendered_state() {
    let runtime = runtime();
    let mut scheduler = scheduler("selected_inspectable@127.0.0.1");
    load_get_state_probe(&mut scheduler);
    let pid = spawn_typed_gen_server(
        &mut scheduler,
        atom("selected_inspectable_state"),
        InspectableService,
        runtime.handle(),
    )
    .expect("spawn selected inspectable service");

    let vm = SchedulerRuntime::spawn_with_handle(scheduler, runtime.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
        .expect("selected get_state succeeds");
    assert_eq!(state.as_str(), "selected_visible_state");
}

#[test]
fn dreamvm_native_get_state_keeps_non_inspectable_host_state_opaque() {
    let runtime = runtime();
    let mut scheduler = scheduler("selected_opaque@127.0.0.1");
    load_get_state_probe(&mut scheduler);
    let pid = spawn_typed_gen_server(
        &mut scheduler,
        atom("selected_opaque_state"),
        OpaqueService,
        runtime.handle(),
    )
    .expect("spawn selected opaque service");

    let vm = SchedulerRuntime::spawn_with_handle(scheduler, runtime.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
        .expect("selected opaque get_state succeeds");
    assert_eq!(state.as_str(), "$opaque");
}

#[test]
fn dreamvm_native_get_state_softens_timeout_to_busy() {
    let runtime = runtime();
    let mut scheduler = scheduler("selected_timeout@127.0.0.1");
    load_get_state_probe(&mut scheduler);
    let silent = scheduler.test_admit_resident(SpawnOpts::default());

    let vm = SchedulerRuntime::spawn_with_handle(scheduler, runtime.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(silent.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "busy",
            &[process],
            Duration::from_secs(2),
        )
        .expect("timeout is a value, not an exception");
    assert_eq!(state.as_str(), "$busy");
}

#[test]
fn dreamvm_native_get_state_returns_undefined_for_a_dead_process() {
    let runtime = runtime();
    let mut scheduler = scheduler("selected_dead@127.0.0.1");
    load_get_state_probe(&mut scheduler);
    let dead = scheduler.test_admit_resident(SpawnOpts::default());
    let boot_dead = dead.clone();

    let vm = SchedulerRuntime::spawn_with_handle_and_service(
        scheduler,
        runtime.handle().clone(),
        move |scheduler, _runtime| {
            scheduler.terminate_process(&boot_dead, dreamvm_process::ExitReason::Normal);
            Ok::<_, std::convert::Infallible>(common::NoopRuntimeService)
        },
    )
    .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(dead.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
        .expect("a dead process is a soft result");
    assert_eq!(state.as_str(), "undefined");
}
