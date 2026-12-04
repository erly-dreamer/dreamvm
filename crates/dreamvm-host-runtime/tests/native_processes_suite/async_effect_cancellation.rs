//! A Rust process's effects are applied or undone exactly once, whatever
//! future the body drops: a timed receive, a sleep, a receive, or the whole
//! body of `with_process`. Timers follow `erlang:send_after/3`, which cancels
//! a timer once its destination pid exits.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{
    Delivery, DownObject, Node, ProcessHandle, ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `took` lasted at least `wanted` milliseconds: a timeout never fires
/// early.
fn lasted(took: Duration, wanted: u64) -> bool {
    took >= Duration::from_millis(wanted)
}

fn caller() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("caller runtime")
}

/// A process that waits for one message and then exits.
fn waiter(node: &Node) -> ProcessHandle {
    node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        let _ = ctx.recv::<OwnedTerm>().await;
        Ok(())
    }))
    .expect("waiter starts")
}

/// A trapping process that reports every message it gets until `quiet`
/// passes with none.
fn recorder(node: &Node, quiet: Duration) -> (Pid, mpsc::Receiver<Vec<String>>) {
    let (tx, rx) = mpsc::channel();
    let pid = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let mut seen = Vec::new();
                while let Ok(delivery) = ctx.recv_timeout::<OwnedTerm>(quiet) {
                    seen.push(match delivery {
                        Delivery::Exit { reason, .. } => {
                            format!("EXIT {}", reason.as_atom().expect("atom reason"))
                        }
                        other => format!("{other:?}"),
                    });
                }
                let _ = tx.send(seen);
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("recorder starts")
        .pid()
        .clone();
    (pid, rx)
}

/// Runs `body` as a `with_process` body and drops it after `after`, with the
/// body still waiting for mail.
fn drop_body_after(
    node: &Node,
    after: Duration,
    body: impl AsyncFnOnce(&mut dreamvm_host_runtime::AsyncCtx),
) {
    let dropped = caller().block_on(async {
        tokio::time::timeout(
            after,
            node.with_process(async |ctx| {
                body(ctx).await;
                let _ = ctx.recv::<OwnedTerm>().await;
            }),
        )
        .await
    });
    assert!(dropped.is_err(), "the body was still waiting when dropped");
}

