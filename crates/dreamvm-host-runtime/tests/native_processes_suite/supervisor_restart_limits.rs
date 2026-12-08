//! A Rust supervisor gives up as OTP's `supervisor.erl` does: a failed restart
//! counts against the restart intensity (`restart/2` calls `add_restart/1`
//! before every attempt), and `auto_shutdown` stops the surviving children in
//! reverse start order before the supervisor exits with `shutdown`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::{
    AutoShutdown, Child, Delivery, DownObject, Node, ProcessExit, ProcessHandle, ProcessSpec,
    RestartType, Shutdown, ShutdownOutcome, SupervisorChild, SupervisorChildStatus, SupervisorSpec,
    Vm, VmConfig, atom,
};
use dreamvm_nif::Request;
use dreamvm_nif::core_codec::{BeamEncode, CoreEncodeError, OwnedTerm, TermSink};
use erly_symbols::Pid;

const TIMEOUT: Duration = Duration::from_secs(5);

/// A worker that returns normally when it receives `stop`.
fn stoppable(id: &str) -> Child {
    Child::process(atom(id), || {
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
                if matches!(delivery, Delivery::Info(ref t) if t.as_atom() == Some(atom("stop"))) {
                    break;
                }
            }
            Ok(())
        })
    })
}

/// Reports every monitored process's `DOWN`, in arrival order. Returns once
/// the monitors are in place: they are queued with the observer's sends, so a
/// marker sent to itself arrives after every monitor has reached its target.
fn observe(node: &Node, targets: &[&ProcessHandle]) -> mpsc::Receiver<(Pid, Option<String>)> {
    let pids: Vec<Pid> = targets.iter().map(|handle| handle.pid()).collect();
    let (tx, rx) = mpsc::channel();
    let (armed_tx, armed_rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        for pid in &pids {
            ctx.monitor(pid).expect("monitor a local pid");
        }
        ctx.send(ctx.self_pid(), atom("armed"))
            .expect("send the marker to itself");
        while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
            match delivery {
                Delivery::Info(ref t) if t.as_atom() == Some(atom("armed")) => {
                    let _ = armed_tx.send(());
                }
                Delivery::Down {
                    object: DownObject::Pid(pid),
                    reason_atom,
                    ..
                } => {
                    let _ = tx.send((pid, reason_atom));
                }
                _ => {}
            }
        }
        Ok(())
    }))
    .expect("observer starts");
    armed_rx
        .recv_timeout(TIMEOUT)
        .expect("the observer's monitors are in place");
    rx
}

/// Collects `count` `DOWN`s by pid. Monitor signals from different processes
/// have no defined order, so the reasons are compared without one.
fn reasons(
    downs: &mpsc::Receiver<(Pid, Option<String>)>,
    count: usize,
) -> HashMap<Pid, Option<String>> {
    (0..count)
        .map(|_| downs.recv_timeout(TIMEOUT).expect("DOWN"))
        .collect()
}

fn shutdown_reason() -> Option<String> {
    Some("shutdown".to_owned())
}

fn running(children: &[SupervisorChild], id: &str) -> ProcessHandle {
    match &children
        .iter()
        .find(|child| child.id == atom(id))
        .expect("child is listed")
        .status
    {
        SupervisorChildStatus::Running(handle) => handle.clone(),
        status => panic!("{id} is not running: {status:?}"),
    }
}

#[test]
fn failed_restarts_exhaust_the_intensity_and_stop_the_tree() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let attempts = Arc::new(AtomicUsize::new(0));
    let factory_attempts = Arc::clone(&attempts);
    // The first start succeeds; every restart fails its init.
    let flaky = Child::process(atom("flaky"), move || {
        let first = factory_attempts.fetch_add(1, Ordering::SeqCst) == 0;
        ProcessSpec::async_task(move |mut ctx| async move {
            if !first {
                return Err(ProcessExit::stop("refuses_to_restart"));
            }
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    });
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(2, Duration::from_secs(60))
                .child(stoppable("stable"))
                .child(flaky),
        )
        .expect("supervisor starts");
    let children = supervisor.children_blocking().expect("which_children");
    let stable = running(&children, "stable");
    let first_flaky = running(&children, "flaky");
    let downs = observe(vm.node(), &[&stable, supervisor.process()]);

    assert!(first_flaky.exit("kill"));
    assert_eq!(
        reasons(&downs, 2),
        HashMap::from([
            (stable.pid(), shutdown_reason()),
            (supervisor.pid(), shutdown_reason()),
        ]),
        "the surviving child is stopped and the supervisor exits with shutdown"
    );
    // Intensity 2 allows two restart attempts; the third restart is refused
    // before it starts anything.
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A child that traps exits and records its id when its supervisor stops it.
fn logging(id: &'static str, log: &Arc<Mutex<Vec<&'static str>>>) -> Child {
    let log = Arc::clone(log);
    Child::process(atom(id), move || {
        let log = Arc::clone(&log);
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
                if let Delivery::Exit { .. } = delivery {
                    log.lock().expect("log").push(id);
                    return Err(ProcessExit::stop("shutdown"));
                }
            }
            Ok(())
        })
        .trap_exit(true)
    })
    .shutdown(Shutdown::Timeout(TIMEOUT))
}

