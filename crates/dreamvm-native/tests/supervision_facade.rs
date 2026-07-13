//! External-shaped proof for Rust-authored supervision through the public SDK.

use std::sync::mpsc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use dreamvm_native::prelude::*;

#[derive(Clone, Decode, Encode, Request)]
#[reply(u64)]
struct Double(u64);

#[derive(Clone, Decode, Encode, Request)]
#[reply(bool)]
struct Stop;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test names are valid atoms")
}

#[test]
fn initial_child_init_failure_fails_the_supervisor_start() {
    let dream = Dream::start(DreamConfig::new()).expect("start minimal VM");
    let node = dream.node().clone();
    let later_attempts = Arc::new(AtomicUsize::new(0));

    let started = Child::process(atom("started_before_failure"), || {
        ProcessSpec::async_task(atom("started_before_failure"), |mut ctx| async move {
            ctx.ready();
            while ctx.recv::<Stop>().await.is_some() {}
            Ok(())
        })
    });

    let cannot_start = Child::process(atom("cannot_start"), || {
        ProcessSpec::async_task(atom("cannot_start"), |_ctx| async {
            Err(ExitReason::stop("configuration_rejected".to_owned()))
        })
    });

    let later_attempts_for_child = Arc::clone(&later_attempts);
    let must_not_start = Child::process(atom("must_not_start"), move || {
        later_attempts_for_child.fetch_add(1, Ordering::SeqCst);
        ProcessSpec::async_task(atom("must_not_start"), |_ctx| async { Ok(()) })
    });

    let error = node
        .spawn_supervisor(
            SupervisorSpec::new()
                .named(atom("failed_start_sup"))
                .children([started, cannot_start, must_not_start]),
        )
        .expect_err("an initial child init failure must fail the supervisor start call");
    match error {
        SpecError::StartFailed {
            source:
                SupervisorStartError::InitialChild {
                    id,
                    source: SupervisorChildStartError::InitFailed { reason },
                },
        } => {
            assert_eq!(id, atom("cannot_start"));
            assert_eq!(reason.decode::<String>().unwrap(), "configuration_rejected");
        }
        other => panic!("expected the typed initial-child failure, got {other:?}"),
    }
    assert_eq!(
        later_attempts.load(Ordering::SeqCst),
        0,
        "OTP stops at the first failed initial child"
    );

    // A failed OTP supervisor init terminates already-started children and
    // removes its registered name before start_link returns. Reusing both names
    // proves the failed tree is gone, not merely failing later in an unobserved
    // drive task.
    let replacement_child = Child::process(atom("started_before_failure"), || {
        ProcessSpec::async_task(atom("started_before_failure"), |mut ctx| async move {
            ctx.ready();
            while ctx.recv::<Stop>().await.is_some() {}
            Ok(())
        })
    });
    let _replacement = node
        .spawn_supervisor(
            SupervisorSpec::new()
                .named(atom("failed_start_sup"))
                .child(replacement_child),
        )
        .expect("failed startup releases the supervisor and child names");

    assert_eq!(dream.stop(), ShutdownOutcome::Drained);
}

#[test]
fn a_minimal_native_application_restarts_a_process_spec_child() {
    let dream = Dream::start(DreamConfig::new().thread_ceiling(1)).expect("start minimal VM");
    let node = dream.node().clone();
    let (started_tx, started_rx) = mpsc::channel();
    let attempts = Arc::new(AtomicUsize::new(0));

    let reply_node = node.clone();
    let child_attempts = Arc::clone(&attempts);
    let child = Child::process(atom("doubler"), move || {
        let reply_node = reply_node.clone();
        let started_tx = started_tx.clone();
        let attempt = child_attempts.fetch_add(1, Ordering::SeqCst);
        ProcessSpec::thread(atom("doubler"), move |mut ctx| {
            if attempt == 1 {
                return Err(ExitReason::stop("init_failed_once".to_owned()));
            }
            ctx.ready();
            started_tx.send(()).ok();
            loop {
                match ctx.recv::<Double>() {
                    Some(Delivery::Call { msg, from }) => {
                        let _ = from.reply_via(&reply_node, msg.0 * 2);
                        return Err(ExitReason::stop("finished_one_job".to_owned()));
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
        .init_timeout(Duration::from_secs(1))
    })
    .restart(RestartType::Transient);

    let _supervisor: ProcessHandle = node
        .spawn_supervisor(
            SupervisorSpec::new()
                .named(atom("doubler_sup"))
                .intensity(5, 60)
                .child(child),
        )
        .expect("start supervisor through Node");

    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("initial child starts");
    assert_eq!(
        node.call_blocking(atom("doubler"), Double(21))
            .expect("call initial child"),
        42
    );

    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("supervisor retries after one restart init failure");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(
        node.call_blocking(atom("doubler"), Double(11))
            .expect("call restarted child"),
        22
    );

    assert_eq!(dream.stop(), ShutdownOutcome::Drained);
}

#[test]
fn async_and_fiber_process_specs_are_restartable_children() {
    let dream = Dream::start(DreamConfig::new()).expect("start minimal VM");
    let node = dream.node().clone();
    let (started_tx, started_rx) = mpsc::channel();

    let async_reply_node = node.clone();
    let async_started = started_tx.clone();
    let async_child = Child::process(atom("async_worker"), move || {
        let reply_node = async_reply_node.clone();
        let started = async_started.clone();
        ProcessSpec::async_task(atom("async_worker"), move |mut ctx| async move {
            ctx.ready();
            started.send("async").ok();
            loop {
                match ctx.recv::<Stop>().await {
                    Some(Delivery::Call { from, .. }) => {
                        let _ = from.reply_via(&reply_node, true);
                        return Err(ExitReason::stop("async_restart".to_owned()));
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        })
    });

    let fiber_reply_node = node.clone();
    let fiber_child = Child::process(atom("fiber_worker"), move || {
        let reply_node = fiber_reply_node.clone();
        let started = started_tx.clone();
        ProcessSpec::fiber(atom("fiber_worker"), move |fiber| {
            started.send("fiber").ok();
            loop {
                if let Delivery::Call { from, .. } = fiber.recv::<Stop>() {
                    let _ = from.reply_via(&reply_node, true);
                    return Err(ExitReason::stop("fiber_restart".to_owned()));
                }
            }
        })
        .stack_size(128 * 1024)
    });

    let _supervisor = node
        .spawn_supervisor(
            SupervisorSpec::new()
                .intensity(5, 60)
                .children([async_child, fiber_child]),
        )
        .expect("start mixed-home supervisor");

    let mut initial = [
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
    ];
    initial.sort_unstable();
    assert_eq!(initial, ["async", "fiber"]);

    assert!(
        node.call_blocking(atom("async_worker"), Stop)
            .expect("stop async child")
    );
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "async"
    );

    assert!(
        node.call_blocking(atom("fiber_worker"), Stop)
            .expect("stop fiber child")
    );
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "fiber"
    );

    assert_eq!(dream.stop(), ShutdownOutcome::Drained);
}
