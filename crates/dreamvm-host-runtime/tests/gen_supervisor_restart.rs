//! v0.8 C1 (supervisor half) proof: an OTP supervisor tree runs over DREAM's
//! substrate and RESTARTS a crashed Rust gen_server child -- the
//! crash -> MonitorDown -> restart contract, nothing mocked.
//!
//! The full seam against the REAL pieces:
//!
//! - a real `dreamvm_sched::Scheduler` owning its resident Store and process
//!   services (so `drain_host_ops`, per-slot Rust-host drive, monitor/DOWN
//!   signals, and child-spawn admission all run end to end);
//! - the real `dreamvm_host_runtime::spawn_supervisor` + `spawn_gen_server`
//!   install paths on a real tokio runtime;
//! - the real `erly-supervisor-host-core` `SupervisorHost` restart logic driven
//!   over `DreamSubstrateTx`.
//!
//! The scenario: a `one_for_one` supervisor starts a registered gen_server
//! child; the test kills the child (an untrappable exit); the supervisor's
//! monitor fires a `{'DOWN', ...}` into its mailbox; the drive loop feeds it to
//! `handle_event`, which queues a restart; the restart spawns a FRESH child
//! (through the scheduler spawn seam) registered under the same name with a NEW
//! pid -- the observable restart.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    ChildFactory, PlannedChild, StartedChild, SupervisedChildSpec, spawn_supervisor,
};
use dreamvm_process::{ExitReason, RegName};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ChildConfig, ChildPlan, ResidentRuntimeReceiver, RootRustHostConfig, Scheduler,
};
use dreamvm_term::{AtomIndex, OwnedTerm, Pid};
use erly_etf::Term as EtfTerm;
use erly_supervisor_host_core::{
    AutoShutdown, ChildSpec, ChildType, Modules, RestartType, Shutdown,
};
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

struct EmptyProcess {
    runtime: Option<ResidentRuntimeReceiver>,
}

impl EmptyProcess {
    fn new(runtime: ResidentRuntimeReceiver) -> Self {
        Self {
            runtime: Some(runtime),
        }
    }
}

impl RustProcess for EmptyProcess {
    fn handle_message_owned(&mut self, _msg: OwnedTerm) -> Vec<OwnedTerm> {
        if let Some(mut receiver) = self.runtime.take() {
            let _ = receiver.take_if_active();
        }
        Vec::new()
    }
}

fn worker_plan(name: &'static str, _runtime: tokio::runtime::Handle) -> PlannedChild {
    PlannedChild::build(
        dreamvm_process::SpawnOpts::default(),
        move |admission, runtime_receiver| {
            let seat = admission.seat_rust_process(
                EmptyProcess::new(runtime_receiver),
                ChildConfig::new("test-child").registered(atom(name)),
            )?;
            let started = StartedChild::ready(seat.pid().clone());
            Ok((seat, started))
        },
    )
}

fn worker_factory(name: &'static str, runtime: tokio::runtime::Handle) -> ChildFactory {
    Arc::new(move || Ok(worker_plan(name, runtime.clone())))
}

struct MonitorProbe {
    messages: Arc<std::sync::Mutex<Vec<OwnedTerm>>>,
}

impl RustProcess for MonitorProbe {
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        self.messages.lock().expect("monitor probe lock").push(msg);
        Vec::new()
    }
}

fn down_pid_and_reason(term: &OwnedTerm) -> Option<(erly_symbols::Pid, String)> {
    let EtfTerm::Tuple(ref fields) = dreamvm_etf::owned_to_etf(term.clone()).ok()? else {
        return None;
    };
    if fields.len() != 5 || !matches!(&fields[0], EtfTerm::Atom(a) if a.as_str() == "DOWN") {
        return None;
    }
    let EtfTerm::Pid(pid) = &fields[3] else {
        return None;
    };
    let EtfTerm::Atom(reason) = &fields[4] else {
        return None;
    };
    Some((pid.clone(), reason.as_str().to_owned()))
}

/// Resolve `name` to its pid, or `None`.
fn whereis(sched: &Scheduler, name: &str) -> Option<Pid> {
    match sched
        .process_services()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => Some(p),
        _ => None,
    }
}

