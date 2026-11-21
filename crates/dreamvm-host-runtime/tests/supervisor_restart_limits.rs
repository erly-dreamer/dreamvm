//! A Rust supervisor gives up as OTP's `supervisor.erl` does: a failed restart
//! counts against the restart intensity (`restart/2` calls `add_restart/1`
//! before every attempt), and `auto_shutdown` stops the surviving children in
//! reverse start order before the supervisor exits with `shutdown`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    AutoShutdown, Child, Delivery, DownObject, FiberExit, Node, ProcessHandle, ProcessSpec,
    RestartType, Shutdown, ShutdownOutcome, SupervisorChild, SupervisorChildStatus, SupervisorSpec,
    Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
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

/// Reports every monitored process's `DOWN`, in arrival order.
fn observe(node: &Node, targets: &[&ProcessHandle]) -> mpsc::Receiver<(Pid, Option<String>)> {
    let pids: Vec<Pid> = targets.iter().map(|handle| handle.pid()).collect();
    let (tx, rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        for pid in &pids {
            ctx.monitor(pid).expect("monitor a local pid");
        }
        ctx.ready();
        while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
            if let Delivery::Down {
                object: DownObject::Pid(pid),
                reason_atom,
                ..
            } = delivery
            {
                let _ = tx.send((pid, reason_atom));
            }
        }
        Ok(())
    }))
    .expect("observer starts");
    rx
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
                return Err(FiberExit::stop("refuses_to_restart"));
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
    let reason = supervisor
        .process()
        .wait_timeout_blocking(TIMEOUT)
        .expect("the supervisor gives up");
    assert_eq!(reason.as_atom(), Some(atom("shutdown")));
    // Intensity 2 allows two restart attempts; the third restart is refused
    // before it starts anything.
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(
        downs.recv_timeout(TIMEOUT).expect("stable child DOWN"),
        (stable.pid(), Some("shutdown".to_owned())),
        "the surviving child is stopped before the supervisor exits"
    );
    assert_eq!(
        downs.recv_timeout(TIMEOUT).expect("supervisor DOWN").0,
        supervisor.pid()
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn auto_shutdown_stops_survivors_in_reverse_start_order() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let supervisor = vm
        .node()
        .spawn_supervisor_blocking(
            SupervisorSpec::new()
                .auto_shutdown(AutoShutdown::AnySignificant)
                .child(stoppable("timed").shutdown(Shutdown::Timeout(TIMEOUT)))
                .child(stoppable("brutal").shutdown(Shutdown::BrutalKill))
                .child(
                    stoppable("trigger")
                        .restart(RestartType::Transient)
                        .significant(true),
                ),
        )
        .expect("supervisor starts");
    let children = supervisor.children_blocking().expect("which_children");
    let [timed, brutal, trigger] = ["timed", "brutal", "trigger"].map(|id| running(&children, id));
    let downs = observe(
        vm.node(),
        &[&timed, &brutal, &trigger, supervisor.process()],
    );

    trigger
        .send_blocking(atom("stop"))
        .expect("stop the trigger");
    let observed: Vec<(Pid, Option<String>)> = (0..4)
        .map(|_| downs.recv_timeout(TIMEOUT).expect("DOWN"))
        .collect();
    assert_eq!(
        observed,
        [
            (trigger.pid(), Some("normal".to_owned())),
            (brutal.pid(), Some("killed".to_owned())),
            (timed.pid(), Some("shutdown".to_owned())),
            (supervisor.pid(), Some("shutdown".to_owned())),
        ]
    );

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

    assert!(first.exit("kill"));
    let reason = supervisor
        .process()
        .wait_timeout_blocking(TIMEOUT)
        .expect("the supervisor gives up");
    assert_eq!(
        reason.as_atom(),
        Some(atom("shutdown")),
        "a panicking restart is a failed start, not a supervisor crash"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
