//! Exact closing-resident ownership across an activated pre-ready failure.

#![cfg(all(
    feature = "beam",
    feature = "term-heap-kernel-migration",
    feature = "test-observability"
))]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
};
use dreamvm_bif_traits::BifVisibility;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{
    ChildConfig, ChildPlan, RootRustHostConfig, Scheduler, SchedulerSet, SpawnChildRequest,
};

struct IdleProcess;

struct CountedProcess(Arc<AtomicUsize>);

struct FiberDropProbe(Arc<AtomicUsize>);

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

impl Drop for FiberDropProbe {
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

fn pending_counted_child(
    scheduler: &mut Scheduler,
    drops: Arc<AtomicUsize>,
) -> (
    dreamvm_sched::ChildReceipt,
    dreamvm_sched::ResidentRuntimeReceiver,
) {
    pending_counted_child_with_config(scheduler, drops, ChildConfig::new("closing-counted"))
}

fn pending_counted_child_with_config(
    scheduler: &mut Scheduler,
    drops: Arc<AtomicUsize>,
    config: ChildConfig,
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
            admission.seat_rust_process(CountedProcess(drops), config)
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

fn pending_counted_fiber(
    scheduler: &mut Scheduler,
    drops: Arc<AtomicUsize>,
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
            let drop_probe = FiberDropProbe(drops);
            let fiber = FiberFuture::from_body(
                FiberBuild {
                    label: "selected-pending-shutdown-fiber".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |_fiber| {
                    let _drop_probe = drop_probe;
                    panic!("an unactivated shutdown fiber must never execute");
                },
            )
            .expect("the fixture allocates one bounded fiber stack");
            admission.seat_fiber(fiber, ChildConfig::new("closing-fiber"))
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
            .expect("the fiber child is seated"),
        runtime_rx
            .recv()
            .expect("the builder yields its sealed runtime receiver"),
    )
}

fn pending_counted_waiting_fiber(
    scheduler: &mut Scheduler,
    drops: Arc<AtomicUsize>,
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
            let drop_probe = FiberDropProbe(drops);
            let fiber = FiberFuture::from_body(
                FiberBuild {
                    label: "selected-ready-release-failure-fiber".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |fiber| {
                    let _drop_probe = drop_probe;
                    loop {
                        let _ = fiber.recv::<u64>();
                    }
                },
            )
            .expect("the fixture allocates one bounded fiber stack");
            admission.seat_fiber(fiber, ChildConfig::new("ready-failure-fiber"))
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
            .expect("the waiting fiber child is seated"),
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
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
    ));
    Scheduler::new(AtomTable::default(), bif_table)
}

fn drive_exact_close(
    scheduler: &mut Scheduler,
    completion: &dreamvm_sched::TestStartupCompletionObservation,
) {
    let mut last = None;
    for _ in 0..128 {
        if completion.is_completed() {
            return;
        }
        last = Some(scheduler.run_one());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the exact startup close reaches its bounded terminal: {last:?}");
}

fn selected_scheduler_pair() -> (Scheduler, Scheduler) {
    let set = SchedulerSet::build_with_home_of(selected_scheduler(), 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let owner = schedulers.remove(0);
    let sibling = schedulers.remove(0);
    assert!(schedulers.is_empty());
    (owner, sibling)
}

#[test]
fn embedded_drop_closes_an_open_pending_child_with_normal() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let (mut owner, mut sibling) = selected_scheduler_pair();
    let baseline = owner.test_resident_count() + sibling.test_resident_count();
    owner.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let registration = erly_symbols::Atom::from_utf8(b"selected_open_pending_shutdown")
        .expect("the registered name is valid");
    let drops = Arc::new(AtomicUsize::new(0));
    let (receipt, runtime_receiver) = pending_counted_child_with_config(
        &mut owner,
        Arc::clone(&drops),
        ChildConfig::new("closing-counted").registered(registration.clone()),
    );
    let pid = receipt.pid().clone();
    assert!(owner.test_resident_generation(&pid).is_some());
    let completion = receipt.test_startup_completion_observation();
    let registered = owner
        .atom_table()
        .existing(registration.as_str())
        .expect("child configuration interns its registered name");
    assert_eq!(
        sibling.process_services().whereis_name(&registered),
        Some(dreamvm_process::RegName::Pid(pid.clone()))
    );

    // Keep every external startup owner live. Embedded scheduler shutdown must
    // select portable normal through the resident's exact startup cleanup,
    // then finish the same physical close before Scheduler::drop returns.
    drop(owner);

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("open VM halt publishes one selected reason")
            .as_str(),
        "normal"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(sibling.test_resident_generation(&pid), None);
    assert_eq!(sibling.process_services().whereis_name(&registered), None);
    let replacement = sibling
        .try_test_admit_resident(SpawnOpts::default())
        .expect("embedded halt returns the exact +P seat");
    assert!(sibling.test_resident_generation(&replacement).is_some());

    drop(receipt);
    drop(runtime_receiver);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    sibling.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    sibling.begin_vm_shutdown();
}

#[test]
fn embedded_drop_preserves_a_preclosed_pending_child_kill() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let (mut owner, mut sibling) = selected_scheduler_pair();
    let baseline = owner.test_resident_count() + sibling.test_resident_count();
    owner.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let registration = erly_symbols::Atom::from_utf8(b"selected_preclosed_pending_shutdown")
        .expect("the registered name is valid");
    let drops = Arc::new(AtomicUsize::new(0));
    let (receipt, runtime_receiver) = pending_counted_child_with_config(
        &mut owner,
        Arc::clone(&drops),
        ChildConfig::new("closing-counted").registered(registration.clone()),
    );
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    let registered = owner
        .atom_table()
        .existing(registration.as_str())
        .expect("child configuration interns its registered name");

    // Dropping the external owners queues Kill before shutdown. Ingress
    // retirement completes that exact ticket; the subsequent resident halt
    // must disarm it without replacing the result with normal.
    drop(receipt);
    drop(runtime_receiver);
    assert!(!completion.is_completed());
    drop(owner);

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("preclosed shutdown retains its selected reason")
            .as_str(),
        "killed"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(sibling.test_resident_generation(&pid), None);
    assert_eq!(sibling.process_services().whereis_name(&registered), None);
    let replacement = sibling
        .try_test_admit_resident(SpawnOpts::default())
        .expect("preclosed halt returns the exact +P seat");
    for _ in 0..4 {
        let _ = sibling.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    sibling.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    sibling.begin_vm_shutdown();
}

#[test]
fn embedded_drop_closes_an_open_pending_fiber_with_normal() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let drops = Arc::new(AtomicUsize::new(0));
    let (receipt, runtime_receiver) = pending_counted_fiber(&mut scheduler, Arc::clone(&drops));
    let completion = receipt.test_startup_completion_observation();

    drop(scheduler);

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("open fiber halt publishes one selected reason")
            .as_str(),
        "normal"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(receipt);
    drop(runtime_receiver);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn embedded_drop_waits_for_an_inflight_exact_close_publication() {
    let (setup_tx, setup_rx) = mpsc::channel();
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let (shutdown_started_tx, shutdown_started_rx) = mpsc::channel();
    let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
    let owner_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let _runtime_context = runtime.enter();
        let (mut owner, sibling) = selected_scheduler_pair();
        let baseline = owner.test_resident_count() + sibling.test_resident_count();
        owner.set_max_processes(
            u32::try_from(baseline)
                .expect("the resident count fits +P")
                .saturating_add(1),
        );
        let registration = erly_symbols::Atom::from_utf8(b"selected_inflight_shutdown_close")
            .expect("the registered name is valid");
        let drops = Arc::new(AtomicUsize::new(0));
        let (receipt, runtime_receiver) = pending_counted_child_with_config(
            &mut owner,
            Arc::clone(&drops),
            ChildConfig::new("closing-counted").registered(registration.clone()),
        );
        let pid = receipt.pid().clone();
        let completion = receipt.test_startup_completion_observation();
        let registered = owner
            .atom_table()
            .existing(registration.as_str())
            .expect("child configuration interns its registered name");
        let active = activate_child(&mut owner, receipt);
        setup_tx
            .send((
                sibling,
                active,
                runtime_receiver,
                completion,
                pid,
                registered,
                drops,
            ))
            .expect("the fixture publishes its external startup owners");

        shutdown_rx.recv().expect("the fixture starts shutdown");
        shutdown_started_tx
            .send(())
            .expect("the fixture reports shutdown entry");
        drop(owner);
        shutdown_done_tx
            .send(())
            .expect("the fixture reports contained shutdown");
    });
    let (mut sibling, active, runtime_receiver, completion, pid, registered, drops) = setup_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the owner publishes its close-race fixture");
    let (close_reached_tx, close_reached_rx) = mpsc::channel();
    let (close_release_tx, close_release_rx) = mpsc::channel();
    active.test_pause_next_selected_close_before_enqueue(close_reached_tx, close_release_rx);
    let close_thread = std::thread::spawn(move || drop(active));
    close_reached_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the exact Kill leaves the slot before child-lane publication");

