//! VM-local service composition through the `Vm` facade.

#![cfg(feature = "beam")]

use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    BeamBootStage, BootError, ProcessSpec, SchedulerRuntimeError, SchedulerRuntimeService,
    SchedulerTopology, SendError, ShutdownOutcome, SpawnError, Vm, VmConfig, runtime_assembly,
};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

type Events = Arc<Mutex<Vec<&'static str>>>;

fn serial_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn record(events: &Events, event: &'static str) {
    events.lock().expect("events lock").push(event);
}

fn wait_for(events: &Events, event: &'static str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !events.lock().expect("events lock").contains(&event) {
        assert!(Instant::now() < deadline, "timed out waiting for {event}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn expect_boot_error(result: Result<Vm, BootError>) -> BootError {
    match result {
        Ok(vm) => {
            drop(vm);
            panic!("service factory unexpectedly booted a VM");
        }
        Err(error) => error,
    }
}

#[cfg(target_os = "linux")]
fn scheduler_task_paths() -> Vec<std::path::PathBuf> {
    std::fs::read_dir("/proc/self/task")
        .expect("read Linux tasks")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = std::fs::read_to_string(path.join("comm")).ok()?;
            name.starts_with("dreamvm-sched").then_some(path)
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn wait_for_scheduler_rollback(baseline: &[std::path::PathBuf]) {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let leaked: Vec<_> = scheduler_task_paths()
            .into_iter()
            .filter(|task| !baseline.contains(task))
            .collect();
        if leaked.is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "failed boot left scheduler workers behind: {leaked:?}"
        );
        std::thread::yield_now();
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

struct RecordingService {
    events: Events,
}

impl Drop for RecordingService {
    fn drop(&mut self) {
        record(&self.events, "drop");
    }
}

impl SchedulerRuntimeService for RecordingService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        let mut events = self.events.lock().expect("events lock");
        if events.last() != Some(&"drive") {
            events.push("drive");
        }
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, "begin");
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        record(&self.events, "finish");
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, "abort");
    }
}

struct OrderedService {
    events: Events,
    drive_event: &'static str,
    begin_event: &'static str,
    finish_event: &'static str,
    abort_event: &'static str,
    drove: bool,
}

impl SchedulerRuntimeService for OrderedService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        if !self.drove {
            self.drove = true;
            record(&self.events, self.drive_event);
        }
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, self.begin_event);
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        record(&self.events, self.finish_event);
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, self.abort_event);
    }
}

fn event_position(events: &[&'static str], event: &'static str) -> usize {
    events
        .iter()
        .position(|candidate| *candidate == event)
        .unwrap_or_else(|| panic!("missing event {event:?} in {events:?}"))
}

struct WorkerAwareService {
    events: Events,
    role: &'static str,
    drove: bool,
}

struct PanickingWorkerFactoryService {
    events: Events,
}

impl SchedulerRuntimeService for PanickingWorkerFactoryService {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        record(&self.events, "worker-created");
        panic!("injected worker service construction panic");
    }

    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, "primary-abort");
    }
}

impl SchedulerRuntimeService for WorkerAwareService {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        record(&self.events, "worker-created");
        Some(Box::new(Self {
            events: Arc::clone(&self.events),
            role: "worker",
            drove: false,
        }))
    }

    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        if self.drove {
            return;
        }
        self.drove = true;
        record(
            &self.events,
            match self.role {
                "primary" => "primary-drive",
                "worker" => "worker-drive",
                _ => unreachable!("test service has only two roles"),
            },
        );
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(
            &self.events,
            match self.role {
                "primary" => "primary-begin",
                "worker" => "worker-begin",
                _ => unreachable!("test service has only two roles"),
            },
        );
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        record(
            &self.events,
            match self.role {
                "primary" => "primary-finish",
                "worker" => "worker-finish",
                _ => unreachable!("test service has only two roles"),
            },
        );
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        record(&self.events, "unexpected-abort");
    }
}

