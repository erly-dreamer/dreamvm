//! Embedded shutdown command wiring and kernel-hook execution.

#![cfg(feature = "beam")]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_host_runtime::{
    SchedulerRuntime, SchedulerRuntimeError, SchedulerRuntimeService, SchedulerRuntimeStartError,
    ShutdownOutcome,
};
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_sched::Scheduler;
use dreamvm_term::Term;

static SHUTDOWN_HOOK_RAN: AtomicBool = AtomicBool::new(false);

fn record_shutdown(_args: &[Term]) -> NativeOutcome {
    SHUTDOWN_HOOK_RAN.store(true, Ordering::Release);
    NativeOutcome::Return(Term::atom(erly_symbols::Atom::known("ok")))
}

#[test]
fn explicit_shutdown_runs_the_kernel_hook_before_joining() {
    SHUTDOWN_HOOK_RAN.store(false, Ordering::Release);

    let atoms = AtomTable::default();
    let mut bifs = BifTable::new();
    bifs.extend_entries([dreamvm_error::BifRegistration::manual(
        "embedded_shutdown_hook",
        "record",
        0,
        1,
        record_shutdown as dreamvm_error::BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )]);
    let record_bif = bifs
        .lookup("embedded_shutdown_hook", "record", 0)
        .expect("test BIF is registered");
    let mut scheduler = Scheduler::new(atoms, bifs);

    let canonical = ["embedded_shutdown_hook", "run", "record"]
        .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec())
        .expect("build shutdown-hook portable atom image");
    let [module_atom, run_atom, record_atom] = &canonical;
    let module_locus = atom_image.locus_of(module_atom).expect("module locus");
    let run_locus = atom_image.locus_of(run_atom).expect("run locus");
    let record_locus = atom_image.locus_of(record_atom).expect("record locus");
    let module_name = scheduler
        .atom_table()
        .intern(module_atom.as_str())
        .expect("intern module");
    let run = scheduler
        .atom_table()
        .intern(run_atom.as_str())
        .expect("intern run");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc::new(module_locus, record_locus, 0).with_bif_ref(record_bif),
        },
        Instruction::Return,
    ];
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![FunctionIr {
            name: run_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let activated = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate shutdown hook through the canonical module owner");
    scheduler.register_module(activated);

    scheduler.init_otp_ac_tab_ets();
    let atoms = scheduler.arc_atom_table();
    let caller = scheduler.test_resident_pids().into_iter().next().unwrap();
    let row_key = Term::tuple3(
        Term::atom_indexed(atoms.intern("env").unwrap()),
        Term::atom_indexed(atoms.intern("kernel").unwrap()),
        Term::atom_indexed(atoms.intern("shutdown_func").unwrap()),
    );
    let value = Term::tuple2(Term::atom_indexed(module_name), Term::atom_indexed(run));
    scheduler
        .ets_registry()
        .read()
        .unwrap()
        .insert(
            &Term::atom_indexed(atoms.intern("ac_tab").unwrap()),
            &caller,
            Term::tuple2(row_key, value),
        )
        .unwrap();

    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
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
        Scheduler::new(AtomTable::default(), BifTable::new()),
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
        Scheduler::new(AtomTable::default(), BifTable::new()),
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
        Scheduler::new(AtomTable::default(), BifTable::new()),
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
