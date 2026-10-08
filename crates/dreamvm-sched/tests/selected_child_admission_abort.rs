//! Selected child-admission rollback through one owned owner-exit reason.

#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
};
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture};
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ChildAdmissionError, ChildConfig, ChildFactoryPanic, ChildPlan, Scheduler, SpawnChildRequest,
    TestStartupCompletionObservation,
};
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;

struct ExitProbe {
    drops: Arc<AtomicUsize>,
}

impl RustProcess for ExitProbe {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

impl Drop for ExitProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

struct PanicDropProbe {
    drops: Arc<AtomicUsize>,
}

struct FiberDropProbe(Arc<AtomicUsize>);

impl Drop for FiberDropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl RustProcess for PanicDropProbe {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

impl Drop for PanicDropProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        panic!("selected admission holder drop panic");
    }
}

fn selected_bif_table() -> BifTable {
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
    bif_table
}

fn observed_probe() -> (ExitProbe, Arc<AtomicUsize>) {
    let drops = Arc::new(AtomicUsize::new(0));
    (
        ExitProbe {
            drops: Arc::clone(&drops),
        },
        drops,
    )
}

fn assert_exact_system_limit(observation: &TestStartupCompletionObservation) {
    assert_eq!(
        observation
            .selected_reason_atom()
            .as_ref()
            .map(Atom::as_str),
        Some("system_limit"),
        "the exact startup ticket retains the canonical admission-abort reason"
    );
}

