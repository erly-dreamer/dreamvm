//! A running Rust supervisor manages children by id as OTP's `supervisor.erl`
//! does: `start_child/2`, `terminate_child/2`, `restart_child/2`,
//! `delete_child/2`, `which_children/1` and `count_children/1`, with the same
//! answers in the same order of checks.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    AutoShutdown, Child, ProcessExit, ProcessHandle, ProcessSpec, RestartType, Shutdown,
    ShutdownOutcome, SpawnError, SpecError, SupervisorChildCounts, SupervisorChildStartError,
    SupervisorChildStatus, SupervisorHandle, SupervisorOperationError, SupervisorSpec, Vm,
    VmConfig, atom, home,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(5);

fn vm() -> Vm {
    Vm::start_blocking(VmConfig::new()).expect("VM boots")
}

/// A worker that runs until it is told to stop.
fn worker(id: &str) -> Child {
    Child::process(atom(id), || {
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    })
}

fn ids(supervisor: &SupervisorHandle) -> Vec<Atom> {
    supervisor
        .children_blocking()
        .expect("which_children")
        .into_iter()
        .map(|child| child.id)
        .collect()
}

fn counts(
    specs: usize,
    active: usize,
    supervisors: usize,
    workers: usize,
) -> SupervisorChildCounts {
    SupervisorChildCounts {
        specs,
        active,
        supervisors,
        workers,
    }
}

