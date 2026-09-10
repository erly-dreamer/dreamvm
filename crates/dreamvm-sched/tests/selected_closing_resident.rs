//! Exact closing-resident ownership across an activated pre-ready failure.

#![cfg(all(
    feature = "beam",
    feature = "term-heap-kernel-migration",
    feature = "test-observability"
))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
};
use dreamvm_error::BifVisibility;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{
    ChildConfig, ChildPlan, RootRustHostConfig, Scheduler, SchedulerSet, SpawnChildRequest,
};

struct IdleProcess;

struct CountedProcess(Arc<AtomicUsize>);

impl dreamvm_rust_process::RustProcess for IdleProcess {
    fn handle_message_owned(
        &mut self,
        _message: dreamvm_term::OwnedTerm,
    ) -> Vec<dreamvm_term::OwnedTerm> {
        Vec::new()
    }
}

impl dreamvm_rust_process::RustProcess for CountedProcess {
    fn handle_message_owned(
        &mut self,
        _message: dreamvm_term::OwnedTerm,
    ) -> Vec<dreamvm_term::OwnedTerm> {
        Vec::new()
    }
}

impl Drop for CountedProcess {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn pending_child(
    scheduler: &mut Scheduler,
) -> (
    dreamvm_sched::ChildReceipt,
    dreamvm_sched::ResidentRuntimeReceiver,
) {
    let (runtime_tx, runtime_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, runtime| {
            runtime_tx
                .send(runtime)
                .expect("the fixture retains its runtime receiver");
            admission.seat_rust_process(IdleProcess, ChildConfig::new("closing-idle"))
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the child request enters the scheduler");
    let _ = scheduler.run_one();
    (
        reply
            .recv()
            .expect("the scheduler returns an admission result")
            .expect("the child is seated"),
        runtime_rx
            .recv()
            .expect("the builder yields its sealed runtime receiver"),
    )
}

fn activate_child(
    scheduler: &mut Scheduler,
    receipt: dreamvm_sched::ChildReceipt,
) -> dreamvm_sched::ActiveChildReceipt {
    let (result_tx, result_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        result_tx
            .send(receipt.activate_blocking())
            .expect("the fixture retains the activation result")
    });
    let active = loop {
        match result_rx.try_recv() {
            Ok(result) => break result.expect("activation succeeds"),
            Err(mpsc::TryRecvError::Empty) => {
                let _ = scheduler.run_one();
            }
            Err(mpsc::TryRecvError::Disconnected) => panic!("activation worker disconnected"),
        }
    };
    worker.join().expect("activation worker joins");
    active
}

fn selected_scheduler() -> Scheduler {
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
    Scheduler::new(AtomTable::default(), bif_table)
}

#[test]
fn activated_pre_ready_close_reaches_one_exact_terminal() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let (receipt, mut runtime) = pending_child(&mut scheduler);
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    let active = activate_child(&mut scheduler, receipt);
    let runtime_owner = runtime
        .take_if_active()
        .expect("activation releases the exact sealed runtime");
    let close = runtime_owner
        .fail_initialization_claim(dreamvm_node_substrate::SelectedNativeExitSource::kill())
        .expect("the active pre-ready child accepts one exact close source");

    let mut last = None;
    for _ in 0..128 {
        if completion.is_completed() {
            break;
        }
        last = Some(scheduler.run_one());
    }

    assert!(
        completion.is_completed(),
        "the exact close reaches its bounded scheduler terminal: {last:?}"
    );
    let reason = close
        .wait_reason_blocking()
        .expect("the scheduler publishes the exact selected reason");
    assert_eq!(
        reason
            .as_portable_atom()
            .expect("kill is materialized as a portable atom")
            .as_str(),
        "killed"
    );
    assert!(completion.is_completed());
    assert!(!scheduler.test_contains_resident(&pid));
    drop(active);
    drop(runtime_owner);
}

#[test]
fn owner_exit_reservation_refusal_stays_current_then_closes_once() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let (receipt, mut child_runtime) = pending_child(&mut scheduler);
    let pid = receipt.pid().clone();
    let generation = scheduler
        .test_resident_generation(&pid)
        .expect("the pending child has one published generation");
    let completion = receipt.test_startup_completion_observation();
    let active = activate_child(&mut scheduler, receipt);
    let runtime_owner = child_runtime
        .take_if_active()
        .expect("activation releases the exact sealed runtime");
    let close = runtime_owner
        .fail_initialization_claim(dreamvm_node_substrate::SelectedNativeExitSource::kill())
        .expect("the active pre-ready child accepts one exact close source");