#[test]
fn topology_service_drives_each_worker_and_finishes_workers_before_coordinator() {
    let _serial = serial_test();
    let events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&events);
    let topology = SchedulerTopology::new(2).expect("two-worker topology");
    let config = VmConfig::new().scheduler_topology(topology);
    let config = runtime_assembly::attach_runtime_service(config, move |_, _| {
        Ok::<_, Infallible>(WorkerAwareService {
            events: Arc::clone(&service_events),
            role: "primary",
            drove: false,
        })
    });

    let vm = Vm::start_blocking(config).expect("worker-aware service boots");
    wait_for(&events, "primary-drive");
    wait_for(&events, "worker-drive");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let events = events.lock().expect("events lock");
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == "worker-created")
            .count(),
        1,
        "one service instance is created for the one sibling worker"
    );
    assert!(event_position(&events, "primary-begin") < event_position(&events, "worker-begin"));
    assert!(event_position(&events, "worker-finish") < event_position(&events, "primary-finish"));
    assert!(!events.contains(&"unexpected-abort"));
}

#[test]
fn timed_out_topology_shutdown_still_finishes_workers_before_coordinator() {
    let _serial = serial_test();
    let events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&events);
    let topology = SchedulerTopology::new(2).expect("two-worker topology");
    let config = VmConfig::new()
        .scheduler_topology(topology)
        .shutdown_timeout(Duration::ZERO);
    let config = runtime_assembly::attach_runtime_service(config, move |_, _| {
        Ok::<_, Infallible>(WorkerAwareService {
            events: Arc::clone(&service_events),
            role: "primary",
            drove: false,
        })
    });

    let vm = Vm::start_blocking(config).expect("worker-aware service boots");
    wait_for(&events, "worker-drive");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::TimedOut);

    let events = events.lock().expect("events lock");
    assert!(event_position(&events, "primary-begin") < event_position(&events, "worker-begin"));
    assert!(event_position(&events, "worker-finish") < event_position(&events, "primary-finish"));
    assert!(!events.contains(&"unexpected-abort"));
}

#[test]
fn worker_service_construction_panic_rolls_back_the_topology() {
    let _serial = serial_test();
    #[cfg(target_os = "linux")]
    let baseline = scheduler_task_paths();
    let events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&events);
    let topology = SchedulerTopology::new(2).expect("two-worker topology");
    let config = VmConfig::new().scheduler_topology(topology);
    let config = runtime_assembly::attach_runtime_service(config, move |_, _| {
        Ok::<_, Infallible>(PanickingWorkerFactoryService {
            events: Arc::clone(&service_events),
        })
    });

    let error = expect_boot_error(Vm::start_blocking(config));
    assert!(matches!(
        error,
        BootError::Runtime {
            source: SchedulerRuntimeError::SchedulerBootPanicked
        }
    ));
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["worker-created", "primary-abort"]
    );
    #[cfg(target_os = "linux")]
    wait_for_scheduler_rollback(&baseline);
}

#[test]
fn attached_services_start_and_drive_in_order_then_stop_in_reverse() {
    let _serial = serial_test();
    let events = Arc::new(Mutex::new(Vec::new()));

    let first_events = Arc::clone(&events);
    let config = runtime_assembly::attach_runtime_service(VmConfig::new(), move |_, _| {
        record(&first_events, "factory-a");
        Ok::<_, Infallible>(OrderedService {
            events: Arc::clone(&first_events),
            drive_event: "drive-a",
            begin_event: "begin-a",
            finish_event: "finish-a",
            abort_event: "abort-a",
            drove: false,
        })
    });
    let second_events = Arc::clone(&events);
    let config = runtime_assembly::attach_runtime_service(config, move |_, _| {
        record(&second_events, "factory-b");
        Ok::<_, Infallible>(OrderedService {
            events: Arc::clone(&second_events),
            drive_event: "drive-b",
            begin_event: "begin-b",
            finish_event: "finish-b",
            abort_event: "abort-b",
            drove: false,
        })
    });

    let vm = Vm::start_blocking(config).expect("multi-service VM boots");
    wait_for(&events, "drive-b");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let events = events.lock().expect("events lock");
    assert!(event_position(&events, "factory-a") < event_position(&events, "factory-b"));
    assert!(event_position(&events, "drive-a") < event_position(&events, "drive-b"));
    assert!(event_position(&events, "begin-b") < event_position(&events, "begin-a"));
    assert!(event_position(&events, "finish-b") < event_position(&events, "finish-a"));
    assert!(!events.contains(&"abort-a"));
    assert!(!events.contains(&"abort-b"));
}