#[test]
fn dynamic_children_follow_the_otp_lifecycle() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(worker("a")).child(worker("b")))
        .expect("supervisor starts");
    let c = atom("c");

    let first = supervisor
        .start_child_blocking(worker("c"))
        .expect("{ok, Pid}");
    assert!(first.is_alive());
    // `which_children/1` lists the most recently started child first.
    assert_eq!(ids(&supervisor), [atom("c"), atom("b"), atom("a")]);

    // A running id answers `{error, {already_started, Pid}}`.
    match supervisor.start_child_blocking(worker("c")) {
        Err(SupervisorOperationError::AlreadyStarted { id, process }) => {
            assert_eq!(id, c);
            assert_eq!(process.pid(), first.pid());
        }
        other => panic!("expected already_started, got {other:?}"),
    }
    assert!(matches!(
        supervisor.delete_child_blocking(c.clone()),
        Err(SupervisorOperationError::Running(ref id)) if id == &c
    ));
    assert!(matches!(
        supervisor.restart_child_blocking(c.clone()),
        Err(SupervisorOperationError::Running(ref id)) if id == &c
    ));

    // Termination keeps the specification, and terminating again is `ok`.
    supervisor
        .terminate_child_blocking(c.clone())
        .expect("terminate a running child");
    assert!(!first.is_alive(), "termination waits for the child to exit");
    supervisor
        .terminate_child_blocking(c.clone())
        .expect("terminate a stopped child");
    let children = supervisor.children_blocking().expect("which_children");
    assert_eq!(children[0].id, c);
    assert!(matches!(children[0].status, SupervisorChildStatus::Stopped));
    assert!(matches!(
        children[1].status,
        SupervisorChildStatus::Running(_)
    ));
    assert_eq!(
        supervisor
            .count_children_blocking()
            .expect("count_children"),
        counts(3, 2, 0, 3)
    );

    // A retained but stopped id answers `{error, already_present}`.
    assert!(matches!(
        supervisor.start_child_blocking(worker("c")),
        Err(SupervisorOperationError::AlreadyPresent(ref id)) if id == &c
    ));
    let second = supervisor
        .restart_child_blocking(c.clone())
        .expect("restart a stopped child");
    assert_ne!(second.pid(), first.pid());
    assert!(second.is_alive());
    assert_eq!(
        ids(&supervisor),
        [atom("c"), atom("b"), atom("a")],
        "a restart keeps the child's place"
    );

    // Deletion needs a terminated child, and then forgets the id entirely.
    supervisor
        .terminate_child_blocking(c.clone())
        .expect("terminate the restarted child");
    supervisor
        .delete_child_blocking(c.clone())
        .expect("delete a stopped child");
    for result in [
        supervisor.delete_child_blocking(c.clone()),
        supervisor.terminate_child_blocking(c.clone()),
        supervisor.restart_child_blocking(c.clone()).map(drop),
    ] {
        assert!(
            matches!(result, Err(SupervisorOperationError::NotFound(ref id)) if id == &c),
            "{result:?}"
        );
    }
    assert_eq!(
        supervisor
            .count_children_blocking()
            .expect("count_children"),
        counts(2, 2, 0, 2)
    );
    let replacement = supervisor
        .start_child_blocking(worker("c"))
        .expect("a deleted id can be started again");
    assert_ne!(replacement.pid(), second.pid());

    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn counts_distinguish_supervisors_and_forget_terminated_temporary_children() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("supervisor starts");

    // The temporary child's factory owns application state; removing the
    // specification must release it.
    let marker = Arc::new(());
    let retained = Arc::downgrade(&marker);
    let temporary = Child::process(atom("temporary"), move || {
        let _factory_owns_state = &marker;
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
    })
    .restart(RestartType::Temporary);
    supervisor
        .start_child_blocking(temporary)
        .expect("temporary child starts");
    supervisor
        .start_child_blocking(Child::supervisor(
            atom("nested"),
            SupervisorSpec::new().child(worker("grandchild")),
        ))
        .expect("nested supervisor starts");
    assert_eq!(
        supervisor
            .count_children_blocking()
            .expect("count_children"),
        counts(2, 2, 1, 1),
        "a nested supervisor counts once, as a supervisor"
    );

    supervisor
        .terminate_child_blocking(atom("temporary"))
        .expect("temporary child stops");
    assert!(
        retained.upgrade().is_none(),
        "terminating a temporary child drops its specification"
    );
    for result in [
        supervisor
            .restart_child_blocking(atom("temporary"))
            .map(drop),
        supervisor.delete_child_blocking(atom("temporary")),
    ] {
        assert!(
            matches!(result, Err(SupervisorOperationError::NotFound(_))),
            "{result:?}"
        );
    }

    supervisor
        .terminate_child_blocking(atom("nested"))
        .expect("nested supervisor stops");
    assert_eq!(
        supervisor
            .count_children_blocking()
            .expect("count_children"),
        counts(1, 0, 1, 0),
        "a terminated supervisor child keeps its specification"
    );

    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn start_child_checks_the_specification_before_the_id() {
    let vm = vm();
    let never = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(worker("taken")))
        .expect("supervisor starts");

    // supervisor.erl's `check_childspec/2` runs before `find_child/2`, so an
    // invalid specification is reported even for an id already in use.
    let significant = worker("taken")
        .restart(RestartType::Transient)
        .significant(true);
    assert!(matches!(
        never.start_child_blocking(significant),
        Err(SupervisorOperationError::InvalidChild(
            SpecError::SignificantRequiresAutoShutdown { ref id }
        )) if id == &atom("taken")
    ));

    let any = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new().auto_shutdown(AutoShutdown::AnySignificant),
        )
        .expect("supervisor starts");
    assert!(matches!(
        any.start_child_blocking(worker("permanent").significant(true)),
        Err(SupervisorOperationError::InvalidChild(
            SpecError::SignificantChildCannotBePermanent { ref id }
        )) if id == &atom("permanent")
    ));
    any.start_child_blocking(
        worker("transient")
            .restart(RestartType::Transient)
            .significant(true),
    )
    .expect("a transient significant child is valid under any_significant");

    assert_eq!(
        never.count_children_blocking().expect("count_children"),
        counts(1, 1, 0, 1)
    );
    assert_eq!(
        any.count_children_blocking().expect("count_children"),
        counts(1, 1, 0, 1),
        "rejected specifications are not saved"
    );

    drop((never, any));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_failed_dynamic_start_saves_no_specification() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("supervisor starts");
    let failing = Child::process(atom("failing"), || {
        ProcessSpec::async_task(|_ctx| async move { Err(ProcessExit::stop("no_config")) })
    });

    let error = supervisor
        .start_child_blocking(failing)
        .expect_err("the child fails its init");
    let SupervisorOperationError::StartFailed {
        id,
        source:
            SupervisorChildStartError::Spawn {
                source: SpawnError::InitFailed { reason },
            },
    } = &error
    else {
        panic!("expected {{error, {{Reason, Child}}}}, got {error:?}");
    };
    assert_eq!(id, &atom("failing"));
    assert_eq!(reason.as_atom(), Some(atom("no_config")));
    assert!(matches!(
        supervisor.restart_child_blocking(atom("failing")),
        Err(SupervisorOperationError::NotFound(_))
    ));
    assert_eq!(
        supervisor
            .count_children_blocking()
            .expect("count_children"),
        SupervisorChildCounts::default()
    );

    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A child that traps exits and ignores `shutdown`, so only `kill` stops it.
