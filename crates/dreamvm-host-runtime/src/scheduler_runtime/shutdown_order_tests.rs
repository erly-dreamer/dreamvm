use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{AtomIndex, Term};

use super::{
    DEFAULT_SHUTDOWN_TIMEOUT, SchedulerRuntime, SchedulerRuntimeService, ShutdownOutcome,
    ShutdownRequest,
};

static PENDING_WORK_RAN: AtomicBool = AtomicBool::new(false);
static BEGIN_SHUTDOWN_SAW_PENDING_WORK: AtomicBool = AtomicBool::new(false);

fn record_pending_work(_args: &[Term]) -> NativeOutcome {
    PENDING_WORK_RAN.store(true, Ordering::Release);
    NativeOutcome::Return(Term::atom(erly_symbols::Atom::known("ok")))
}

struct BlockingSpawnService {
    module: Option<DreamModule>,
    function: AtomIndex,
    spawned_tx: Option<SyncSender<()>>,
    release_rx: Receiver<()>,
}

impl SchedulerRuntimeService for BlockingSpawnService {
    fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        let Some(module) = self.module.take() else {
            return;
        };
        scheduler.spawn(
            module,
            EntryPoint {
                function: self.function.clone(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        self.spawned_tx
            .take()
            .expect("first drive owns the notification")
            .send(())
            .expect("test waits for pending work");
        self.release_rx
            .recv()
            .expect("test releases the scheduler thread");
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        BEGIN_SHUTDOWN_SAW_PENDING_WORK
            .store(PENDING_WORK_RAN.load(Ordering::Acquire), Ordering::Release);
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

fn pending_work_module(atoms: &AtomTable, bifs: &BifTable) -> (DreamModule, AtomIndex) {
    let canonical = ["shutdown_pending_work", "run", "record"]
        .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec())
        .expect("build pending-work portable atom image");
    let [module_atom, run_atom, record_atom] = &canonical;
    let module = atom_image.locus_of(module_atom).expect("module locus");
    let run_locus = atom_image.locus_of(run_atom).expect("run locus");
    let record = atom_image.locus_of(record_atom).expect("record locus");
    let run = atoms.intern("run").expect("intern function");
    let record_bif = bifs
        .lookup("shutdown_pending_work", "record", 0)
        .expect("test BIF is registered");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc::new(module.clone(), record, 0).with_bif_ref(record_bif),
        },
        Instruction::Return,
    ];
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    (
        DreamModule::with_defaults(
            atom_image,
            module,
            vec![FunctionIr {
                name: run_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            labels,
        ),
        run,
    )
}

#[test]
fn shutdown_settles_runnable_work_before_beginning_service_teardown() {
    PENDING_WORK_RAN.store(false, Ordering::Release);
    BEGIN_SHUTDOWN_SAW_PENDING_WORK.store(false, Ordering::Release);

    let atoms = AtomTable::default();
    let mut bifs = BifTable::new();
    bifs.extend_entries([dreamvm_error::BifRegistration::manual(
        "shutdown_pending_work",
        "record",
        0,
        1,
        record_pending_work as dreamvm_error::BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )]);
    let (module, function) = pending_work_module(&atoms, &bifs);
    let scheduler = Scheduler::new(atoms, bifs);
    let (spawned_tx, spawned_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let mut runtime = SchedulerRuntime::spawn_with_service(scheduler, move |_, _| {
        Ok::<_, std::convert::Infallible>(BlockingSpawnService {
            module: Some(module),
            function,
            spawned_tx: Some(spawned_tx),
            release_rx,
        })
    })
    .expect("service boot is infallible");

    if let Err(error) = spawned_rx.recv_timeout(Duration::from_secs(1)) {
        let _ = release_tx.send(());
        drop(runtime);
        panic!("service did not leave ordinary VM work runnable: {error}");
    }

    // Queue shutdown while the service holds the scheduler thread. Releasing
    // it afterwards makes the ordering deterministic: the next scheduler
    // action sees the shutdown control request with ordinary work still queued.
    let thread = runtime.thread.take().expect("scheduler thread is running");
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    let queued = runtime.shutdown_tx.send(ShutdownRequest {
        started: Instant::now(),
        timeout: Some(DEFAULT_SHUTDOWN_TIMEOUT),
        reply: reply_tx,
    });
    release_tx.send(()).expect("release scheduler service");
    queued.expect("scheduler accepts shutdown");

    assert_eq!(
        reply_rx.recv().expect("scheduler reports shutdown"),
        ShutdownOutcome::Drained
    );
    thread.join().expect("scheduler thread joins");
    runtime.release_runtime();
    assert!(PENDING_WORK_RAN.load(Ordering::Acquire));
    assert!(
        BEGIN_SHUTDOWN_SAW_PENDING_WORK.load(Ordering::Acquire),
        "shutdown control must not overtake already-runnable VM work"
    );
}