#[test]
fn later_factory_failure_aborts_started_services_in_reverse() {
    let _serial = serial_test();
    let events = Arc::new(Mutex::new(Vec::new()));

    let first_events = Arc::clone(&events);
    let config = runtime_assembly::attach_runtime_service(VmConfig::new(), move |_, _| {
        record(&first_events, "factory-a");
        Ok::<_, Infallible>(OrderedService {
            events: Arc::clone(&first_events),
            drive_event: "drive-a",
            begin_event: "begin-a",
            finish_event: "finish-a",
            abort_event: "abort-a",
            drove: false,
        })
    });
    let second_events = Arc::clone(&events);
    let config = runtime_assembly::attach_runtime_service(
        config,
        move |_, _| -> Result<OrderedService, FactoryFailure> {
            record(&second_events, "factory-b");
            Err(FactoryFailure)
        },
    );

    let error = expect_boot_error(Vm::start_blocking(config));
    assert!(matches!(
        error,
        BootError::Beam(ref source) if source.stage() == BeamBootStage::RuntimeService
    ));
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["factory-a", "factory-b", "abort-a"]
    );
}

fn configured_service(handle: Option<tokio::runtime::Handle>, events: Events) -> VmConfig {
    let config = VmConfig::new().thread_ceiling(1);
    let config = runtime_assembly::attach_runtime_service(config, move |_, _| {
        record(&events, "factory");
        Ok::<_, Infallible>(RecordingService {
            events: Arc::clone(&events),
        })
    });
    match handle {
        Some(handle) => config.tokio_handle(handle),
        None => config,
    }
}

fn assert_thread_ceiling(vm: &Vm) {
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    vm.node()
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let _ = release_rx.recv();
                Ok(())
            })
            .registered(atom("first")),
        )
        .expect("first thread-home process starts");

    let overflow = vm.node().spawn_process_blocking(
        ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            Ok(())
        })
        .registered(atom("overflow")),
    );
    assert!(matches!(
        overflow,
        Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
    ));
    release_tx.send(()).expect("release first thread home");
}

fn assert_graceful(config: VmConfig, events: &Events) {
    let vm = Vm::start_blocking(config).expect("service-backed VM boots");
    wait_for(events, "drive");
    assert_thread_ceiling(&vm);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let events = events.lock().expect("events lock");
    let begin = events.iter().position(|event| *event == "begin").unwrap();
    let drain_drive = events
        .iter()
        .enumerate()
        .skip(begin + 1)
        .find_map(|(index, event)| (*event == "drive").then_some(index))
        .expect("service is driven during graceful drain");
    let finish = events.iter().position(|event| *event == "finish").unwrap();
    let drop = events.iter().position(|event| *event == "drop").unwrap();
    assert!(begin < drain_drive && drain_drive < finish && finish < drop);
    assert!(!events.contains(&"abort"));
}

fn assert_drop(config: VmConfig, events: &Events) {
    let vm = Vm::start_blocking(config).expect("service-backed VM boots");
    wait_for(events, "drive");
    drop(vm);

    let events = events.lock().expect("events lock");
    let abort = events.iter().position(|event| *event == "abort").unwrap();
    let drop = events.iter().position(|event| *event == "drop").unwrap();
    assert!(abort < drop);
    assert!(!events.contains(&"begin"));
    assert!(!events.contains(&"finish"));
}

#[test]
fn service_factory_composes_owned_and_lent_runtime_lifecycles() {
    let _serial = serial_test();

    let owned_graceful = Arc::new(Mutex::new(Vec::new()));
    assert_graceful(
        configured_service(None, Arc::clone(&owned_graceful)),
        &owned_graceful,
    );

    let owned_drop = Arc::new(Mutex::new(Vec::new()));
    assert_drop(
        configured_service(None, Arc::clone(&owned_drop)),
        &owned_drop,
    );

    let host_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("host runtime");

    let lent_graceful = Arc::new(Mutex::new(Vec::new()));
    assert_graceful(
        configured_service(
            Some(host_runtime.handle().clone()),
            Arc::clone(&lent_graceful),
        ),
        &lent_graceful,
    );

    let lent_drop = Arc::new(Mutex::new(Vec::new()));
    assert_drop(
        configured_service(Some(host_runtime.handle().clone()), Arc::clone(&lent_drop)),
        &lent_drop,
    );

    assert_eq!(
        host_runtime.block_on(async { tokio::spawn(async { 42 }).await.unwrap() }),
        42,
        "Vm never shuts down a lent runtime"
    );
}