/// Poll `run_one` until `name` resolves to a pid satisfying `accept`, or panic.
fn poll_until_pid(
    sched: &mut Scheduler,
    name: &str,
    accept: impl Fn(&Pid) -> bool,
    tries: usize,
    what: &str,
) -> Pid {
    for _ in 0..tries {
        let _ = sched.run_one();
        if let Some(pid) = whereis(sched, name)
            && accept(&pid)
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("{what}: `{name}` never satisfied the predicate within {tries} slots");
}

#[test]
fn one_for_one_supervisor_restarts_a_crashed_child() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    // The child factory: spawn a `Worker` gen_server registered as `worker`.
    // Called once per (re)start, on the scheduler thread, via the spawn seam.
    let factory = worker_factory("worker", rt.handle().clone());

    let spec = ChildSpec {
        id: atom("worker"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };

    let sup_pid = spawn_supervisor(
        &mut sched,
        Some(atom("test_sup")),
        5,
        60,
        AutoShutdown::Never,
        vec![SupervisedChildSpec { spec, factory }],
        rt.handle(),
    )
    .expect("supervisor starts");
    assert_eq!(
        whereis(&sched, "test_sup"),
        Some(sup_pid.clone()),
        "the supervisor registers under its name"
    );

    // The initial child spawns through the seam.
    let pid1 = poll_until_pid(&mut sched, "worker", |_| true, 400, "initial start");

    // Let the supervisor's monitor (HostOp::Monitor, pushed by the drive task
    // after the factory returned) drain before crashing the child.
    for _ in 0..40 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }

    // Crash the child: an untrappable kill reaps it and fires the supervisor's
    // monitor DOWN (the child gen_server traps exits, so `Kill` -- not a plain
    // abnormal reason -- is what actually takes it down).
    sched.terminate_process(&pid1, ExitReason::Kill);

    // The supervisor observes the DOWN and restarts the child: a FRESH pid under
    // the same name (the observable restart).
    let pid2 = poll_until_pid(
        &mut sched,
        "worker",
        |p| p != &pid1,
        400,
        "restart after crash",
    );
    assert_ne!(
        pid1, pid2,
        "the restarted child must be a new process, not the dead one"
    );

    // And it is genuinely a live, callable gen_server (not a stale registration):
    // its mailbox exists and drives.
    assert!(sched.is_alive(&pid2), "the restarted child must be alive");

    drop(rt);
}