    shutdown_tx
        .send(())
        .expect("the owner thread remains live at the race boundary");
    shutdown_started_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("scheduler shutdown reaches its ingress fence");
    assert!(matches!(
        shutdown_done_rx.recv_timeout(std::time::Duration::from_millis(25)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    close_release_tx
        .send(())
        .expect("the exact close publication resumes");
    close_thread
        .join()
        .expect("the close producer cannot unwind at shutdown");
    shutdown_done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("shutdown finishes the exact close after publication");
    owner_thread
        .join()
        .expect("embedded shutdown cannot unwind at the close handoff");

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("the in-flight exact close preserves its reason")
            .as_str(),
        "killed"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(sibling.test_resident_generation(&pid), None);
    assert_eq!(sibling.process_services().whereis_name(&registered), None);
    let replacement = sibling
        .try_test_admit_resident(SpawnOpts::default())
        .expect("the exact shutdown close returns its sole +P seat");
    for _ in 0..4 {
        let _ = sibling.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(runtime_receiver);
    sibling.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    sibling.begin_vm_shutdown();
}

#[test]
fn embedded_drop_waits_for_inflight_receiver_loss_close_publication() {
    let (setup_tx, setup_rx) = mpsc::channel();
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let (shutdown_started_tx, shutdown_started_rx) = mpsc::channel();
    let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
    let owner_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let _runtime_context = runtime.enter();
        let (mut owner, sibling) = selected_scheduler_pair();
        let baseline = owner.test_resident_count() + sibling.test_resident_count();
        owner.set_max_processes(
            u32::try_from(baseline)
                .expect("the resident count fits +P")
                .saturating_add(1),
        );
        let registration = erly_symbols::Atom::from_utf8(b"selected_receiver_loss_shutdown")
            .expect("the registered name is valid");
        let drops = Arc::new(AtomicUsize::new(0));
        let (receipt, runtime_receiver) = pending_counted_child_with_config(
            &mut owner,
            Arc::clone(&drops),
            ChildConfig::new("closing-counted").registered(registration.clone()),
        );
        let pid = receipt.pid().clone();
        let completion = receipt.test_startup_completion_observation();
        let registered = owner
            .atom_table()
            .existing(registration.as_str())
            .expect("child configuration interns its registered name");
        let active = activate_child(&mut owner, receipt);
        setup_tx
            .send((
                sibling,
                active,
                runtime_receiver,
                completion,
                pid,
                registered,
                drops,
            ))
            .expect("the fixture publishes its receiver-loss owners");

        shutdown_rx.recv().expect("the fixture starts shutdown");
        shutdown_started_tx
            .send(())
            .expect("the fixture reports shutdown entry");
        drop(owner);
        shutdown_done_tx
            .send(())
            .expect("the fixture reports contained shutdown");
    });
    let (mut sibling, active, runtime_receiver, completion, pid, registered, drops) = setup_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the owner publishes its receiver-loss fixture");
    let (close_reached_tx, close_reached_rx) = mpsc::channel();
    let (close_release_tx, close_release_rx) = mpsc::channel();
    active.test_pause_next_selected_close_before_enqueue(close_reached_tx, close_release_rx);
    let close_thread = std::thread::spawn(move || drop(runtime_receiver));
    close_reached_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("receiver loss selects Kill before child-lane publication");

    shutdown_tx
        .send(())
        .expect("the owner thread remains live at the receiver-loss boundary");
    shutdown_started_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("scheduler shutdown reaches its ingress fence");
    assert!(matches!(
        shutdown_done_rx.recv_timeout(std::time::Duration::from_millis(25)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    close_release_tx
        .send(())
        .expect("the receiver-loss close publication resumes");
    close_thread
        .join()
        .expect("receiver loss cannot unwind at shutdown");
    shutdown_done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("shutdown finishes the receiver-loss close after publication");
    owner_thread
        .join()
        .expect("embedded shutdown cannot unwind at receiver loss");

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("receiver loss preserves its selected reason")
            .as_str(),
        "killed"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(sibling.test_resident_generation(&pid), None);
    assert_eq!(sibling.process_services().whereis_name(&registered), None);
    let replacement = sibling
        .try_test_admit_resident(SpawnOpts::default())
        .expect("receiver-loss cleanup returns its sole +P seat");
    for _ in 0..4 {
        let _ = sibling.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(active);
    sibling.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    sibling.begin_vm_shutdown();
}

#[test]
fn embedded_drop_waits_for_inflight_ready_release_failure_close() {
    let (setup_tx, setup_rx) = mpsc::channel();
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let (shutdown_started_tx, shutdown_started_rx) = mpsc::channel();
    let (shutdown_done_tx, shutdown_done_rx) = mpsc::channel();
    let owner_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let _runtime_context = runtime.enter();
        let (mut owner, sibling) = selected_scheduler_pair();
        let baseline = owner.test_resident_count() + sibling.test_resident_count();
        owner.set_max_processes(
            u32::try_from(baseline)
                .expect("the resident count fits +P")
                .saturating_add(1),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let (receipt, runtime_receiver) =
            pending_counted_waiting_fiber(&mut owner, Arc::clone(&drops));
        let pid = receipt.pid().clone();
        let completion = receipt.test_startup_completion_observation();
        let active = activate_child(&mut owner, receipt);
        let (ready_tx, ready_rx) = mpsc::channel();
        let ready_thread = std::thread::spawn(move || {
            ready_tx
                .send(active.finish_ready_claim_blocking())
                .expect("the fixture retains its ready claim")
        });
        let ready = loop {
            match ready_rx.try_recv() {
                Ok(result) => break result.expect("the owner publishes one ready claim"),
                Err(mpsc::TryRecvError::Empty) => {
                    let _ = owner.run_one();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("the ready-claim worker disconnected")
                }
            }
        };
        ready_thread.join().expect("the ready-claim worker joins");
        setup_tx
            .send((sibling, ready, runtime_receiver, completion, pid, drops))
            .expect("the fixture publishes its ready-failure owners");

        shutdown_rx.recv().expect("the fixture starts shutdown");
        shutdown_started_tx
            .send(())
            .expect("the fixture reports shutdown entry");
        drop(owner);
        shutdown_done_tx
            .send(())
            .expect("the fixture reports contained shutdown");
    });
    let (mut sibling, ready, runtime_receiver, completion, pid, drops) = setup_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the owner publishes its ready-failure fixture");
    let (close_reached_tx, close_reached_rx) = mpsc::channel();
    let (close_release_tx, close_release_rx) = mpsc::channel();
    ready.test_force_next_selected_ready_release_failure(close_reached_tx, close_release_rx);
    let ready_thread = std::thread::spawn(move || ready.consume());
    close_reached_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("ready release failure selects Kill before child-lane publication");

    shutdown_tx
        .send(())
        .expect("the owner thread remains live at the ready-failure boundary");
    shutdown_started_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("scheduler shutdown reaches its ingress fence");
    assert!(matches!(
        shutdown_done_rx.recv_timeout(std::time::Duration::from_millis(25)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    close_release_tx
        .send(())
        .expect("the ready-failure close publication resumes");
    assert!(matches!(
        ready_thread
            .join()
            .expect("ready acceptance cannot unwind at shutdown"),
        Err(dreamvm_sched::ChildReadyError::StartupTerminated)
    ));
    shutdown_done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("shutdown finishes the ready-failure close after publication");
    owner_thread
        .join()
        .expect("embedded shutdown cannot unwind at ready failure");

    assert!(completion.is_completed());
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("ready release failure preserves its selected reason")
            .as_str(),
        "killed"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(sibling.test_resident_generation(&pid), None);
    let replacement = sibling
        .try_test_admit_resident(SpawnOpts::default())
        .expect("ready-failure cleanup returns its sole +P seat");
    for _ in 0..4 {
        let _ = sibling.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(runtime_receiver);
    sibling.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    sibling.begin_vm_shutdown();
}

#[test]
fn bound_slot_raw_disconnect_settles_exactly_once() {
    let mut scheduler = selected_scheduler();
    assert_eq!(
        dreamvm_sched::test_bound_selected_close_raw_disconnect(&mut scheduler),
        (true, true, true, true),
        "the value-only probe observes exact identity, synchronous completion, killed, and refusal"
    );
    scheduler.begin_vm_shutdown();
}

#[test]
fn delivered_activation_claim_loss_closes_after_every_slot_owner_drops() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let (receipt, runtime_receiver) = pending_child(&mut scheduler);
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    let mut activation = Box::pin(receipt.activate());
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(
        activation.as_mut().poll(&mut context),
        Poll::Pending
    ));

    let _ = scheduler.run_one();
    drop(activation);
    drop(runtime_receiver);

    drive_exact_close(&mut scheduler, &completion);
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("activation claim loss publishes one selected reason")
            .as_str(),
        "killed"
    );
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
    let replacement = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("claim loss returns the exact +P slot");
    scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
}

#[test]
fn preclosed_activation_request_cannot_claim_the_queued_close_ticket() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let (receipt, runtime_receiver) = pending_counted_child(&mut scheduler, Arc::clone(&drops));
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    let mut activation = Box::pin(receipt.activate());
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(
        activation.as_mut().poll(&mut context),
        Poll::Pending
    ));

    // Cancelling the activation moves Kill into a Close request behind its
    // already queued Activate. The stale reply-closed request must not claim
    // the now reasonless slot terminal before that exact Close consumes the
    // ticket.
    drop(activation);
    let _ = scheduler.run_one();
    drive_exact_close(&mut scheduler, &completion);

    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("the queued close retains its selected reason")
            .as_str(),
        "killed"
    );
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(runtime_receiver);
    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let replacement = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("the exact queued close returns its sole +P slot");
    scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
}

#[test]
fn preclosed_ready_request_cannot_claim_the_queued_native_close_ticket() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let (receipt, mut runtime_receiver) = pending_counted_child(&mut scheduler, Arc::clone(&drops));
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    let active = activate_child(&mut scheduler, receipt);
    let runtime_owner = runtime_receiver
        .take_if_active()
        .expect("activation releases the exact sealed runtime");
    let mut ready = Box::pin(active.finish_ready());
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(ready.as_mut().poll(&mut context), Poll::Pending));
    let close = runtime_owner
        .fail_initialization_claim(dreamvm_node_substrate::SelectedNativeExitSource::kill())
        .expect("the preclosed child accepts one exact native source");

    // FinishReady is ahead of Close in the child FIFO. It must report the
    // already selected terminal without claiming the ticket whose exact
    // source now lives only in the following Close request.
    let _ = scheduler.run_one();
    assert!(matches!(
        ready.as_mut().poll(&mut context),
        Poll::Ready(Err(dreamvm_sched::ChildReadyError::StartupTerminated))
    ));
    drive_exact_close(&mut scheduler, &completion);
    let reason = close
        .wait_reason_blocking()
        .expect("the queued native close publishes its exact reason");
    assert_eq!(
        reason
            .as_portable_atom()
            .expect("kill materializes as one portable atom")
            .as_str(),
        "killed"
    );
    drop(runtime_owner);
    drop(runtime_receiver);
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let replacement = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("the exact queued source close returns its sole +P slot");
    scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
}

#[test]
fn receiver_loss_before_runtime_binding_carries_the_preselected_reason() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let (runtime_tx, runtime_rx) = mpsc::channel();
    let (pid_tx, pid_rx) = mpsc::channel();
    let (completion_tx, completion_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, runtime_receiver| {
            runtime_tx
                .send(runtime_receiver)
                .expect("the fixture retains the unbound runtime receiver");
            let seat = admission
                .seat_rust_process(IdleProcess, ChildConfig::new("prebound-close-idle"))?;
            pid_tx
                .send(seat.pid().clone())
                .expect("the fixture retains the published PID");
            completion_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("the seated child retains its startup ticket"),
                )
                .expect("the fixture retains the completion observation");
            Ok(seat)
        }),
    );
    let (request, reply) = SpawnChildRequest::new_async(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the child request enters the scheduler");
    let _ = scheduler.run_one();
    let pid = pid_rx.recv().expect("the builder publishes one PID");
    let completion = completion_rx
        .recv()
        .expect("the builder publishes one startup observation");

    drop(
        runtime_rx
            .recv()
            .expect("the builder publishes one runtime receiver"),
    );
    let mut reply = Box::pin(reply);
    let mut context = Context::from_waker(Waker::noop());
    let Poll::Ready(Ok(Err(error))) = reply.as_mut().poll(&mut context) else {
        panic!("binding after receiver loss returns its selected startup terminal")
    };
    assert!(matches!(
        error.downcast_ref::<dreamvm_sched::ChildReadyError>(),
        Some(dreamvm_sched::ChildReadyError::ActivationFailed)
    ));

    drive_exact_close(&mut scheduler, &completion);
    assert_eq!(
        completion
            .selected_reason_atom()
            .expect("prebound close publishes one selected reason")
            .as_str(),
        "killed"
    );
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
    let replacement = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("prebound close returns the exact +P slot");
    scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
}