struct PanickingService {
    trigger: Arc<AtomicBool>,
}

impl SchedulerRuntimeService for PanickingService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        if self.trigger.swap(false, Ordering::SeqCst) {
            panic!("injected scheduler service panic");
        }
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

#[test]
fn shutdown_distinguishes_a_scheduler_thread_panic() {
    let _serial = serial_test();
    let trigger = Arc::new(AtomicBool::new(false));
    let service_trigger = Arc::clone(&trigger);
    let config = runtime_assembly::attach_runtime_service(VmConfig::new(), move |_, _| {
        Ok::<_, Infallible>(PanickingService {
            trigger: Arc::clone(&service_trigger),
        })
    });
    let vm = Vm::start_blocking(config).expect("service-backed VM boots");
    let node = vm.node().clone();

    trigger.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match node.send_blocking(atom("panic_probe"), 1_u8) {
            Err(SendError::VmStopped) => break,
            Ok(()) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(()) => panic!("scheduler thread did not stop after the injected panic"),
            Err(other) => panic!("unexpected send failure while awaiting scheduler panic: {other}"),
        }
    }

    assert_eq!(
        vm.stop_blocking(),
        ShutdownOutcome::SchedulerPanicked,
        "the public shutdown outcome must not flatten a scheduler panic into an ordinary stop"
    );
}

