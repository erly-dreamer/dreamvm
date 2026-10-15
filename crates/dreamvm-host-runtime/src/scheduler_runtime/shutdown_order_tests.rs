use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid};

use super::{
    DEFAULT_SHUTDOWN_TIMEOUT, SchedulerRuntime, SchedulerRuntimeService, ShutdownOutcome,
    ShutdownRequest,
};

static PENDING_WORK_RAN: AtomicBool = AtomicBool::new(false);
static BEGIN_SHUTDOWN_SAW_PENDING_WORK: AtomicBool = AtomicBool::new(false);

struct BlockingSpawnService {
    module: Option<DreamModule>,
    function: AtomIndex,
    observer: Pid,
    spawned_tx: Option<SyncSender<()>>,
    release_rx: Receiver<()>,
}

impl SchedulerRuntimeService for BlockingSpawnService {
    fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        let Some(module) = self.module.take() else {
            return;
        };
        let entry = scheduler
            .prepare_selected_direct_entry(
                self.function.clone(),
                &[
                    erly_etf::Term::Pid(self.observer.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("pending_work_ran")),
                ],
            )
            .expect("the committed send fixture admits its exact arguments");
        scheduler.spawn(module, entry, SpawnOpts::default());
        self.spawned_tx
            .take()
            .expect("first drive owns the notification")
            .send(())
            .expect("test waits for pending work");
        self.release_rx
            .recv()
            .expect("test releases the scheduler thread");
    }

    fn begin_shutdown(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        let delivered = scheduler
            .test_with_resident(&self.observer, |process| process.inbox.message_len())
            .expect("observer remains resident")
            == 1;
        PENDING_WORK_RAN.store(delivered, Ordering::Release);
        BEGIN_SHUTDOWN_SAW_PENDING_WORK.store(delivered, Ordering::Release);
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

fn pending_work_module(atoms: &AtomTable, bifs: &BifTable) -> (DreamModule, AtomIndex) {
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .expect("committed send fixture parses");
    let module = dreamvm_ir::lower(&beam, bifs).expect("committed send fixture lowers");
    (module, atoms.intern("bang").expect("entry function"))
}

#[test]
fn shutdown_settles_runnable_work_before_beginning_service_teardown() {
    PENDING_WORK_RAN.store(false, Ordering::Release);
    BEGIN_SHUTDOWN_SAW_PENDING_WORK.store(false, Ordering::Release);

    let atoms = AtomTable::default();
    let bifs = BifTable::new();
    let (module, function) = pending_work_module(&atoms, &bifs);
    let scheduler = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
    let (spawned_tx, spawned_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let mut runtime = SchedulerRuntime::spawn_with_service(scheduler, move |scheduler, _| {
        let observer = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("observer resident capacity");
        scheduler
            .test_with_resident_mut_rescheduled(&observer, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("observer remains resident");
        Ok::<_, std::convert::Infallible>(BlockingSpawnService {
            module: Some(module),
            function,
            observer,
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

#[derive(dreamvm_nif::Encode, dreamvm_nif::Decode, dreamvm_messaging::Request)]
#[term(tuple)]
#[reply(u64)]
struct RetirementWait;

struct RetirementRelease(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl Drop for RetirementRelease {
    fn drop(&mut self) {
        let (released, changed) = &*self.0;
        *released.lock().unwrap() = true;
        changed.notify_all();
    }
}

struct RetiringService {
    release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    retired: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for RetiringService {
    fn drop(&mut self) {
        let (released, changed) = &*self.release;
        let mut released = released.lock().unwrap();
        while !*released {
            released = changed.wait(released).unwrap();
        }
        self.retired.fetch_add(1, Ordering::SeqCst);
    }
}

impl crate::TypedGenServer for RetiringService {
    type Calls = RetirementWait;
    type Cast = crate::NoMessage;
    type Info = crate::NoMessage;
}

impl crate::HandleCall<RetirementWait> for RetiringService {
    fn handle_call(
        &mut self,
        _: RetirementWait,
        _: &mut crate::ServiceContext<'_>,
    ) -> crate::TypedCallReply<u64, Self> {
        crate::TypedCallReply::<_, Self>::apply(
            erly_symbols::Atom::known("convergence_apply_identity"),
            erly_symbols::Atom::known("receiving_fun"),
            vec![],
            |_, result, _| {
                crate::TypedCallReply::<_, Self>::apply_fun(result.unwrap(), vec![], |_, _, _| {
                    crate::TypedCallReply::Reply(0)
                })
            },
        )
    }
}

fn blocked_service_retirement_is_not_drained(lent: bool) {
    const TEST_TIMEOUT: Duration = Duration::from_secs(5);
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let module = dreamvm_ir::lower(
        &dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "convergence_apply_identity",
        ))
        .unwrap(),
        &BifTable::new(),
    )
    .unwrap();
    scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .unwrap();
    let lent_runtime = lent.then(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    });
    let mut runtime = match &lent_runtime {
        Some(lent) => SchedulerRuntime::spawn_with_handle(scheduler, lent.handle().clone()),
        None => SchedulerRuntime::spawn(scheduler),
    }
    .unwrap();
    let release = RetirementRelease(std::sync::Arc::new((
        std::sync::Mutex::new(false),
        std::sync::Condvar::new(),
    )));
    let retired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let service = runtime
        .node()
        .spawn_service_blocking(crate::ServiceSpec::typed({
            let release = release.0.clone();
            let retired = retired.clone();
            move || RetiringService {
                release: release.clone(),
                retired: retired.clone(),
            }
        }))
        .unwrap();
    let caller = service.clone();
    let calling = std::thread::spawn(move || caller.call_blocking(RetirementWait, TEST_TIMEOUT));
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        let summary = service.summary_blocking().unwrap().unwrap();
        if summary.status == "waiting" && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "original applied receive did not start"
        );
        std::thread::yield_now();
    }
    // The original state's destructor cannot complete before this release.
    // The stop outcome must expose that pending retirement, even on a lent executor.
    let outcome = runtime.shutdown_with_timeout(Some(Duration::from_millis(100)));
    let retired_at_stop = retired.load(Ordering::SeqCst);
    drop(release);
    assert!(calling.join().unwrap().is_err());
    assert_eq!(retired_at_stop, 0);
    assert_eq!(outcome, ShutdownOutcome::TimedOut);
}

#[test]
fn owned_runtime_cannot_report_drained_before_original_service_retirement() {
    blocked_service_retirement_is_not_drained(false);
}

#[test]
fn lent_runtime_cannot_report_drained_before_original_service_retirement() {
    blocked_service_retirement_is_not_drained(true);
}

#[test]
fn lent_runtime_cannot_report_drained_before_active_initializer_retirement() {
    let scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let lent = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut runtime =
        SchedulerRuntime::spawn_with_handle(scheduler, lent.handle().clone()).unwrap();
    let release = RetirementRelease(std::sync::Arc::new((
        std::sync::Mutex::new(false),
        std::sync::Condvar::new(),
    )));
    let retired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (entered, initialized) = std::sync::mpsc::sync_channel(1);
    let spec = crate::ServiceSpec::typed_async({
        let release = release.0.clone();
        let retired = retired.clone();
        move |_| {
            let state = RetiringService {
                release: release.clone(),
                retired: retired.clone(),
            };
            let entered = entered.clone();
            Box::pin(async move {
                entered.send(()).unwrap();
                std::future::pending::<()>().await;
                state
            })
        }
    });
    let node = runtime.node().clone();
    let starting = std::thread::spawn(move || node.spawn_service_blocking(spec));
    initialized.recv_timeout(Duration::from_secs(5)).unwrap();
    let outcome = runtime.shutdown_with_timeout(Some(Duration::from_millis(100)));
    let retired_at_stop = retired.load(Ordering::SeqCst);
    drop(release);
    assert!(starting.join().unwrap().is_err());
    assert_eq!(retired_at_stop, 0);
    assert_eq!(outcome, ShutdownOutcome::TimedOut);
}
