//! Executable retry evidence for selected resident Action ownership.

#![cfg(all(
    feature = "beam",
    feature = "term-heap-kernel-migration",
    feature = "test-observability"
))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
    NifCallTermDocument,
};
use dreamvm_error::BifVisibility;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, ProcessKernel, RunResult, Scheduler, SchedulerSet};
use erly_symbols::Atom;

#[test]
fn resident_action_retry_retains_one_exact_front_until_next_run() {
    fn fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut bif_table = BifTable::new();
    bif_table.extend_entries(dreamvm_bif_erlang::CANONICAL_BIFS.iter().map(
        |&(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: fixture_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
    ));
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    let module = dreamvm_ir::lower(&repr, &bif_table).expect("lower purge_live_frame.beam");
    let mut primary = Scheduler::new(AtomTable::default(), bif_table);
    let module = primary
        .activate_portable_module(Arc::new(module))
        .expect("activate the parked-process fixture");
    let set = SchedulerSet::build(primary, 2);
    let mut schedulers = set.into_schedulers();
    let mut sender = schedulers.remove(0);
    let mut receiver = schedulers.remove(0);
    let function = receiver.atom_table().intern("park").expect("intern park");
    let target = receiver.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(matches!(
        receiver.run_one(),
        RunResult::Waiting(ref waiting) if waiting == &target
    ));
    for _ in 0..64 {
        if matches!(receiver.run_one(), RunResult::Drained) {
            break;
        }
    }
    assert!(matches!(receiver.run_one(), RunResult::Drained));
    let message = Arc::new(NifCallTermDocument::Atom(Atom::known(
        "resident_action_retry",
    )));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut sender,
        &target,
        Arc::clone(&message),
    ));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut sender,
        &target,
        message,
    ));
    ProcessKernel::test_force_next_selected_resident_action_install_retry();
    let first = receiver.run_one();
    assert!(
        matches!(
            first,
            RunResult::ResidentActionWait(ref waiting) if waiting == &target
        ),
        "one blocked Action remains visible to the scheduler owner: {first:?}"
    );
    assert_eq!(
        receiver.test_with_resident(&target, |process| process.inbox.message_len()),
        Some(0),
        "the retry leaves the exact staged front uninstalled"
    );

    assert!(matches!(
        receiver.run_one(),
        RunResult::Waiting(ref waiting) if waiting == &target
    ));
    assert_eq!(
        receiver.test_with_resident(&target, |process| process.inbox.message_len()),
        Some(2),
        "the next owner turn installs the retained front and suffix exactly once"
    );
    let mut drained = false;
    for _ in 0..4 {
        let result = receiver.run_one();
        assert_eq!(
            receiver.test_with_resident(&target, |process| process.inbox.message_len()),
            Some(2),
            "a completed Action cannot replay either source"
        );
        if matches!(result, RunResult::Drained) {
            drained = true;
            break;
        }
    }
    assert!(
        drained,
        "the unmatched-message cursor settles after the completed Action"
    );
}