fn stubborn(id: &str, shutdown: Shutdown) -> Child {
    Child::process(atom(id), || {
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {}
            Ok(())
        })
        .trap_exit(true)
    })
    .shutdown(shutdown)
}

#[test]
fn short_shutdown_timeouts_escalate_to_kill() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("supervisor starts");
    for (id, timeout) in [
        ("zero_timeout", Duration::ZERO),
        ("sub_millisecond_timeout", Duration::from_nanos(1)),
    ] {
        let child = supervisor
            .start_child_blocking(stubborn(id, Shutdown::Timeout(timeout)))
            .expect("child starts");
        supervisor
            .terminate_child_blocking(atom(id))
            .expect("the supervisor kills the child after the timeout");
        assert!(!child.is_alive(), "{id}");
    }
    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn an_unrepresentably_long_shutdown_timeout_waits_for_the_child() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("supervisor starts");
    // The worker does not trap exits, so `shutdown` ends it at once. The
    // timeout is longer than any deadline the clock can represent.
    let child = supervisor
        .start_child_blocking(worker("long_timeout").shutdown(Shutdown::Timeout(Duration::MAX)))
        .expect("child starts");
    supervisor
        .terminate_child_blocking(atom("long_timeout"))
        .expect("the supervisor survives the timeout and reports the stop");
    assert!(!child.is_alive());
    assert!(supervisor.is_alive());
    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_panicking_child_factory_is_a_failed_start() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("supervisor starts");
    // supervisor.erl's `do_start_child_i/3` catches a crashing start function
    // and reports it as `{error, Reason}`.
    let panicking = Child::process(atom("panicking"), || -> ProcessSpec<home::AsyncTask> {
        panic!("factory exploded")
    });
    let error = supervisor
        .start_child_blocking(panicking)
        .expect_err("the factory panics");
    assert!(
        matches!(
            &error,
            SupervisorOperationError::StartFailed {
                source: SupervisorChildStartError::Spawn {
                    source: SpawnError::FactoryPanicked { message },
                },
                ..
            } if message.contains("factory exploded")
        ),
        "{error:?}"
    );
    assert!(supervisor.is_alive(), "the supervisor survives the panic");
    supervisor
        .start_child_blocking(worker("after_panic"))
        .expect("the supervisor still starts children");

    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The running child `id`, as `which_children/1` reports it.
fn running(supervisor: &SupervisorHandle, id: &str) -> ProcessHandle {
    supervisor
        .children_blocking()
        .expect("which_children")
        .into_iter()
        .find_map(|child| match child.status {
            SupervisorChildStatus::Running(handle) if child.id == atom(id) => Some(handle),
            _ => None,
        })
        .expect("child is running")
}