#[test]
fn a_timed_receive_that_gets_mail_leaves_no_timer_behind() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    let (armed_tx, armed_rx) = mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            // Mail must arrive while the first receive's 300 ms timer runs, so
            // poll that receive once and require it to be waiting: the timer is
            // armed by that Pending poll, while mail already in the mailbox
            // would return without ever polling it.
            let first = {
                let mut first = std::pin::pin!(ctx.recv_timeout::<i64>(Duration::from_millis(300)));
                let waiting = std::future::poll_fn(|cx| {
                    std::task::Poll::Ready(first.as_mut().poll(cx).is_pending())
                })
                .await;
                assert!(waiting, "the timed receive was still waiting for mail");
                let _ = armed_tx.send(());
                // Mail arrives while that timer runs.
                first.await
            };
            // That timer must not end this receive or this sleep early.
            let started = Instant::now();
            let second = ctx.recv_timeout::<i64>(Duration::from_millis(600)).await;
            let waited = started.elapsed();
            let started = Instant::now();
            ctx.sleep(Duration::from_millis(400)).await;
            let slept = started.elapsed();
            let _ = tx.send((first.is_ok(), second.is_err(), waited, slept));
            Ok(())
        }))
        .expect("receiver starts");
    armed_rx
        .recv_timeout(TIMEOUT)
        .expect("the timed receive was pending with its timer armed");
    process.send_blocking(1_i64).expect("send");
    let (first, timed_out, waited, slept) = rx.recv_timeout(TIMEOUT).expect("receiver reports");
    assert!(first, "the first receive took the message");
    assert!(timed_out, "nothing else arrived");
    assert!(lasted(waited, 600), "the second receive waited {waited:?}");
    assert!(lasted(slept, 400), "the sleep took {slept:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn each_sleep_keeps_its_own_deadline() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
            // Two sleeps race; the losing 200 ms one is dropped.
            let started = Instant::now();
            let won = tokio::select! {
                () = ctx.sleep(Duration::from_millis(200)) => "long",
                () = ctx.sleep(Duration::from_millis(30)) => "short",
            };
            let raced = started.elapsed();
            // The dropped sleep's deadline passes during this one.
            let started = Instant::now();
            ctx.sleep(Duration::from_millis(500)).await;
            let _ = tx.send((won, raced, started.elapsed()));
            Ok(())
        }))
        .expect("sleeper starts");
    let (won, raced, slept) = rx.recv_timeout(TIMEOUT).expect("sleeper reports");
    assert_eq!(won, "short");
    assert!(
        lasted(raced, 30) && raced < Duration::from_millis(200),
        "the race took {raced:?}"
    );
    assert!(lasted(slept, 500), "the sleep took {slept:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_dropped_receive_leaves_its_message_for_the_next_one() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let sender = node.clone();
    let received = caller().block_on(node.with_process(async |ctx| {
        let me = ctx.self_pid();
        {
            // The receive waits on an empty mailbox, the message arrives
            // while it is pending, and the receive is dropped unpolled.
            let mut pending = std::pin::pin!(ctx.recv::<i64>());
            let first_poll = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(pending.as_mut().poll(cx).is_pending())
            })
            .await;
            assert!(first_poll, "the mailbox was empty");
            sender
                .try_assume_pid_scope(&me)
                .expect("local pid")
                .send(7_i64)
                .await
                .expect("send");
        }
        let mut received = Vec::new();
        while let Ok(Delivery::Info(value)) =
            ctx.recv_timeout::<i64>(Duration::from_millis(200)).await
        {
            received.push(value);
        }
        received
    }));
    assert_eq!(
        received.expect("body returns"),
        vec![7],
        "delivered exactly once"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_timer_for_an_exited_process_is_already_cancelled() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let target = waiter(&node);
    let doomed = target.pid().clone();
    let (late, late_rx) = mpsc::channel();
    let (left, gone) = caller()
        .block_on(node.with_process(async |ctx| {
            let read = ctx
                .send_after(&doomed, atom("late"), Duration::from_secs(30))
                .expect("arm read timer");
            let cancel = ctx
                .start_timer(&doomed, atom("late"), Duration::from_secs(30))
                .expect("arm cancel timer");
            let left = ctx.read_timer(&read).expect("read");
            let monitor = ctx.monitor(&doomed).expect("monitor");
            ctx.exit(&doomed, "kill").expect("kill");
            match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                Ok(Delivery::Down {
                    mref,
                    object,
                    reason_atom,
                    ..
                }) => {
                    assert_eq!(
                        mref,
                        monitor.reference().clone(),
                        "the DOWN names the killed target's monitor"
                    );
                    assert_eq!(
                        object,
                        DownObject::Pid(doomed.clone()),
                        "the DOWN names the killed target"
                    );
                    assert_eq!(
                        reason_atom.as_deref(),
                        Some("killed"),
                        "`exit/2` with `kill` reports reason `killed`"
                    );
                }
                other => panic!("expected a DOWN for the killed target, got {other:?}"),
            }
            // OTP: `read_timer/1` and `cancel_timer/1` return `false`.
            let gone = (
                ctx.read_timer(&read).expect("read"),
                ctx.cancel_timer(&cancel).expect("cancel"),
                ctx.cancel_timer(&read).expect("cancel"),
            );
            (left, gone)
        }))
        .expect("body returns");
    assert!(
        left.is_some_and(|d| d > Duration::from_secs(20)),
        "{left:?}"
    );
    assert_eq!(gone, (None, None, None));

    // A timer outlives the process that armed it and fires once.
    let receiver = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let mut got = Vec::new();
            while let Ok(Delivery::Info(tag)) =
                ctx.recv_timeout::<Atom>(Duration::from_millis(500)).await
            {
                got.push(tag);
            }
            let _ = late.send(got);
            Ok(())
        }))
        .expect("receiver starts")
        .pid()
        .clone();
    caller()
        .block_on(node.with_process(async |ctx| {
            ctx.send_after(&receiver, atom("from_gone"), Duration::from_millis(50))
                .expect("arm");
        }))
        .expect("arming body returns");
    assert_eq!(
        late_rx.recv_timeout(TIMEOUT).expect("receiver reports"),
        vec![atom("from_gone")]
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn signals_queued_before_a_dropped_body_are_sent_once() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let (linked, linked_seen) = recorder(&node, Duration::from_millis(500));
    let (unlinked, unlinked_seen) = recorder(&node, Duration::from_millis(500));
    drop_body_after(&node, Duration::from_millis(100), async |ctx| {
        ctx.link(&linked).expect("link");
        ctx.exit(&linked, "first").expect("exit");
        ctx.link(&unlinked).expect("link");
        ctx.unlink(&unlinked).expect("unlink");
    });
    // The exit signal arrives, then the link carries the body's `kill` as
    // `killed`; the removed link carries nothing.
    assert_eq!(
        linked_seen.recv_timeout(TIMEOUT).expect("linked reports"),
        vec!["EXIT first", "EXIT killed"]
    );
    assert_eq!(
        unlinked_seen
            .recv_timeout(TIMEOUT)
            .expect("unlinked reports"),
        Vec::<String>::new()
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// The test reads the target's monitors with `erlang:process_info/2`, which needs
// BEAM. A native-only VM has no way to name another process's monitors; its exit
// path sends the same demonitors (`terminate_slot` in `native_pool.rs`).
#[cfg(feature = "beam-std")]
#[test]
fn a_monitor_from_a_dropped_body_does_not_outlive_it() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let target = waiter(&node);
    let watched = target.pid().clone();
    let monitored_by = || -> Vec<Pid> {
        let (_, pids) = node
            .eval_blocking::<_, (Atom, Vec<Pid>)>(
                "erlang",
                "process_info",
                &[
                    OwnedTerm::encode(&watched).expect("pid"),
                    OwnedTerm::from_atom(atom("monitored_by")),
                ],
                TIMEOUT,
            )
            .expect("process_info");
        pids
    };
    let wait_until = |installed: bool, observer: &Pid| {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let holders = monitored_by();
            if holders.contains(observer) == installed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "monitored_by stayed {holders:?}, wanted the observer present = {installed}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let observer = std::cell::RefCell::new(None);
    // The body checks synchronously, so the drop cannot cut that check short.
    drop_body_after(&node, Duration::from_millis(100), async |ctx| {
        ctx.monitor(&watched).expect("monitor");
        let me = ctx.self_pid();
        // The target holds the monitor before the body is dropped. The query
        // blocks, so it runs off this caller's runtime.
        std::thread::scope(|scope| {
            scope
                .spawn(|| wait_until(true, &me))
                .join()
                .expect("the monitor is installed");
        });
        *observer.borrow_mut() = Some(me);
    });
    let observer = observer.take().expect("the body installed its monitor");
    wait_until(false, &observer);
    assert!(target.is_alive());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn installed_monitors_hear_of_an_exit_before_queued_ones() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();
    // The target's last turn blocks its scheduler until told to return, so a
    // monitor sent meanwhile stays queued in its inbox, undrained, when it exits.
    let (in_last_turn_tx, in_last_turn) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let target = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>().await;
            in_last_turn_tx.send(()).expect("test listens");
            release_rx.recv().expect("test releases");
            Ok(())
        }))
        .expect("target starts");
    let target_pid = target.pid();
    let (installed, queued, order) = caller()
        .block_on(node.with_process(async |ctx| {
            let installed = ctx.monitor(&target_pid).expect("monitor");
            ctx.send(target_pid.clone(), atom("go")).expect("send go");
            in_last_turn.recv().expect("target in its last turn");
            let queued = ctx.monitor(&target_pid).expect("second monitor");
            // The monitor goes out with this process's next send: once a marker
            // sent to itself arrives, the request waits in the target's inbox.
            ctx.send(ctx.self_pid(), atom("sent"))
                .expect("send the marker");
            loop {
                match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                    Ok(Delivery::Info(term)) if term.as_atom() == Some(atom("sent")) => break,
                    Ok(_) => {}
                    Err(error) => panic!("no marker: {error:?}"),
                }
            }
            release.send(()).expect("release the target");
            let mut order = Vec::new();
            while order.len() < 2 {
                match ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await {
                    Ok(Delivery::Down {
                        mref, reason_atom, ..
                    }) => order.push((mref, reason_atom)),
                    Ok(_) => {}
                    Err(error) => panic!("no DOWN: {error:?}"),
                }
            }
            (installed, queued, order)
        }))
        .expect("body returns");
    // OTP tells the monitors the process held before it answers signals still
    // queued for it, which get `noproc`.
    assert_eq!(
        order,
        [
            (installed.reference().clone(), Some("normal".to_owned())),
            (queued.reference().clone(), Some("noproc".to_owned())),
        ]
    );
    assert_eq!(
        vm.stop_blocking(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}