fn drive_admission_close(
    scheduler: &mut Scheduler,
    baseline: usize,
    observation: &TestStartupCompletionObservation,
) {
    let mut last = None;
    for _ in 0..128 {
        if scheduler.test_resident_count() == baseline && observation.is_completed() {
            return;
        }
        last = Some(scheduler.run_one());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!(
        "selected admission rollback reaches one bounded exact close: last={last:?}, residents={}, completed={}",
        scheduler.test_resident_count(),
        observation.is_completed(),
    );
}

#[test]
fn postpublication_atom_limit_closes_with_owned_system_limit() {
    const CAP: u32 = 5_000;
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler =
        Scheduler::new(AtomTable::new(CAP), selected_bif_table()).expect("qualified test VM clock");
    scheduler
        .atom_table()
        .intern("system_limit")
        .expect("the canonical rollback atom fits before saturation");
    let mut suffix = 0u32;
    while scheduler.atom_table().len() < CAP {
        scheduler
            .atom_table()
            .intern(&format!("selected_child_abort_cap_filler_{suffix}"))
            .expect("the fixture fills the atom table to its cap");
        suffix += 1;
    }
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let (probe, drops) = observed_probe();
    let (observation_tx, observation_rx) = mpsc::channel();
    let registration = Atom::from_utf8(b"selected_unadmitted_child").expect("test atom");
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, _runtime| {
            let result = admission.seat_rust_process(
                probe,
                ChildConfig::new("selected-atom-limit-child").registered(registration),
            );
            observation_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("postpublication rejection retains its exact ticket"),
                )
                .expect("the fixture retains the startup observation");
            result
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the scheduler retains admission ingress");

    let _ = scheduler.run_one();
    let error = reply
        .recv()
        .expect("the scheduler returns one typed result")
        .expect_err("the full atom table rejects postpublication configuration");
    assert!(matches!(
        error.downcast_ref::<ChildAdmissionError>(),
        Some(ChildAdmissionError::AtomLimit)
    ));
    let observation = observation_rx
        .recv()
        .expect("the builder exposes the exact startup observation");
    drive_admission_close(&mut scheduler, baseline, &observation);
    assert_exact_system_limit(&observation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(scheduler.test_resident_count(), baseline);

    let replacement = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("exact rollback returns its sole +P slot");
    scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
}

#[test]
fn builder_failure_refusal_retries_exact_ticket_reason_name_and_host_once() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let registration = Atom::from_utf8(b"selected_failed_registered_child").expect("test atom");
    let registered = scheduler
        .atom_table()
        .intern(registration.as_str())
        .expect("the registered name fits the atom table");
    let (probe, drops) = observed_probe();
    let (pid_tx, pid_rx) = mpsc::channel();
    let (observation_tx, observation_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, _runtime| {
            let seat = admission.seat_rust_process(
                probe,
                ChildConfig::new("selected-builder-failure-child").registered(registration),
            )?;
            pid_tx
                .send(seat.pid().clone())
                .expect("the fixture retains the published child identity");
            observation_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("one seated child retains its exact ticket"),
                )
                .expect("the fixture retains the startup observation");
            Err(Box::new(std::io::Error::other(
                "selected builder failure after seating",
            )))
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the scheduler retains admission ingress");

    scheduler.test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    let mut refusal_last = None;
    for _ in 0..128 {
        refusal_last = Some(scheduler.run_one());
        if !scheduler.test_selected_owner_exit_monitor_tag_reservation_failure_pending() {
            break;
        }
    }
    assert!(
        !scheduler.test_selected_owner_exit_monitor_tag_reservation_failure_pending(),
        "admission abort reaches the injected owner-exit reservation refusal: {refusal_last:?}"
    );
    let pid = pid_rx
        .recv()
        .expect("the builder exposes its exact published child");
    let generation = scheduler
        .test_resident_generation(&pid)
        .expect("the refused admission retains one current generation");
    let error = reply
        .recv()
        .expect("the scheduler returns one builder result")
        .expect_err("the builder rejects after publication");
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(ToString::to_string),
        Some("selected builder failure after seating".to_owned()),
        "the caller-facing builder error remains unchanged"
    );
    let observation = observation_rx
        .recv()
        .expect("the builder exposes the exact startup observation");
    assert!(
        !observation.is_completed(),
        "storage refusal cannot publish the retained startup terminal"
    );
    assert_eq!(
        scheduler.test_resident_generation(&pid),
        Some(generation),
        "storage refusal retains the exact resident generation"
    );
    assert!(scheduler.test_contains_resident(&pid));
    assert_eq!(
        observation
            .selected_retained_reason_atom()
            .as_ref()
            .map(Atom::as_str),
        Some("system_limit"),
        "the refused preparation retains the same canonical owned reason"
    );
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "holder reprojection retires the exact Rust host once before lower preparation"
    );
    assert_eq!(
        scheduler.process_services().whereis_name(&registered),
        Some(dreamvm_process::RegName::Pid(pid.clone())),
        "storage refusal retains the exact registered-name cleanup baton"
    );
    drive_admission_close(&mut scheduler, baseline, &observation);
    assert_exact_system_limit(&observation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(scheduler.test_resident_count(), baseline);
    assert_eq!(
        scheduler.process_services().whereis_name(&registered),
        None,
        "rollback retires the registered name with the exact resident"
    );
    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    assert!(observation.is_completed());
    assert!(!scheduler.test_contains_resident(&pid));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn occupied_name_preserves_owner_and_closes_rejected_generation() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
    let occupant = scheduler
        .try_test_admit_resident(SpawnOpts::default())
        .expect("the fixture seats the existing name owner");
    let registration = Atom::from_utf8(b"selected_occupied_child_name").expect("test atom");
    let registered = scheduler
        .atom_table()
        .intern(registration.as_str())
        .expect("the occupied name fits the atom table");
    scheduler
        .test_with_resident_ops(|residents| {
            residents.register_name(registered.clone(), occupant.clone())
        })
        .expect("the fixture publishes one existing name owner");
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let (probe, drops) = observed_probe();
    let (observation_tx, observation_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, _runtime| {
            let result = admission.seat_rust_process(
                probe,
                ChildConfig::new("selected-occupied-name-child").registered(registration),
            );
            observation_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("name refusal follows resident publication"),
                )
                .expect("the fixture retains the startup observation");
            result
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the scheduler retains admission ingress");

    let _ = scheduler.run_one();
    let error = reply
        .recv()
        .expect("the scheduler returns one typed result")
        .expect_err("the occupied name rejects postpublication configuration");
    assert!(matches!(
        error.downcast_ref::<ChildAdmissionError>(),
        Some(ChildAdmissionError::Name { .. })
    ));
    let observation = observation_rx
        .recv()
        .expect("the builder exposes the exact startup observation");
    drive_admission_close(&mut scheduler, baseline, &observation);
    assert_exact_system_limit(&observation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(
        scheduler
            .process_services()
            .whereis_name(&registered)
            .is_some(),
        "failed admission cannot retire the existing name owner"
    );
    scheduler.terminate_process(&occupant, dreamvm_process::ExitReason::Kill);
}

#[test]
fn builder_panic_survives_panicking_holder_cleanup() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let process_drops = Arc::clone(&drops);
    let (observation_tx, observation_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, _runtime| {
            let _seat = admission.seat_rust_process(
                PanicDropProbe {
                    drops: process_drops,
                },
                ChildConfig::new("selected-panicking-builder-child"),
            )?;
            observation_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("one seated child retains its exact ticket"),
                )
                .expect("the fixture retains the startup observation");
            panic!("selected child builder panic");
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the scheduler retains admission ingress");

    let _ = scheduler.run_one();
    let error = reply
        .recv()
        .expect("the scheduler returns one typed result")
        .expect_err("the builder panic rejects admission");
    assert_eq!(
        error
            .downcast_ref::<ChildFactoryPanic>()
            .map(|panic| panic.message()),
        Some("selected child builder panic"),
        "holder cleanup cannot replace the typed builder panic"
    );
    let observation = observation_rx
        .recv()
        .expect("the builder exposes the exact startup observation");
    drive_admission_close(&mut scheduler, baseline, &observation);
    assert_exact_system_limit(&observation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fiber_builder_failure_closes_the_same_exact_startup_ticket() {
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");
    let _runtime_context = runtime.enter();
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
    let baseline = scheduler.test_resident_count();
    scheduler.set_max_processes(
        u32::try_from(baseline)
            .expect("the resident count fits +P")
            .saturating_add(1),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let fiber_drop = FiberDropProbe(Arc::clone(&drops));
    let (observation_tx, observation_rx) = mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, _runtime| {
            let fiber = FiberFuture::from_body(
                FiberBuild {
                    label: "selected-admission-abort-fiber".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                move |_fiber| {
                    let _fiber_drop = fiber_drop;
                    panic!("an unaccepted fiber must never execute");
                },
            )
            .expect("the fixture allocates one bounded fiber stack");
            let _seat =
                admission.seat_fiber(fiber, ChildConfig::new("selected-fiber-builder-failure"))?;
            observation_tx
                .send(
                    admission
                        .test_staged_startup_completion_observation()
                        .expect("one seated fiber retains its exact ticket"),
                )
                .expect("the fixture retains the startup observation");
            Err(Box::new(std::io::Error::other(
                "selected fiber builder failure after seating",
            )))
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the scheduler retains admission ingress");

    let _ = scheduler.run_one();
    let error = reply
        .recv()
        .expect("the scheduler returns one typed result")
        .expect_err("the fiber builder rejects after publication");
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(ToString::to_string),
        Some("selected fiber builder failure after seating".to_owned())
    );
    let observation = observation_rx
        .recv()
        .expect("the builder exposes the exact startup observation");
    drive_admission_close(&mut scheduler, baseline, &observation);
    assert_exact_system_limit(&observation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
