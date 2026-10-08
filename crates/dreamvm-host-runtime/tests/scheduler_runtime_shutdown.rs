//! Embedded shutdown command wiring and kernel-hook execution.

#![cfg(feature = "beam")]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_host_runtime::{
    SchedulerRuntime, SchedulerRuntimeError, SchedulerRuntimeService, SchedulerRuntimeStartError,
    ShutdownOutcome,
};
use dreamvm_ir::lower;
use dreamvm_sched::Scheduler;

static SHUTDOWN_HOOK_RAN: AtomicBool = AtomicBool::new(false);

#[dreamvm_bif_macro::bif(module = "embedded_shutdown_hook", name = "record", arity = 0)]
fn record_shutdown<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    SHUTDOWN_HOOK_RAN.store(true, Ordering::Release);
    call.return_atom(args, erly_symbols::Atom::known("ok"))
        .expect("shutdown instrumentation result installs")
}

#[test]
fn explicit_shutdown_runs_the_kernel_hook_before_joining() {
    SHUTDOWN_HOOK_RAN.store(false, Ordering::Release);

    let atoms = AtomTable::default();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(atoms, bifs.clone()).expect("qualified test VM clock");
    for bytes in [
        dreamvm_test_fixtures::fixture_bytes("otp/ets"),
        dreamvm_test_fixtures::fixture_bytes("embedded_shutdown_hook"),
    ] {
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse real shutdown fixture");
        let module = lower(&repr, &bifs).expect("lower real shutdown fixture");
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate shutdown fixture through its canonical module owner");
        scheduler.register_module(activated);
    }
    scheduler.init_otp_ac_tab_ets();

    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let setup = vm
        .node()
        .eval_selected_sources_blocking(
            "embedded_shutdown_hook",
            "setup",
            Vec::new(),
            Duration::from_secs(5),
        )
        .expect("real BEAM setup publishes the kernel shutdown environment row");
    assert_eq!(
        dreamvm_etf::owned_to_etf(setup).expect("project setup result"),
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
    );
    assert!(!SHUTDOWN_HOOK_RAN.load(Ordering::Acquire));
    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
    assert!(
        SHUTDOWN_HOOK_RAN.load(Ordering::Acquire),
        "SchedulerRuntime must apply kernel shutdown hooks before joining"
    );
}

struct RecordingService {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl SchedulerRuntimeService for RecordingService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        let mut events = self.events.lock().expect("events lock");
        if events.last() != Some(&"drive") {
            events.push("drive");
        }
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        self.events.lock().expect("events lock").push("begin");
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        self.events.lock().expect("events lock").push("finish");
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        self.events.lock().expect("events lock").push("abort");
    }
}

#[test]
fn scheduler_service_brackets_graceful_drain_and_aborts_on_drop() {
    let graceful_events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&graceful_events);
    let runtime = SchedulerRuntime::spawn_with_service(
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock"),
        move |_, _| {
            Ok::<_, std::convert::Infallible>(RecordingService {
                events: service_events,
            })
        },
    )
    .expect("service boot is infallible");
    assert_eq!(runtime.shutdown(), ShutdownOutcome::Drained);
    let events = graceful_events.lock().expect("events lock");
    let begin = events
        .iter()
        .position(|event| *event == "begin")
        .expect("begin event");
    let finish = events
        .iter()
        .position(|event| *event == "finish")
        .expect("finish event");
    let drain_drive = events
        .iter()
        .enumerate()
        .skip(begin + 1)
        .find_map(|(index, event)| (*event == "drive").then_some(index))
        .expect("service is driven while the scheduler drains");
    assert!(
        begin < drain_drive && drain_drive < finish,
        "service finishes only after the scheduler drain"
    );
    drop(events);

    let abort_events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&abort_events);
    let runtime = SchedulerRuntime::spawn_with_service(
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock"),
        move |_, _| {
            Ok::<_, std::convert::Infallible>(RecordingService {
                events: service_events,
            })
        },
    )
    .expect("service boot is infallible");
    drop(runtime);
    assert_eq!(
        abort_events.lock().expect("events lock").last(),
        Some(&"abort")
    );
}

#[test]
fn scheduler_service_boot_panic_is_a_typed_runtime_error() {
    let error = match SchedulerRuntime::spawn_with_service(
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock"),
        |_, _| -> Result<RecordingService, std::convert::Infallible> {
            panic!("injected scheduler service boot panic")
        },
    ) {
        Ok(runtime) => {
            drop(runtime);
            panic!("a panicking service factory unexpectedly started")
        }
        Err(error) => error,
    };

    assert!(matches!(
        error,
        SchedulerRuntimeStartError::Runtime(SchedulerRuntimeError::SchedulerBootPanicked)
    ));
}