#[test]
fn wait_for_restart_returns_the_replacement_or_a_typed_failure() {
    let vm = vm();
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(1, Duration::from_secs(60))
                .child(worker("w")),
        )
        .expect("supervisor starts");
    let first = running(&supervisor, "w");

    // Nothing crashed: the wait ends at its deadline with a typed error.
    let limit = Duration::from_millis(50);
    let started = Instant::now();
    match supervisor.wait_for_restart_blocking(atom("w"), &first.pid(), limit) {
        Err(SupervisorOperationError::TimedOut { id, timeout }) => {
            assert_eq!((id, timeout), (atom("w"), limit));
        }
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(started.elapsed() >= limit);
    assert!(matches!(
        supervisor.wait_for_restart_blocking(atom("nobody"), &first.pid(), limit),
        Err(SupervisorOperationError::NotFound(id)) if id == atom("nobody")
    ));

    // A crash: the wait returns the new, running instance.
    assert!(first.exit("kill"));
    let second = supervisor
        .wait_for_restart_blocking(atom("w"), &first.pid(), TIMEOUT)
        .expect("the supervisor restarts the child");
    assert_ne!(second.pid(), first.pid());
    assert!(second.is_alive());

    // A second crash exceeds the intensity: the supervisor gives up.
    assert!(second.exit("kill"));
    // The caller's runtime has no timer driver: the wait must not need one.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let gave_up = runtime.block_on(supervisor.wait_for_restart(atom("w"), &second.pid(), TIMEOUT));
    assert!(
        matches!(gave_up, Err(SupervisorOperationError::SupervisorStopped)),
        "{gave_up:?}"
    );
    assert!(!supervisor.is_alive());
    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_supervisor_that_gave_up_is_not_alive_once_its_operations_fail() {
    let vm = vm();
    for _ in 0..50 {
        let supervisor = vm
            .node()
            .spawn_supervisor_blocking(
                SupervisorSpec::new()
                    .intensity(0, Duration::from_secs(60))
                    .child(worker("w")),
            )
            .expect("supervisor starts");
        assert!(running(&supervisor, "w").exit("kill"));
        let deadline = Instant::now() + TIMEOUT;
        while supervisor.count_children_blocking().is_ok() {
            assert!(Instant::now() < deadline, "the supervisor never stopped");
        }
        assert!(
            !supervisor.is_alive(),
            "operations fail with SupervisorStopped, so the supervisor is not alive"
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn wait_for_restart_skips_a_replacement_that_already_exited() {
    let vm = vm();
    // The second instance exits when told to; the others keep running.
    let generation = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let factory_generation = Arc::clone(&generation);
    let flaky = Child::process(atom("flaky"), move || {
        let this = factory_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().await.is_some() {
                if this == 2 {
                    return Err(ProcessExit::stop("told_to_exit"));
                }
            }
            Ok(())
        })
    });
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .intensity(5, Duration::from_secs(60))
                .child(flaky),
        )
        .expect("supervisor starts");
    let first = running(&supervisor, "flaky");

    // One deadline bounds the wait, checked before the supervisor is asked.
    let nobody = Pid::new(atom("nonode@nohost"), 0, 0, 0);
    assert!(matches!(
        supervisor.wait_for_restart_blocking(atom("flaky"), &nobody, Duration::ZERO),
        Err(SupervisorOperationError::TimedOut { .. })
    ));

    assert!(first.exit("kill"));
    let second = supervisor
        .wait_for_restart_blocking(atom("flaky"), &first.pid(), TIMEOUT)
        .expect("the second instance");
    // Once the second instance is gone, a wait never returns it, even while
    // the supervisor still lists it before handling its exit.
    second.send_blocking(atom("exit")).expect("tell it to exit");
    let deadline = Instant::now() + TIMEOUT;
    while second.is_alive() {
        assert!(
            Instant::now() < deadline,
            "the second instance never exited"
        );
    }
    let third = supervisor
        .wait_for_restart_blocking(atom("flaky"), &first.pid(), TIMEOUT)
        .expect("a live replacement");
    assert_ne!(third.pid(), second.pid());
    assert!(third.is_alive());
    assert_eq!(generation.load(std::sync::atomic::Ordering::SeqCst), 3);
    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