    scheduler.test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    let mut first_last = None;
    for _ in 0..128 {
        first_last = Some(scheduler.run_one());
        if !scheduler.test_selected_owner_exit_monitor_tag_reservation_failure_pending() {
            break;
        }
    }
    assert!(
        !scheduler.test_selected_owner_exit_monitor_tag_reservation_failure_pending(),
        "the production owner-exit preparation reaches the injected reservation: {first_last:?}"
    );
    assert!(
        !completion.is_completed(),
        "a preclaim reservation refusal cannot publish the close terminal"
    );
    assert_eq!(
        scheduler.test_resident_generation(&pid),
        Some(generation),
        "reservation refusal leaves the exact PID generation current"
    );
    assert!(scheduler.test_contains_resident(&pid));
    assert_eq!(
        scheduler.test_with_resident_mut_rescheduled(&pid, |_| ()),
        Some(()),
        "the ordinary live lease parks cleanly after reservation refusal"
    );
    assert_eq!(scheduler.test_resident_generation(&pid), Some(generation));

    std::thread::sleep(std::time::Duration::from_millis(3));
    let mut retry_last = None;
    for _ in 0..128 {
        if completion.is_completed() {
            break;
        }
        retry_last = Some(scheduler.run_one());
    }
    assert!(
        completion.is_completed(),
        "the retained ordinary lease later reaches its exact close: {retry_last:?}"
    );
    let reason = close
        .wait_reason_blocking()
        .expect("the scheduler publishes the exact selected reason once");
    assert_eq!(
        reason
            .as_portable_atom()
            .expect("kill is materialized as a portable atom")
            .as_str(),
        "killed"
    );
    assert!(!scheduler.test_contains_resident(&pid));
    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    assert!(!scheduler.test_contains_resident(&pid));
    drop(active);
    drop(runtime_owner);
}

#[test]
fn nondefault_placement_is_removed_before_exact_closing_reacquire() {
    let source = include_str!("../src/process_kernel.rs");
    let function = source
        .split_once("pub(crate) fn reap_failed_hosted_service_start_with_placement")
        .expect("the hosted-service reaper exists")
        .1
        .split_once("/// Borrow the VM atom table")
        .expect("the reaper remains one bounded function")
        .0;
    let removals = function
        .match_indices("placement.remove(&pid)")
        .map(|(offset, _)| offset)
        .collect::<Vec<_>>();
    assert_eq!(removals.len(), 2, "both selected terminals remove routing");
    let ready_finish = function
        .find("self.finish_selected_resident_terminal(selected)")
        .expect("the ready terminal uses the common close tail");
    let prepared_finish = function
        .find("self.finish_prepared_selected_resident_terminal(prepared)")
        .expect("the prepared terminal uses the common close tail");
    assert!(removals[0] < ready_finish);
    assert!(removals[1] < prepared_finish);

    let set = SchedulerSet::build_with_home_of(selected_scheduler(), 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let mut sibling = schedulers.pop().expect("scheduler two exists");
    let primary = schedulers.pop().expect("scheduler one exists");
    let drops = Arc::new(AtomicUsize::new(0));
    let pid = sibling
        .admit_root_rust_host(
            CountedProcess(Arc::clone(&drops)),
            RootRustHostConfig::new(SpawnOpts::default(), "closing-counted"),
        )
        .expect("the selected root host is seated on the sibling owner");
    let placement = sibling.migration_override();
    assert_eq!(placement.get(&pid), Some(1));

    sibling.reap_failed_hosted_service_start(&pid);

    assert!(!sibling.test_contains_resident(&pid));
    assert_eq!(placement.get(&pid), None);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    sibling.reap_failed_hosted_service_start(&pid);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(placement.get(&pid), None);
    primary.begin_vm_shutdown();
    drop(sibling);
    drop(primary);
}