#[test]
fn application_boot_failure_aborts_a_service_created_before_applications() {
    let _serial = serial_test();
    let events = Arc::new(Mutex::new(Vec::new()));
    let error = expect_boot_error(Vm::start_blocking(
        configured_service(None, Arc::clone(&events)).start_application("missing_application"),
    ));

    assert!(matches!(
        error,
        BootError::Beam(ref source) if source.stage() == BeamBootStage::KernelApplication
    ));
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["factory", "abort", "drop"],
        "the pre-application service is explicitly aborted when application boot fails"
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct PrimLoaderSeedAbortObserver {
    observed: Arc<AtomicBool>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SchedulerRuntimeService for PrimLoaderSeedAbortObserver {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }

    fn abort(self: Box<Self>, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        use dreamvm_term::Term;

        let atom = |name: &str| {
            Term::atom_indexed(
                scheduler
                    .atom_table()
                    .intern(name)
                    .expect("fixed boot atom"),
            )
        };
        let key = atom("erl_prim_loader");
        let expected = Term::tuple(vec![atom("efile"), atom("undefined")]);
        self.observed.store(
            scheduler.persistent_term_table().get(&key) == Some(expected),
            Ordering::SeqCst,
        );
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn application_boot_error_exposes_the_loader_seed_to_service_abort() {
    let _serial = serial_test();
    let observed = Arc::new(AtomicBool::new(false));
    let service_observed = Arc::clone(&observed);
    let config = runtime_assembly::attach_runtime_service(VmConfig::new(), move |_, _| {
        Ok::<_, Infallible>(PrimLoaderSeedAbortObserver {
            observed: Arc::clone(&service_observed),
        })
    })
    .start_application("missing_application");

    let error = expect_boot_error(Vm::start_blocking(config));
    assert!(matches!(
        error,
        BootError::Beam(ref source) if source.stage() == BeamBootStage::KernelApplication
    ));
    assert!(
        observed.load(Ordering::SeqCst),
        "the service abort owner must observe the eager loader seed"
    );
}

#[derive(Debug)]
struct FactoryFailure;

impl fmt::Display for FactoryFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("factory failed")
    }
}

impl Error for FactoryFailure {}

struct DropEvent {
    events: Events,
    event: &'static str,
}

impl Drop for DropEvent {
    fn drop(&mut self) {
        record(&self.events, self.event);
    }
}

#[cfg(target_os = "linux")]
fn current_task_path() -> std::path::PathBuf {
    std::fs::canonicalize("/proc/thread-self").expect("current Linux task path")
}

#[cfg(target_os = "linux")]
fn task_exited(task: &std::path::Path) -> bool {
    for _ in 0..200 {
        if !task.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn service_factory_failure_releases_owned_state_and_preserves_a_lent_runtime() {
    let _serial = serial_test();
    #[cfg(target_os = "linux")]
    let (owned_task_tx, owned_task_rx) = std::sync::mpsc::sync_channel(1);
    let unrelated = Vm::start_blocking(VmConfig::new()).expect("unrelated Vm boots");

    let owned_events = Arc::new(Mutex::new(Vec::new()));
    let factory_events = Arc::clone(&owned_events);
    let error = expect_boot_error(Vm::start_blocking(
        runtime_assembly::attach_runtime_service(
            VmConfig::new(),
            move |_, _| -> Result<RecordingService, FactoryFailure> {
                record(&factory_events, "factory");
                #[cfg(target_os = "linux")]
                owned_task_tx
                    .send(current_task_path())
                    .expect("test receives the failed boot's scheduler task");
                let _factory_resource = DropEvent {
                    events: Arc::clone(&factory_events),
                    event: "factory-resource-drop",
                };
                let (started_tx, started_rx) = std::sync::mpsc::sync_channel(1);
                let task_events = Arc::clone(&factory_events);
                tokio::runtime::Handle::current().spawn(async move {
                    let _task_resource = DropEvent {
                        events: task_events,
                        event: "runtime-task-drop",
                    };
                    started_tx.send(()).expect("factory awaits task start");
                    std::future::pending::<()>().await;
                });
                started_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("owned runtime task starts");
                Err(FactoryFailure)
            },
        ),
    ));
    match error {
        BootError::Beam(source) if source.stage() == BeamBootStage::RuntimeService => assert!(
            source
                .as_runtime_service_source()
                .and_then(|source| source.downcast_ref::<FactoryFailure>())
                .is_some()
        ),
        other => panic!("expected runtime-service boot error, got {other}"),
    }
    wait_for(&owned_events, "factory-resource-drop");
    wait_for(&owned_events, "runtime-task-drop");

    #[cfg(target_os = "linux")]
    assert!(
        task_exited(
            &owned_task_rx
                .recv()
                .expect("factory reported its scheduler task")
        ),
        "failed owned boot joined its own scheduler thread"
    );

    unrelated
        .node()
        .memory_stats_blocking()
        .expect("an unrelated VM stays live during failed boot cleanup");
    assert_eq!(unrelated.stop_blocking(), ShutdownOutcome::Drained);

    let host_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("host runtime");
    let lent_events = Arc::new(Mutex::new(Vec::new()));
    let factory_events = Arc::clone(&lent_events);
    #[cfg(target_os = "linux")]
    let (lent_task_tx, lent_task_rx) = std::sync::mpsc::sync_channel(1);
    let config = VmConfig::new().tokio_handle(host_runtime.handle().clone());
    let error = expect_boot_error(Vm::start_blocking(
        runtime_assembly::attach_runtime_service(
            config,
            move |_, _| -> Result<RecordingService, FactoryFailure> {
                record(&factory_events, "factory");
                #[cfg(target_os = "linux")]
                lent_task_tx
                    .send(current_task_path())
                    .expect("test receives the failed boot's scheduler task");
                let _factory_resource = DropEvent {
                    events: Arc::clone(&factory_events),
                    event: "factory-resource-drop",
                };
                Err(FactoryFailure)
            },
        ),
    ));
    match error {
        BootError::Beam(source) if source.stage() == BeamBootStage::RuntimeService => assert!(
            source
                .as_runtime_service_source()
                .and_then(|source| source.downcast_ref::<FactoryFailure>())
                .is_some()
        ),
        other => panic!("expected runtime-service boot error, got {other}"),
    }
    wait_for(&lent_events, "factory-resource-drop");

    #[cfg(target_os = "linux")]
    assert!(
        task_exited(
            &lent_task_rx
                .recv()
                .expect("factory reported its scheduler task")
        ),
        "failed lent boot joined its own scheduler thread"
    );
    assert_eq!(
        host_runtime.block_on(async { tokio::spawn(async { 42 }).await.unwrap() }),
        42,
        "failed Vm boot never shuts down a lent runtime"
    );
}