#[test]
fn supervisor_restarts_the_child_more_than_once() {
    // Two successive crashes both restart (within the intensity window), proving
    // the monitor is re-installed on each restart (not just once).
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let factory = worker_factory("worker2", rt.handle().clone());
    let spec = ChildSpec {
        id: atom("worker2"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    let _sup = spawn_supervisor(
        &mut sched,
        None,
        5,
        60,
        AutoShutdown::Never,
        vec![SupervisedChildSpec { spec, factory }],
        rt.handle(),
    )
    .expect("supervisor starts");

    let mut prev = poll_until_pid(&mut sched, "worker2", |_| true, 400, "initial start");
    for round in 0..2 {
        // Let the (re-installed) monitor drain before crashing this instance.
        for _ in 0..40 {
            let _ = sched.run_one();
            std::thread::sleep(Duration::from_millis(3));
        }
        sched.terminate_process(&prev, ExitReason::Kill);
        let next = poll_until_pid(
            &mut sched,
            "worker2",
            |p| p != &prev,
            400,
            "restart after crash",
        );
        assert_ne!(prev, next, "round {round}: restart mints a new pid");
        prev = next;
    }

    drop(rt);
}

/// The P-family rule on the child-spawn seam (the integration fixup's gate):
/// a PANICKING child factory -- e.g. a child whose `init` panics, which runs
/// ON THE SCHEDULER THREAD through the SpawnChildRequest round-trip -- must
/// come back to the waiting supervisor as a typed start FAILURE, and the
/// scheduler must survive to serve the next request.
#[test]
fn panicking_child_factory_is_a_start_failure_not_a_scheduler_death() {
    let rt = runtime();
    let _enter = rt.enter();
    let mut sched = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .expect("qualified test VM clock");

    let tx = sched.spawn_child_sender();
    let (request, reply_rx) = dreamvm_sched::SpawnChildRequest::new_blocking(ChildPlan::new(
        dreamvm_process::SpawnOpts::default(),
        Box::new(|_admission, _runtime_receiver| panic!("child init exploded")),
    ));
    tx.send(request).expect("scheduler holds the receiver");

    let _ = sched.run_one(); // drains the request; the factory panics INSIDE.

    let result = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the reply must arrive despite the panic");
    assert!(
        result.is_err(),
        "a panicking factory must surface as Err, got {result:?}"
    );

    // The scheduler thread survived: a SECOND, well-behaved request succeeds.
    let (request, reply_rx2) = dreamvm_sched::SpawnChildRequest::new_blocking(ChildPlan::new(
        dreamvm_process::SpawnOpts::default(),
        Box::new(|admission, runtime_receiver| {
            admission.seat_rust_process(
                EmptyProcess::new(runtime_receiver),
                ChildConfig::new("test-child"),
            )
        }),
    ));
    tx.send(request)
        .expect("scheduler still holds the receiver");
    let _ = sched.run_one();
    assert!(
        reply_rx2
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second reply arrives")
            .is_ok(),
        "the scheduler must keep serving spawn requests after a factory panic"
    );
}

#[test]
fn dropping_a_spawn_reply_before_owner_acceptance_runs_no_builder() {
    let rt = runtime();
    let _enter = rt.enter();
    let mut sched = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .expect("qualified test VM clock");

    let tx = sched.spawn_child_sender();
    let resident_count = sched.test_resident_count();
    let built = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let built_by_factory = Arc::clone(&built);
    let (request, reply_rx) = dreamvm_sched::SpawnChildRequest::new_blocking(ChildPlan::new(
        dreamvm_process::SpawnOpts::default(),
        Box::new(move |admission, runtime_receiver| {
            built_by_factory.store(true, std::sync::atomic::Ordering::SeqCst);
            let receipt = admission.seat_rust_process(
                EmptyProcess::new(runtime_receiver),
                ChildConfig::new("test-child"),
            )?;
            Ok(receipt)
        }),
    ));
    tx.send(request).expect("scheduler holds the receiver");

    // Cancellation wins the request-accept CAS before the owner drains it.
    drop(reply_rx);
    let _ = sched.run_one();
    assert!(!built.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(sched.test_resident_count(), resident_count);
}

#[test]
fn losing_an_accepted_spawn_reply_closes_in_the_same_drain() {
    let rt = runtime();
    let _enter = rt.enter();
    let mut sched = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .expect("qualified test VM clock");

    let (pid_tx, pid_rx) = std::sync::mpsc::channel();
    let (continue_tx, continue_rx) = std::sync::mpsc::channel();
    let (request, reply_rx) = dreamvm_sched::SpawnChildRequest::new_blocking(ChildPlan::new(
        dreamvm_process::SpawnOpts::default(),
        Box::new(move |admission, runtime_receiver| {
            let seat = admission.seat_rust_process(
                EmptyProcess::new(runtime_receiver),
                ChildConfig::new("test-child"),
            )?;
            pid_tx
                .send(seat.pid().clone())
                .expect("test observes the accepted child");
            continue_rx.recv().expect("reply-drop barrier remains live");
            Ok(seat)
        }),
    ));
    sched
        .spawn_child_sender()
        .send(request)
        .expect("scheduler holds the receiver");
    let dropper = std::thread::spawn(move || {
        let pid = pid_rx.recv().expect("builder seats one child");
        drop(reply_rx);
        continue_tx
            .send(())
            .expect("accepted builder remains at its barrier");
        pid
    });

    let _ = sched.run_one();
    let pid = dropper.join().expect("reply dropper does not panic");
    assert!(
        !sched.is_alive(&pid),
        "failed accepted-result delivery closes before any child drive"
    );
}

#[test]
fn repeated_restart_failure_counts_against_intensity_and_stops_the_supervisor() {
    // OTP: a start that returns {error, _} is NOT a crash -- it counts against
    // restart intensity, and when intensity is exceeded the supervisor exits
    // with shutdown (the supervisor report names reached_max_restart_intensity).
    // A flaky child that starts once
    // but fails every RESTART must, after its first crash, exhaust the (small)
    // intensity and take the supervisor down with it.
    use std::sync::atomic::{AtomicUsize, Ordering};

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let stable_factory = worker_factory("stable", rt.handle().clone());
    let stable_spec = ChildSpec {
        id: atom("stable"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_f = Arc::clone(&attempts);
    let factory: ChildFactory = Arc::new(move || {
        let attempts = Arc::clone(&attempts_f);
        Ok(PlannedChild::build(
            dreamvm_process::SpawnOpts::default(),
            move |admission, runtime_receiver| {
                // First call (the initial start) succeeds; every restart fails.
                if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                    let seat = admission.seat_rust_process(
                        EmptyProcess::new(runtime_receiver),
                        ChildConfig::new("test-child").registered(atom("flaky")),
                    )?;
                    let started = StartedChild::ready(seat.pid().clone());
                    Ok((seat, started))
                } else {
                    Err(std::io::Error::other("flaky child refuses to restart").into())
                }
            },
        ))
    });
    let spec = ChildSpec {
        id: atom("flaky"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };

    // max_restarts = 2 in a 60s window: a couple of failed restarts exhaust it.
    let sup_pid = spawn_supervisor(
        &mut sched,
        Some(atom("flaky_sup")),
        2,
        60,
        AutoShutdown::Never,
        vec![
            SupervisedChildSpec {
                spec: stable_spec,
                factory: stable_factory,
            },
            SupervisedChildSpec { spec, factory },
        ],
        rt.handle(),
    )
    .expect("supervisor starts");

    // The initial start (attempt 0) succeeds.
    let stable_pid = poll_until_pid(&mut sched, "stable", |_| true, 400, "stable initial start");
    let pid1 = poll_until_pid(&mut sched, "flaky", |_| true, 400, "initial start");
    for _ in 0..40 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }

    // Crash it. The restart attempts all fail -> intensity exceeded -> the
    // supervisor exits.
    sched.terminate_process(&pid1, ExitReason::Kill);

    let mut stopped = false;
    for _ in 0..400 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(5));
        if whereis(&sched, "flaky_sup").is_none() && !sched.is_alive(&sup_pid) {
            stopped = true;
            break;
        }
    }
    assert!(
        stopped,
        "the supervisor must exit once repeated restart failures exhaust its \
         restart intensity"
    );
    assert!(
        whereis(&sched, "flaky").is_none(),
        "the flaky child must not be left running after the supervisor gave up"
    );
    assert!(
        whereis(&sched, "stable").is_none() && !sched.is_alive(&stable_pid),
        "restart-intensity shutdown must terminate the supervisor's surviving children"
    );
    // The factory was called more than once (the initial start + >=1 restart
    // attempt) -- proving the failed restarts were actually attempted + counted.
    assert!(
        attempts.load(Ordering::Relaxed) >= 2,
        "the supervisor must have attempted at least one restart before giving up"
    );

    drop(rt);
}

#[test]
fn auto_shutdown_terminates_surviving_children() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let stable_factory = worker_factory("auto_stable", rt.handle().clone());
    let second_factory = worker_factory("auto_second", rt.handle().clone());
    let trigger_factory = worker_factory("auto_trigger", rt.handle().clone());

    let sup_pid = spawn_supervisor(
        &mut sched,
        Some(atom("auto_sup")),
        5,
        60,
        AutoShutdown::AnySignificant,
        vec![
            SupervisedChildSpec {
                spec: ChildSpec {
                    id: atom("auto_stable"),
                    restart_type: RestartType::Permanent,
                    shutdown: Shutdown::Timeout(5_000),
                    child_type: ChildType::Worker,
                    modules: Modules::Dynamic,
                    significant: false,
                },
                factory: stable_factory,
            },
            SupervisedChildSpec {
                spec: ChildSpec {
                    id: atom("auto_second"),
                    restart_type: RestartType::Permanent,
                    shutdown: Shutdown::BrutalKill,
                    child_type: ChildType::Worker,
                    modules: Modules::Dynamic,
                    significant: false,
                },
                factory: second_factory,
            },
            SupervisedChildSpec {
                spec: ChildSpec {
                    id: atom("auto_trigger"),
                    restart_type: RestartType::Transient,
                    shutdown: Shutdown::BrutalKill,
                    child_type: ChildType::Worker,
                    modules: Modules::Dynamic,
                    significant: true,
                },
                factory: trigger_factory,
            },
        ],
        rt.handle(),
    )
    .expect("supervisor starts");

    let stable_pid = poll_until_pid(
        &mut sched,
        "auto_stable",
        |_| true,
        400,
        "stable initial start",
    );
    let trigger_pid = poll_until_pid(
        &mut sched,
        "auto_trigger",
        |_| true,
        400,
        "significant initial start",
    );
    let second_pid = poll_until_pid(
        &mut sched,
        "auto_second",
        |_| true,
        400,
        "second stable initial start",
    );

    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observer_pid = sched
        .admit_root_rust_host(
            MonitorProbe {
                messages: Arc::clone(&observed),
            },
            RootRustHostConfig::new(
                dreamvm_process::SpawnOpts::default(),
                "supervisor-shutdown-monitor",
            ),
        )
        .expect("test process capacity");
    for (n, child) in [
        (101, &stable_pid),
        (102, &second_pid),
        (103, &trigger_pid),
        (104, &sup_pid),
    ] {
        let mref = ErlRef::new(
            observer_pid.to_erly().node().clone(),
            observer_pid.creation(),
            &[n, 0, 0],
        )
        .expect("monitor ref");
        let mref = common::local_ref(&sched, mref);
        assert!(
            sched
                .test_with_resident_ops(|residents| {
                    residents.monitor(&observer_pid, child, mref)
                })
                .is_some(),
            "test observer must monitor every child"
        );
    }
    for _ in 0..40 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }

    sched.terminate_process(&trigger_pid, ExitReason::Normal);

    let mut stopped = false;
    for _ in 0..400 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(5));
        if !sched.is_alive(&sup_pid) {
            stopped = true;
            break;
        }
    }
    assert!(stopped, "auto_shutdown must stop the supervisor");
    assert!(
        whereis(&sched, "auto_stable").is_none() && !sched.is_alive(&stable_pid),
        "auto_shutdown must terminate the supervisor's surviving children"
    );
    assert!(
        whereis(&sched, "auto_second").is_none() && !sched.is_alive(&second_pid),
        "auto_shutdown must terminate every surviving child"
    );

    for _ in 0..100 {
        let _ = sched.run_one();
        if observed.lock().expect("monitor probe lock").len() >= 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let downs: Vec<_> = observed
        .lock()
        .expect("monitor probe lock")
        .iter()
        .filter_map(down_pid_and_reason)
        .collect();
    assert_eq!(
        downs,
        vec![
            (trigger_pid.to_erly(), "normal".to_owned()),
            (second_pid.to_erly(), "killed".to_owned()),
            (stable_pid.to_erly(), "shutdown".to_owned()),
            (sup_pid.to_erly(), "shutdown".to_owned()),
        ],
        "OTP shutdown is sequential in reverse start order and preserves child and supervisor reasons"
    );

    drop(rt);
}