#[test]
fn one_selected_drain_consumes_the_complete_non_source_close_prefix() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(2),
    );
    let (first_receipt, first_receiver) = pending_child(&mut scheduler);
    let first_pid = first_receipt.pid().clone();
    let first_completion = first_receipt.test_startup_completion_observation();
    let (second_receipt, second_receiver) = pending_child(&mut scheduler);
    let second_pid = second_receipt.pid().clone();
    let second_completion = second_receipt.test_startup_completion_observation();

    let mut first_activation = Box::pin(first_receipt.activate());
    let mut second_activation = Box::pin(second_receipt.activate());
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(
        first_activation.as_mut().poll(&mut context),
        Poll::Pending
    ));
    assert!(matches!(
        second_activation.as_mut().poll(&mut context),
        Poll::Pending
    ));
    let _ = scheduler.run_one();

    // Both delivered activation claims are abandoned before either close is
    // drained. Their direct Kill requests form one non-Source FIFO prefix.
    drop(first_activation);
    drop(second_activation);
    drop(first_receiver);
    drop(second_receiver);
    let _ = scheduler.run_one();

    for completion in [&first_completion, &second_completion] {
        assert_eq!(
            completion
                .selected_retained_reason_atom()
                .expect("one drain consumes every non-Source close request")
                .as_str(),
            "killed"
        );
    }
    let terminal = scheduler.run();
    assert!(first_completion.is_completed());
    assert!(second_completion.is_completed());
    assert!(
        matches!(terminal, dreamvm_sched::RunResult::Drained),
        "the autonomous driver settles both selected closes: {terminal:?}"
    );
    assert!(!scheduler.test_contains_resident(&first_pid));
    assert!(!scheduler.test_contains_resident(&second_pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
}

#[test]
fn native_source_cutoff_retains_the_close_fifo_suffix() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = selected_scheduler();
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(2),
    );
    let (first_receipt, mut first_receiver) = pending_child(&mut scheduler);
    let first_pid = first_receipt.pid().clone();
    let first_completion = first_receipt.test_startup_completion_observation();
    let first_active = activate_child(&mut scheduler, first_receipt);
    let first_runtime = first_receiver
        .take_if_active()
        .expect("the first activation releases its runtime");

    let (second_receipt, mut second_receiver) = pending_child(&mut scheduler);
    let second_pid = second_receipt.pid().clone();
    let second_completion = second_receipt.test_startup_completion_observation();
    let second_active = activate_child(&mut scheduler, second_receipt);
    let second_runtime = second_receiver
        .take_if_active()
        .expect("the second activation releases its runtime");
    let first_close = first_runtime
        .fail_initialization_claim(dreamvm_node_substrate::SelectedNativeExitSource::kill())
        .expect("the first child accepts one selected source");
    let second_close = second_runtime
        .fail_initialization_claim(dreamvm_node_substrate::SelectedNativeExitSource::kill())
        .expect("the second child accepts one selected source");

    drop(first_active);
    drop(first_runtime);
    drop(first_receiver);
    drop(second_active);
    drop(second_runtime);
    drop(second_receiver);

    let first_result = scheduler.run_one();
    assert!(!first_completion.is_completed());
    assert!(
        !second_completion.is_completed(),
        "the source cutoff leaves the later Close request in its FIFO"
    );
    assert!(
        matches!(first_result, dreamvm_sched::RunResult::Drained),
        "the bounded Source cutoff may empty the resident lanes: {first_result:?}"
    );
    assert!(
        scheduler.has_runnable_work(),
        "the public work predicate retains the off-VM continuation"
    );
    let terminal = scheduler.run();
    assert!(
        first_completion.is_completed() && second_completion.is_completed(),
        "the autonomous driver drains both exact sources: {terminal:?}"
    );
    for close in [first_close, second_close] {
        assert_eq!(
            close
                .wait_reason_blocking()
                .expect("each source close publishes its exact reason")
                .as_portable_atom()
                .expect("kill materializes as one portable atom")
                .as_str(),
            "killed"
        );
    }
    assert!(!scheduler.test_contains_resident(&first_pid));
    assert!(!scheduler.test_contains_resident(&second_pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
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
    drop(active);
    drop(runtime_owner);
    drop(runtime);

    drive_exact_close(&mut scheduler, &completion);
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
    drop(active);
    drop(runtime_owner);
    drop(child_runtime);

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