#[test]
fn auto_shutdown_stops_survivors_in_reverse_start_order() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let log = Arc::new(Mutex::new(Vec::new()));
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .auto_shutdown(AutoShutdown::AnySignificant)
                .child(logging("first", &log))
                .child(logging("second", &log))
                .child(stoppable("brutal").shutdown(Shutdown::BrutalKill))
                .child(
                    stoppable("trigger")
                        .restart(RestartType::Transient)
                        .significant(true),
                ),
        )
        .expect("supervisor starts");
    let children = supervisor.children_blocking().expect("which_children");
    let [first, second, brutal, trigger] =
        ["first", "second", "brutal", "trigger"].map(|id| running(&children, id));
    let downs = observe(
        vm.node(),
        &[&first, &second, &brutal, &trigger, supervisor.process()],
    );

    trigger
        .send_blocking(atom("stop"))
        .expect("stop the trigger");
    assert_eq!(
        reasons(&downs, 5),
        HashMap::from([
            (trigger.pid(), Some("normal".to_owned())),
            (brutal.pid(), Some("killed".to_owned())),
            (second.pid(), shutdown_reason()),
            (first.pid(), shutdown_reason()),
            (supervisor.pid(), shutdown_reason()),
        ])
    );
    // Each child is stopped only after the one started after it has exited.
    assert_eq!(*log.lock().expect("log"), ["second", "first"]);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_panicking_restart_counts_against_the_intensity() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let attempts = Arc::new(AtomicUsize::new(0));
    let factory_attempts = Arc::clone(&attempts);
    let panicky = Child::process(atom("panicky"), move || {
        if factory_attempts.fetch_add(1, Ordering::SeqCst) > 0 {
            panic!("restart factory exploded");
        }
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    });
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(2, Duration::from_secs(60))
                .child(panicky),
        )
        .expect("supervisor starts");
    let first = running(
        &supervisor.children_blocking().expect("which_children"),
        "panicky",
    );

    let downs = observe(vm.node(), &[supervisor.process()]);

    assert!(first.exit("kill"));
    assert_eq!(
        downs.recv_timeout(TIMEOUT).expect("supervisor DOWN"),
        (supervisor.pid(), shutdown_reason()),
        "a panicking restart is a failed start, not a supervisor crash"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A typed service that stops with `{shutdown, done}` on the cast `stop`.
struct ShutdownOnCast;

impl dreamvm_host_runtime::TypedGenServer for ShutdownOnCast {
    type Calls = dreamvm_host_runtime::NoMessage;
    type Cast = erly_symbols::Atom;
    type Info = dreamvm_host_runtime::NoMessage;

    fn handle_cast(
        &mut self,
        _: erly_symbols::Atom,
        _: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        dreamvm_host_runtime::TypedAction::stop(
            OwnedTerm::encode(&(atom("shutdown"), atom("done"))).expect("reason term"),
        )
    }
}

/// A transient child that exits with `{shutdown, Detail}` stays stopped, as
/// `supervisor.erl`'s `do_restart/3` treats that reason like `shutdown`.
#[test]
fn a_transient_child_stopping_with_a_shutdown_tuple_is_not_restarted() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new().child(
                Child::service(
                    atom("graceful"),
                    dreamvm_host_runtime::ServiceSpec::typed(|| ShutdownOnCast),
                )
                .restart(RestartType::Transient),
            ),
        )
        .expect("supervisor starts");
    let child = running(
        &supervisor.children_blocking().expect("children"),
        "graceful",
    );
    let downs = observe(vm.node(), &[&child]);
    child.cast_blocking(atom("stop")).expect("cast stop");
    let (pid, reason) = downs.recv_timeout(TIMEOUT).expect("the child exits");
    assert_eq!((pid, reason), (child.pid(), None), "a structured reason");
    // A restart, if any, follows the exit at once; give it time to show.
    std::thread::sleep(Duration::from_millis(200));
    let counts = supervisor
        .count_children_blocking()
        .expect("count_children");
    assert_eq!((counts.specs, counts.active), (1, 0), "kept, not restarted");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn transient_children_classify_process_body_shutdowns_in_each_home() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    for (exit, restart) in [
        (ProcessExit::shutdown(), false),
        (ProcessExit::shutdown_with("drain_timeout"), false),
        (ProcessExit::stop("failed"), true),
    ] {
        let async_exit = exit.clone();
        let thread_exit = exit.clone();
        let spec = SupervisorSpec::new()
            .intensity(3, TIMEOUT)
            .child(
                Child::process(atom("async"), move || {
                    let exit = async_exit.clone();
                    ProcessSpec::async_task(|mut ctx| async move {
                        let _ = ctx.recv::<OwnedTerm>().await;
                        Err(exit)
                    })
                })
                .restart(RestartType::Transient),
            )
            .child(
                Child::process(atom("thread"), move || {
                    let exit = thread_exit.clone();
                    ProcessSpec::thread(move |mut ctx| {
                        let _ = ctx.recv::<OwnedTerm>();
                        Err(exit)
                    })
                })
                .restart(RestartType::Transient),
            );
        #[cfg(feature = "fiber")]
        let spec = spec.child(
            Child::process(atom("fiber"), move || {
                let exit = exit.clone();
                ProcessSpec::fiber(move |fiber| {
                    let _ = fiber.recv::<OwnedTerm>();
                    Err(exit)
                })
            })
            .restart(RestartType::Transient),
        );
        let supervisor = vm
            .node()
            .spawn_supervisor_blocking(spec)
            .expect("supervisor starts");
        let initial = supervisor.children_blocking().expect("initial children");
        for child in &initial {
            let process = running(&initial, child.id.as_str());
            process.send_blocking(atom("stop")).expect("stop child");
        }

        let deadline = Instant::now() + TIMEOUT;
        loop {
            let children = supervisor.children_blocking().expect("child status");
            assert_eq!(children.len(), initial.len());
            if children.iter().all(|child| match &child.status {
                SupervisorChildStatus::Stopped => !restart,
                SupervisorChildStatus::Running(handle) => {
                    restart && handle.pid() != running(&initial, child.id.as_str()).pid()
                }
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "unexpected child statuses: {children:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn linked_supervisor_propagates_abnormal_parent_exit_without_shutdown_wrapper() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    let parent = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            let _ = ctx.recv::<OwnedTerm>();
            Err(ProcessExit::stop("parent_failed"))
        }))
        .expect("parent starts");
    let supervisor = node
        .spawn_supervisor_linked_blocking(SupervisorSpec::new(), parent.pid())
        .expect("supervisor starts");
    let downs = observe(node, &[supervisor.process()]);
    parent.send_blocking(atom("stop")).expect("stop parent");
    assert_eq!(
        downs.recv_timeout(TIMEOUT).expect("supervisor DOWN"),
        (supervisor.pid(), Some("parent_failed".to_owned()))
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Holds the supervisor inside a child's failing start. The supervisor awaits
/// the child's readiness there, and the held child reports neither readiness
/// nor failure until the test releases it. It waits on a plain channel, since
/// waiting on its context (`recv`, `sleep`) would report it ready.
struct StartGate {
    entered: mpsc::Receiver<tokio::sync::oneshot::Sender<()>>,
}

impl StartGate {
    /// Waits until the supervisor is inside the held start, and returns the
    /// sender that lets the held child fail.
    fn wait_entered(&self) -> tokio::sync::oneshot::Sender<()> {
        self.entered
            .recv_timeout(TIMEOUT)
            .expect("the supervisor enters the held start")
    }
}

/// A transient child whose second start fails once the test releases it, at
/// the returned gate. Every other start succeeds.
fn second_start_fails(id: &'static str, starts: &Arc<AtomicUsize>) -> (Child, StartGate) {
    let starts = Arc::clone(starts);
    let (entered_tx, entered) = mpsc::channel();
    let child = Child::process(atom(id), move || {
        let fails = starts.fetch_add(1, Ordering::SeqCst) == 1;
        let entered_tx = entered_tx.clone();
        ProcessSpec::async_task(move |mut ctx| async move {
            if fails {
                let (release, released) = tokio::sync::oneshot::channel();
                let _ = entered_tx.send(release);
                let _ = released.await;
                return Err(ProcessExit::stop("refuses_to_restart"));
            }
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    })
    .restart(RestartType::Transient);
    (child, StartGate { entered })
}

/// `supervisor:which_children/1`'s `$gen_call`. The supervisor answers it from
/// its mailbox only after the deliveries it queued earlier, a restart retry
/// among them, so its reply orders the caller after every such retry.
struct WhichChildren;

impl BeamEncode for WhichChildren {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        atom("which_children").encode_beam(sink)
    }
}

impl Request for WhichChildren {
    type Reply = OwnedTerm;
}

/// The pid `id` runs as, if it runs.
fn running_pid(supervisor: &dreamvm_host_runtime::SupervisorHandle, id: &str) -> Option<Pid> {
    let children = supervisor.children_blocking().expect("which_children");
    let child = children
        .iter()
        .find(|child| child.id == atom(id))
        .expect("child is listed");
    match &child.status {
        SupervisorChildStatus::Running(handle) => Some(handle.pid()),
        _ => None,
    }
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + TIMEOUT;
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "condition not met in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `all_significant` waits while a significant child awaits its restart: a
/// sibling's normal exit handled before that retry leaves the tree running.
#[test]
fn all_significant_counts_a_significant_child_awaiting_its_restart() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let starts = Arc::new(AtomicUsize::new(0));
    let (a_child, gate) = second_start_fails("a", &starts);
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(10, Duration::from_secs(60))
                .auto_shutdown(AutoShutdown::AllSignificant)
                .child(a_child.significant(true))
                .child(
                    stoppable("b")
                        .restart(RestartType::Transient)
                        .significant(true),
                ),
        )
        .expect("supervisor starts");
    let children = supervisor.children_blocking().expect("which_children");
    let (a, b) = (running(&children, "a"), running(&children, "b"));
    let downs = observe(vm.node(), &[&a, &b, supervisor.process()]);

    assert!(a.exit("kill"));
    assert_eq!(downs.recv_timeout(TIMEOUT).expect("a's DOWN").0, a.pid());
    let release = gate.wait_entered();
    // b stops while a's failing restart is held. An exiting process signals
    // its links before its monitors, so once b's DOWN arrives here its exit
    // is queued at the supervisor, which takes it before it queues a's retry.
    b.send_blocking(atom("stop")).expect("stop b");
    assert_eq!(downs.recv_timeout(TIMEOUT).expect("b's DOWN").0, b.pid());
    release.send(()).expect("the held start is waiting");

    wait_until(|| running_pid(&supervisor, "a").is_some_and(|pid| pid != a.pid()));
    assert_eq!(starts.load(Ordering::SeqCst), 3);
    supervisor
        .process()
        .call_blocking(WhichChildren, TIMEOUT)
        .expect("the supervisor keeps running");
    assert!(downs.try_recv().is_err(), "the supervisor keeps running");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Terminating a child whose restart failed cancels the queued retry.
#[test]
fn terminating_a_restarting_child_cancels_its_retry() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let starts = Arc::new(AtomicUsize::new(0));
    let (a_child, gate) = second_start_fails("a", &starts);
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(10, Duration::from_secs(60))
                .child(a_child),
        )
        .expect("supervisor starts");
    let a = running(&supervisor.children_blocking().expect("children"), "a");
    let downs = observe(vm.node(), &[&a]);

    assert!(a.exit("kill"));
    assert_eq!(downs.recv_timeout(TIMEOUT).expect("a's DOWN").0, a.pid());
    let release = gate.wait_entered();
    // The terminate request is queued while the failing restart is held: the
    // call queues it before its first wait, which cannot finish until the
    // supervisor is released.
    let mut terminate = Box::pin(supervisor.terminate_child(atom("a")));
    assert!(
        terminate
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    release.send(()).expect("the held start is waiting");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime.block_on(terminate).expect("terminate a");
    // Answered after the queued retry, so any restart it made shows below.
    supervisor
        .process()
        .call_blocking(WhichChildren, TIMEOUT)
        .expect("which_children");
    assert_eq!(running_pid(&supervisor, "a"), None, "a stays terminated");
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