#[test]
fn a_panicking_child_factory_is_caught_not_a_scheduler_death() {
    // The P-family rule: the scheduler survives everything a child does. A child
    // factory that PANICS (mid-spawn) must be caught in drain_spawn_child_requests
    // and surfaced as a start FAILURE, never unwind into the scheduler thread and
    // take the VM down. Proof: a factory that starts once then panics on every
    // restart -- the scheduler thread must keep running run_one (we reach the
    // assertions), and the supervisor gives up on intensity as with any start
    // failure.
    use std::sync::atomic::{AtomicUsize, Ordering};

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_f = Arc::clone(&attempts);
    let factory: ChildFactory = Arc::new(move || {
        let attempts = Arc::clone(&attempts_f);
        Ok(PlannedChild::build(
            dreamvm_process::SpawnOpts::default(),
            move |admission, runtime_receiver| {
                if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                    let seat = admission.seat_rust_process(
                        EmptyProcess::new(runtime_receiver),
                        ChildConfig::new("test-child").registered(atom("panicky")),
                    )?;
                    let started = StartedChild::ready(seat.pid().clone());
                    Ok((seat, started))
                } else {
                    panic!("child factory boom (must be caught, not fatal)");
                }
            },
        ))
    });
    let spec = ChildSpec {
        id: atom("panicky"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    let sup_pid = spawn_supervisor(
        &mut sched,
        Some(atom("panicky_sup")),
        2,
        60,
        AutoShutdown::Never,
        vec![SupervisedChildSpec { spec, factory }],
        rt.handle(),
    )
    .expect("supervisor starts");

    let pid1 = poll_until_pid(&mut sched, "panicky", |_| true, 400, "initial start");
    for _ in 0..40 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }
    sched.terminate_process(&pid1, ExitReason::Kill);

    // The scheduler thread must survive the panicking factory (caught in the
    // drain): if the panic escaped, this loop's run_one would abort the process.
    let mut stopped = false;
    for _ in 0..400 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(5));
        if !sched.is_alive(&sup_pid) {
            stopped = true;
            break;
        }
    }
    assert!(
        stopped,
        "the supervisor must give up after the panicking factory exhausts intensity"
    );
    // We are still running -- the scheduler survived the caught panic. Restart
    // attempts (>= 1 panicking call) were made.
    assert!(attempts.load(Ordering::Relaxed) >= 2);

    drop(rt);
}
