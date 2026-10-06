// Caller-created async bodies prove Send through the canonical Fragment and
// resident effect graph, matching the owning host-runtime compiler budget.
#![recursion_limit = "256"]

//! Public-facade regressions for named-child group restart strategies.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use dreamvm_native::prelude::*;
use dreamvm_native::process::SelectedNativeExitSource as ProcessExitReason;
use dreamvm_native::process::{
    Child, RestartType, Shutdown, SpawnError, SpecError, SupervisorChildStartError, SupervisorSpec,
    SupervisorStartError, SupervisorStrategy,
};

#[derive(Clone, Decode, Encode, Request)]
#[reply(bool)]
struct Crash;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Started(&'static str, usize),
    ShutdownBegan(&'static str, usize),
    ShutdownFinished(&'static str, usize),
    ShutdownIgnored(&'static str, usize),
}

#[derive(Clone, Copy)]
enum ShutdownBehavior {
    Graceful(Duration),
    Ignore,
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test names are valid atoms")
}

fn process_child(
    _node: Node,
    id: &'static str,
    events: Sender<Event>,
    generation: Arc<AtomicUsize>,
    behavior: ShutdownBehavior,
    shutdown: Shutdown,
) -> Child {
    Child::process(atom(id), move || {
        let events = events.clone();
        let generation = generation.fetch_add(1, Ordering::SeqCst) + 1;
        ProcessSpec::async_task(move |mut ctx| async move {
            events.send(Event::Started(id, generation)).ok();
            ctx.ready();
            loop {
                match ctx.recv::<Crash>().await {
                    Some(Delivery::Call { from, .. }) => {
                        let _ = ctx.reply(from, true);
                        return Err(ProcessExitReason::stop("requested_crash".to_owned()));
                    }
                    Some(Delivery::Exit { .. }) => match behavior {
                        ShutdownBehavior::Graceful(delay) => {
                            events.send(Event::ShutdownBegan(id, generation)).ok();
                            tokio::time::sleep(delay).await;
                            events.send(Event::ShutdownFinished(id, generation)).ok();
                            return Ok(());
                        }
                        ShutdownBehavior::Ignore => {
                            events.send(Event::ShutdownIgnored(id, generation)).ok();
                        }
                    },
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
        .registered(atom(id))
        .trap_exit(true)
    })
    .shutdown(shutdown)
}

fn next(rx: &Receiver<Event>) -> Event {
    rx.recv_timeout(Duration::from_secs(2))
        .expect("supervisor lifecycle event")
}

fn assert_started(rx: &Receiver<Event>, expected: &[(&'static str, usize)]) {
    for &(id, generation) in expected {
        assert_eq!(next(rx), Event::Started(id, generation));
    }
}

fn wait_until_dead(handle: &ProcessHandle) {
    for _ in 0..200 {
        if handle
            .summary_blocking()
            .expect("query supervisor")
            .is_none()
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("supervisor did not stop after exceeding restart intensity");
}

#[test]
fn group_strategies_keep_transactional_initial_start() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();

    for (strategy, prefix) in [
        (SupervisorStrategy::OneForAll, "initial_ofa"),
        (SupervisorStrategy::RestForOne, "initial_rfo"),
    ] {
        let supervisor_name = atom(&format!("{prefix}_supervisor"));
        let first_name = atom(&format!("{prefix}_first"));
        let failed_id = atom(&format!("{prefix}_failed"));
        let later_name = atom(&format!("{prefix}_later"));
        let later_attempts = Arc::new(AtomicUsize::new(0));

        let first_process_name = first_name.clone();
        let first = Child::process(first_name.clone(), move || {
            let name = first_process_name.clone();
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<Crash>().await.is_some() {}
                Ok(())
            })
            .registered(name)
        });
        let failed_process_name = failed_id.clone();
        let failed = Child::process(failed_id.clone(), move || {
            ProcessSpec::async_task(|_ctx| async move {
                Err(ProcessExitReason::stop("invalid_configuration".to_owned()))
            })
            .registered(failed_process_name.clone())
        });
        let attempts = Arc::clone(&later_attempts);
        let later_process_name = later_name.clone();
        let later = Child::process(later_name, move || {
            attempts.fetch_add(1, Ordering::SeqCst);
            ProcessSpec::async_task(|_ctx| async move { Ok(()) })
                .registered(later_process_name.clone())
        });

        let error = node
            .spawn_supervisor_blocking(
                SupervisorSpec::new()
                    .named(supervisor_name.clone())
                    .strategy(strategy)
                    .children([first, failed, later]),
            )
            .expect_err("the first initial failure rejects a group-strategy tree");
        assert!(matches!(
            error,
            SpecError::StartFailed {
                source: SupervisorStartError::InitialChild {
                    id,
                    source: SupervisorChildStartError::Spawn {
                        source: SpawnError::InitFailed { .. },
                    },
                },
            } if id == failed_id
        ));
        assert_eq!(later_attempts.load(Ordering::SeqCst), 0);

        let replacement_name = first_name.clone();
        let replacement = Child::process(first_name, move || {
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<Crash>().await.is_some() {}
                Ok(())
            })
            .registered(replacement_name.clone())
        });
        node.spawn_supervisor_blocking(
            SupervisorSpec::new()
                .named(supervisor_name)
                .strategy(strategy)
                .child(replacement),
        )
        .expect("failed initial start releases supervisor and child names");
    }

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn failed_initial_start_rolls_back_a_started_nested_subtree() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let nested_worker = process_child(
        node.clone(),
        "rollback_nested_worker",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let nested = Child::supervisor(
        atom("rollback_nested_tree"),
        SupervisorSpec::new()
            .named(atom("rollback_nested_supervisor"))
            .child(nested_worker),
    );
    let failed = Child::process(atom("rollback_failure"), || {
        ProcessSpec::async_task(|_ctx| async move {
            Err(ProcessExitReason::stop("invalid_configuration".to_owned()))
        })
        .registered(atom("rollback_failure"))
    });

    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .strategy(SupervisorStrategy::OneForAll)
            .children([nested, failed]),
    )
    .expect_err("later initial failure rejects the outer tree");
    assert_started(&events_rx, &[("rollback_nested_worker", 1)]);

    let replacement_worker = process_child(
        node.clone(),
        "rollback_nested_worker",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .named(atom("rollback_nested_supervisor"))
            .child(replacement_worker),
    )
    .expect("rollback releases both nested supervisor and worker names");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn an_exit_from_an_unrelated_linked_process_does_not_stop_the_supervisor() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();
    let child_generation = Arc::new(AtomicUsize::new(0));
    let child = process_child(
        node.clone(),
        "unrelated_exit_child",
        events_tx,
        Arc::clone(&child_generation),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .child(child),
        )
        .expect("start supervisor");
    assert_started(&events_rx, &[("unrelated_exit_child", 1)]);

    node.spawn_process_blocking(
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            Err(ProcessExitReason::stop("peer_failed".to_owned()))
        })
        .registered(atom("unrelated_linked_peer"))
        .link_to_parent(supervisor.process().clone()),
    )
    .expect("linked peer reaches its ready acknowledgement");

    std::thread::sleep(Duration::from_millis(30));
    assert!(
        supervisor
            .summary_blocking()
            .expect("query supervisor")
            .is_some(),
        "OTP supervisors ignore trapped EXITs from pids outside their child set"
    );
    assert_eq!(child_generation.load(Ordering::SeqCst), 1);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn one_for_all_settles_reverse_shutdown_before_forward_restart() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let a = process_child(
        node.clone(),
        "ofa_a",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::from_millis(10)),
        Shutdown::Infinity,
    );
    let b = process_child(
        node.clone(),
        "ofa_b",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let c = process_child(
        node.clone(),
        "ofa_c",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::from_millis(10)),
        Shutdown::Infinity,
    );
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .intensity(5, Duration::from_secs(60))
                .children([a, b, c]),
        )
        .expect("start one_for_all tree");

    assert_started(&events_rx, &[("ofa_a", 1), ("ofa_b", 1), ("ofa_c", 1)]);
    assert!(
        node.call_blocking(atom("ofa_b"), Crash, Duration::from_secs(2))
            .expect("crash middle child")
    );

    assert_eq!(next(&events_rx), Event::ShutdownBegan("ofa_c", 1));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("ofa_c", 1));
    assert_eq!(next(&events_rx), Event::ShutdownBegan("ofa_a", 1));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("ofa_a", 1));
    assert_started(&events_rx, &[("ofa_a", 2), ("ofa_b", 2), ("ofa_c", 2)]);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn one_for_all_restarts_non_temporary_siblings_only() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();
    let temporary_generation = Arc::new(AtomicUsize::new(0));

    let permanent = process_child(
        node.clone(),
        "restart_kind_permanent",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let transient = process_child(
        node.clone(),
        "restart_kind_transient",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    )
    .restart(RestartType::Transient);
    let temporary = process_child(
        node.clone(),
        "restart_kind_temporary",
        events_tx,
        Arc::clone(&temporary_generation),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    )
    .restart(RestartType::Temporary);
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .intensity(5, Duration::from_secs(60))
                .children([permanent, transient, temporary]),
        )
        .expect("start mixed restart-kind tree");

    assert_started(
        &events_rx,
        &[
            ("restart_kind_permanent", 1),
            ("restart_kind_transient", 1),
            ("restart_kind_temporary", 1),
        ],
    );
    assert!(
        node.call_blocking(
            atom("restart_kind_permanent"),
            Crash,
            Duration::from_secs(2),
        )
        .expect("crash permanent child")
    );
    assert_eq!(
        next(&events_rx),
        Event::ShutdownBegan("restart_kind_temporary", 1)
    );
    assert_eq!(
        next(&events_rx),
        Event::ShutdownFinished("restart_kind_temporary", 1)
    );
    assert_eq!(
        next(&events_rx),
        Event::ShutdownBegan("restart_kind_transient", 1)
    );
    assert_eq!(
        next(&events_rx),
        Event::ShutdownFinished("restart_kind_transient", 1)
    );
    assert_started(
        &events_rx,
        &[("restart_kind_permanent", 2), ("restart_kind_transient", 2)],
    );
    assert_eq!(temporary_generation.load(Ordering::SeqCst), 1);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn rest_for_one_leaves_earlier_children_running() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();
    let a_generation = Arc::new(AtomicUsize::new(0));

    let children = [
        process_child(
            node.clone(),
            "rfo_a",
            events_tx.clone(),
            Arc::clone(&a_generation),
            ShutdownBehavior::Graceful(Duration::ZERO),
            Shutdown::Infinity,
        ),
        process_child(
            node.clone(),
            "rfo_b",
            events_tx.clone(),
            Arc::new(AtomicUsize::new(0)),
            ShutdownBehavior::Graceful(Duration::ZERO),
            Shutdown::Infinity,
        ),
        process_child(
            node.clone(),
            "rfo_c",
            events_tx,
            Arc::new(AtomicUsize::new(0)),
            ShutdownBehavior::Graceful(Duration::from_millis(10)),
            Shutdown::Infinity,
        ),
    ];
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::RestForOne)
                .intensity(5, Duration::from_secs(60))
                .children(children),
        )
        .expect("start rest_for_one tree");

    assert_started(&events_rx, &[("rfo_a", 1), ("rfo_b", 1), ("rfo_c", 1)]);
    assert!(
        node.call_blocking(atom("rfo_b"), Crash, Duration::from_secs(2))
            .expect("crash pivot child")
    );

    assert_eq!(next(&events_rx), Event::ShutdownBegan("rfo_c", 1));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("rfo_c", 1));
    assert_started(&events_rx, &[("rfo_b", 2), ("rfo_c", 2)]);
    assert_eq!(a_generation.load(Ordering::SeqCst), 1);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn rest_for_one_replays_a_sibling_failure_buffered_during_shutdown() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let children = [
        process_child(
            node.clone(),
            "buffered_a",
            events_tx.clone(),
            Arc::new(AtomicUsize::new(0)),
            ShutdownBehavior::Graceful(Duration::ZERO),
            Shutdown::Infinity,
        ),
        process_child(
            node.clone(),
            "buffered_b",
            events_tx.clone(),
            Arc::new(AtomicUsize::new(0)),
            ShutdownBehavior::Graceful(Duration::ZERO),
            Shutdown::Infinity,
        ),
        process_child(
            node.clone(),
            "buffered_c",
            events_tx,
            Arc::new(AtomicUsize::new(0)),
            ShutdownBehavior::Graceful(Duration::from_millis(75)),
            Shutdown::Infinity,
        ),
    ];
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::RestForOne)
                .intensity(5, Duration::from_secs(60))
                .children(children),
        )
        .expect("start buffered-event tree");

    assert_started(
        &events_rx,
        &[("buffered_a", 1), ("buffered_b", 1), ("buffered_c", 1)],
    );
    assert!(
        node.call_blocking(atom("buffered_b"), Crash, Duration::from_secs(2))
            .expect("crash pivot")
    );
    assert_eq!(next(&events_rx), Event::ShutdownBegan("buffered_c", 1));

    // This DOWN arrives while the supervisor is selectively waiting for C.
    // OTP handles it after the current group restart has settled.
    assert!(
        node.call_blocking(atom("buffered_a"), Crash, Duration::from_secs(2))
            .expect("crash earlier sibling")
    );
    assert_eq!(next(&events_rx), Event::ShutdownFinished("buffered_c", 1));
    assert_started(&events_rx, &[("buffered_b", 2), ("buffered_c", 2)]);
    assert_eq!(next(&events_rx), Event::ShutdownBegan("buffered_c", 2));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("buffered_c", 2));
    assert_eq!(next(&events_rx), Event::ShutdownBegan("buffered_b", 2));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("buffered_b", 2));
    assert_started(
        &events_rx,
        &[("buffered_a", 2), ("buffered_b", 3), ("buffered_c", 3)],
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn timed_shutdown_escalates_before_one_for_all_restarts() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let a = process_child(
        node.clone(),
        "timeout_a",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let b = process_child(
        node.clone(),
        "timeout_b",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let c = process_child(
        node.clone(),
        "timeout_c",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Ignore,
        Shutdown::Timeout(Duration::from_millis(50)),
    );
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .intensity(5, Duration::from_secs(60))
                .children([a, b, c]),
        )
        .expect("start timeout tree");

    assert_started(
        &events_rx,
        &[("timeout_a", 1), ("timeout_b", 1), ("timeout_c", 1)],
    );
    let crashed_at = Instant::now();
    assert!(
        node.call_blocking(atom("timeout_b"), Crash, Duration::from_secs(2))
            .expect("crash middle child")
    );
    assert_eq!(next(&events_rx), Event::ShutdownIgnored("timeout_c", 1));
    assert_eq!(next(&events_rx), Event::ShutdownBegan("timeout_a", 1));
    assert!(
        crashed_at.elapsed() >= Duration::from_millis(35),
        "the next sibling must wait for timeout escalation"
    );
    assert_eq!(next(&events_rx), Event::ShutdownFinished("timeout_a", 1));
    assert_started(
        &events_rx,
        &[("timeout_a", 2), ("timeout_b", 2), ("timeout_c", 2)],
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn group_restart_counts_once_against_intensity_and_then_stops() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();
    let a_generation = Arc::new(AtomicUsize::new(0));
    let b_generation = Arc::new(AtomicUsize::new(0));

    let a = process_child(
        node.clone(),
        "intensity_a",
        events_tx.clone(),
        Arc::clone(&a_generation),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let b = process_child(
        node.clone(),
        "intensity_b",
        events_tx,
        Arc::clone(&b_generation),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .intensity(1, Duration::from_secs(60))
                .children([a, b]),
        )
        .expect("start intensity tree");

    assert_started(&events_rx, &[("intensity_a", 1), ("intensity_b", 1)]);
    assert!(
        node.call_blocking(atom("intensity_a"), Crash, Duration::from_secs(2))
            .expect("first crash")
    );
    assert_eq!(next(&events_rx), Event::ShutdownBegan("intensity_b", 1));
    assert_eq!(next(&events_rx), Event::ShutdownFinished("intensity_b", 1));
    assert_started(&events_rx, &[("intensity_a", 2), ("intensity_b", 2)]);

    assert!(
        node.call_blocking(atom("intensity_a"), Crash, Duration::from_secs(2))
            .expect("second crash")
    );
    wait_until_dead(&supervisor);
    assert_eq!(a_generation.load(Ordering::SeqCst), 2);
    assert_eq!(b_generation.load(Ordering::SeqCst), 2);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn one_for_all_restarts_a_nested_process_home_tree() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let crashing = process_child(
        node.clone(),
        "nested_trigger",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let nested_worker = process_child(
        node.clone(),
        "nested_worker",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let nested = Child::supervisor(
        atom("nested_tree"),
        SupervisorSpec::new()
            .named(atom("nested_supervisor"))
            .child(nested_worker),
    );
    let _supervisor = node
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .strategy(SupervisorStrategy::OneForAll)
                .intensity(5, Duration::from_secs(60))
                .children([crashing, nested]),
        )
        .expect("start nested one_for_all tree");

    assert_started(&events_rx, &[("nested_trigger", 1), ("nested_worker", 1)]);
    assert!(
        node.call_blocking(atom("nested_trigger"), Crash, Duration::from_secs(2))
            .expect("crash trigger")
    );
    assert_eq!(next(&events_rx), Event::ShutdownBegan("nested_worker", 1));
    assert_eq!(
        next(&events_rx),
        Event::ShutdownFinished("nested_worker", 1)
    );
    assert_started(&events_rx, &[("nested_trigger", 2), ("nested_worker", 2)]);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn brutal_kill_of_a_nested_supervisor_releases_its_subtree_before_restart() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let trigger = process_child(
        node.clone(),
        "nested_brutal_trigger",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let worker = process_child(
        node.clone(),
        "nested_brutal_worker",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Ignore,
        Shutdown::Infinity,
    );
    let nested = Child::supervisor(
        atom("nested_brutal_tree"),
        SupervisorSpec::new()
            .named(atom("nested_brutal_supervisor"))
            .child(worker),
    )
    .shutdown(Shutdown::BrutalKill);
    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .strategy(SupervisorStrategy::OneForAll)
            .intensity(5, Duration::from_secs(60))
            .children([trigger, nested]),
    )
    .expect("start nested brutal-kill tree");

    assert_started(
        &events_rx,
        &[("nested_brutal_trigger", 1), ("nested_brutal_worker", 1)],
    );
    assert!(
        node.call_blocking(atom("nested_brutal_trigger"), Crash, Duration::from_secs(2),)
            .expect("crash trigger")
    );
    assert_started(
        &events_rx,
        &[("nested_brutal_trigger", 2), ("nested_brutal_worker", 2)],
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn timed_shutdown_of_a_nested_supervisor_escalates_the_whole_subtree() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("start minimal VM");
    let node = vm.node().clone();
    let (events_tx, events_rx) = mpsc::channel();

    let trigger = process_child(
        node.clone(),
        "nested_timeout_trigger",
        events_tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Graceful(Duration::ZERO),
        Shutdown::Infinity,
    );
    let worker = process_child(
        node.clone(),
        "nested_timeout_worker",
        events_tx,
        Arc::new(AtomicUsize::new(0)),
        ShutdownBehavior::Ignore,
        Shutdown::Infinity,
    );
    let nested = Child::supervisor(
        atom("nested_timeout_tree"),
        SupervisorSpec::new()
            .named(atom("nested_timeout_supervisor"))
            .child(worker),
    )
    .shutdown(Shutdown::Timeout(Duration::from_millis(50)));
    node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .strategy(SupervisorStrategy::OneForAll)
            .intensity(5, Duration::from_secs(60))
            .children([trigger, nested]),
    )
    .expect("start nested timeout tree");

    assert_started(
        &events_rx,
        &[("nested_timeout_trigger", 1), ("nested_timeout_worker", 1)],
    );
    let crashed_at = Instant::now();
    assert!(
        node.call_blocking(
            atom("nested_timeout_trigger"),
            Crash,
            Duration::from_secs(2),
        )
        .expect("crash trigger")
    );
    assert_eq!(
        next(&events_rx),
        Event::ShutdownIgnored("nested_timeout_worker", 1)
    );
    assert_started(
        &events_rx,
        &[("nested_timeout_trigger", 2), ("nested_timeout_worker", 2)],
    );
    assert!(
        crashed_at.elapsed() >= Duration::from_millis(35),
        "the nested subtree must receive its timeout window before escalation"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
