//! End-to-end proofs of the thread process tier (v0.8 D2, Home 4): a
//! `ProcessSpec::thread` OS-thread process that IS a pid, answering a
//! `Node::call_blocking` through its process context (genuine blocking in the body), the
//! `recv_timeout` idiom doing real blocking work, and the bounded-pool
//! saturation backpressure (P6). Real seams throughout: a `SchedulerRuntime`, the C1
//! spawn seam, a real OS thread per process, and the alias-form gen_call reply.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    ProcessSpec, RecvTimeout, SchedulerRuntime, SelectedNativeExitSource, SpawnError, TryRecvError,
};
use dreamvm_messaging::{Delivery, Request, Sig};
use dreamvm_nif::{
    Bytes, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
#[cfg(not(feature = "beam"))]
use dreamvm_sched::Scheduler;
use dreamvm_term::Pid as DreamPid;
use erly_symbols::{Atom, NodeName};

#[cfg(feature = "beam")]
const NODE: &str = "dream@127.0.0.1";
#[cfg(not(feature = "beam"))]
const NODE: &str = "nonode@nohost";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> T {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve exact owned reason cursor")),
            OwnedDecodeProgress::Ready { value, .. } => return value,
            _ => panic!("decode the exact owned process reason"),
        };
    }
}

fn vm_with_ceiling(ceiling: usize) -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let sched = Scheduler::new();
    SchedulerRuntime::spawn_with_thread_ceiling(sched, ceiling).expect("scheduler runtime starts")
}

#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct MulReq {
    a: i64,
    b: i64,
}

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct InitFailure {
    code: u64,
}

#[derive(Debug, PartialEq, Eq, Decode)]
#[term(tuple)]
struct RustPanic {
    message: Bytes,
}

#[test]
fn process_summary_keeps_unread_thread_messages_in_resident_mailbox() {
    let vm = vm_with_ceiling(4);
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            release_rx.recv().expect("test releases process body");
            assert!(ctx.recv::<i64>().is_some());
            assert!(ctx.recv::<i64>().is_some());
            Ok(())
        }))
        .expect("spawn thread process");

    process.send_blocking(1_i64).expect("send first message");
    process.send_blocking(2_i64).expect("send second message");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let summary = process
            .summary_blocking()
            .expect("scheduler answers")
            .expect("process remains alive");
        if summary.pending_message_count == 2 && summary.message_queue_len == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unread messages never became visible in the resident mailbox: {summary:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    release_tx.send(()).expect("release process body");
}

#[test]
fn thread_context_reports_the_runtime_signal_capability() {
    let vm = vm_with_ceiling(1);
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        seen_tx
            .send(ctx.trap_signal(Sig::Winch))
            .expect("report signal subscription");
        Ok(())
    }))
    .expect("spawn signal subscriber");

    let result = seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("signal subscription completes");
    #[cfg(feature = "beam")]
    assert_eq!(result, Ok(()));
    #[cfg(not(feature = "beam"))]
    assert_eq!(
        result,
        Err(dreamvm_messaging::ProcessEffectError::SignalUnsupported)
    );
    drop(vm);
}

#[test]
fn thread_context_exit_delivers_exact_reason_and_ignores_absent_pid() {
    let vm = vm_with_ceiling(2);
    let node = vm.node().clone();
    let (reason_tx, reason_rx) = std::sync::mpsc::channel();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                match ctx.recv::<i64>() {
                    Some(Delivery::Exit { reason, .. }) => {
                        reason_tx
                            .send(decode_owned::<i64>(reason))
                            .expect("report exit reason");
                    }
                    other => panic!("expected direct EXIT delivery, got {other:?}"),
                }
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("spawn trapping target");
    let target_pid = target.pid().clone();
    let absent = node
        .try_assume_pid_scope(erly_symbols::Pid::new(atom(NODE), (1 << 28) - 1 - 20, 0, 0))
        .expect("the absent PID is valid in this VM's local identity range")
        .pid()
        .clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.exit(absent, atom("normal"))
            .expect("an absent local pid is a successful no-op");
        done_tx
            .send(ctx.exit(target_pid, 84_i64))
            .expect("report exit result");
        Ok(())
    }))
    .expect("spawn exit sender");

    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("exit operation completes"),
        Ok(())
    );
    assert_eq!(
        reason_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trapping target receives EXIT"),
        84
    );
    drop(vm);
}

#[test]
fn thread_context_reports_remote_exit_capability() {
    let vm = vm_with_ceiling(1);
    let node = vm.node().clone();
    let remote = DreamPid::external(erly_symbols::Pid::new(atom("peer@127.0.0.1"), 42, 0, 1));
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        seen_tx
            .send(ctx.exit(remote, atom("shutdown")))
            .expect("report remote capability");
        Ok(())
    }))
    .expect("spawn exit sender");

    let result = seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("remote exit operation completes");
    #[cfg(feature = "beam")]
    assert_eq!(result, Ok(()));
    #[cfg(not(feature = "beam"))]
    assert_eq!(
        result,
        Err(dreamvm_messaging::ProcessEffectError::RemoteUnsupported)
    );
    drop(vm);
}

#[test]
fn thread_self_exit_is_terminal_and_monitors_receive_exact_reasons() {
    let cases = [
        ("normal", OwnedTerm::portable_atom(atom("normal"))),
        (
            "arbitrary",
            OwnedTerm::portable_small(77).expect("portable reason"),
        ),
        ("kill", OwnedTerm::portable_atom(atom("killed"))),
    ];

    for (label, expected) in cases {
        let vm = vm_with_ceiling(2);
        let node = vm.node().clone();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let resumed = Arc::new(AtomicBool::new(false));
        let resumed_in_body = Arc::clone(&resumed);
        let sender = node
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                release_rx.recv().expect("release self exit");
                let own = ctx.self_pid();
                let exit = match label {
                    "normal" => ctx.exit(own, atom("normal")),
                    "arbitrary" => ctx.exit(own, 77_i64),
                    "kill" => ctx.exit(own, atom("kill")),
                    _ => unreachable!("the fixture enumerates its self-exit cases"),
                };
                exit.expect("self exit is accepted");
                resumed_in_body.store(true, Ordering::SeqCst);
                Ok(())
            }))
            .expect("spawn self-exiting thread process");

        let sender_pid = sender.pid().clone();
        let (armed_tx, armed_rx) = std::sync::mpsc::channel();
        let (down_tx, down_rx) = std::sync::mpsc::channel();
        node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let monitor = ctx.monitor(sender_pid).expect("monitor sender");
            ctx.ready();
            armed_tx.send(()).expect("report monitor armed");
            match ctx.recv::<i64>() {
                Some(Delivery::Down { mref, reason, .. }) => {
                    assert_eq!(mref, *monitor.as_ref());
                    down_tx.send(reason).expect("report exact DOWN reason");
                }
                other => panic!("expected sender DOWN, got {other:?}"),
            }
            Ok(())
        }))
        .expect("spawn thread observer");

        armed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("monitor is armed before self exit");
        release_tx.send(()).expect("release self exit");
        let observed = down_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("monitor receives self exit");
        assert_eq!(
            dreamvm_etf::owned_to_etf(observed).expect("project observed DOWN reason"),
            dreamvm_etf::owned_to_etf(expected).expect("project expected DOWN reason"),
            "wrong monitor reason for {label} self exit"
        );
        assert!(
            !resumed.load(Ordering::SeqCst),
            "thread body resumed after {label} self exit"
        );
        drop(vm);
    }
}

#[test]
fn trapping_thread_self_exit_returns_and_delivers_exit() {
    let vm = vm_with_ceiling(1);
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(
        ProcessSpec::thread(move |mut ctx| {
            let own = ctx.self_pid();
            ctx.exit(own.clone(), atom("normal"))
                .expect("trapped self exit is accepted");
            match ctx.recv::<i64>() {
                Some(Delivery::Exit { pid, reason }) => {
                    assert_eq!(pid, own);
                    let reason: Atom = decode_owned(reason);
                    seen_tx
                        .send(reason.as_str().to_owned())
                        .expect("report trapped self exit");
                }
                other => panic!("expected trapped self EXIT, got {other:?}"),
            }
            Ok(())
        })
        .trap_exit(true),
    )
    .expect("spawn trapping thread process");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trapping process receives its own EXIT"),
        "normal"
    );
    drop(vm);
}

#[test]
fn thread_tier_serves_a_call_through_its_context_with_blocking_recv() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    // An OS-thread process: block on recv() and answer as that process.
    let spec = ProcessSpec::thread(move |mut ctx| {
        loop {
            match ctx.recv::<MulReq>() {
                None => return Ok(()),
                Some(Delivery::Call { msg, from }) => {
                    let _ = ctx.reply(from, msg.a * msg.b);
                }
                Some(_) => {}
            }
        }
    });

    let pid = node.spawn_process_blocking(spec).expect("spawn multiplier");
    let reply: i64 = node
        .call_blocking(
            pid,
            MulReq { a: 6, b: 7 },
            std::time::Duration::from_secs(2),
        )
        .expect("call multiplier");
    assert_eq!(reply, 42);

    drop(vm);
}

#[test]
fn thread_context_sends_a_typed_message() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::thread(move |mut ctx| {
            if let Some(Delivery::Info(value)) = ctx.recv::<u64>() {
                seen_tx.send(value).expect("report received value");
            }
            Ok(())
        })
        .registered(atom("thread_send_target")),
    )
    .expect("spawn send target");

    node.spawn_process_blocking(
        ProcessSpec::thread(move |ctx| {
            ctx.send(
                (
                    atom("thread_send_target"),
                    NodeName::parse(NODE).expect("valid node name"),
                ),
                42_u64,
            )
            .expect("send from thread body");
            Ok(())
        })
        .registered(atom("thread_sender")),
    )
    .expect("spawn thread sender");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("target receives message"),
        42
    );
    drop(vm);
}

#[test]
fn thread_context_probe_distinguishes_empty_and_queued_messages() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    let process = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                assert!(matches!(ctx.probe::<u64>(), Err(TryRecvError::Empty)));
                seen_tx.send("empty").expect("report empty mailbox");
                release_rx.recv().expect("release receive poll");
                let delivery = loop {
                    match ctx.probe::<u64>() {
                        Err(TryRecvError::Empty) => std::thread::yield_now(),
                        result => break result,
                    }
                };
                assert!(matches!(delivery, Ok(Delivery::Info(42))));
                assert!(matches!(ctx.probe::<u64>(), Err(TryRecvError::Empty)));
                seen_tx.send("drained").expect("report drained mailbox");
                Ok(())
            })
            .registered(atom("thread_probe")),
        )
        .expect("spawn thread mailbox poller");

    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        "empty"
    );
    process.send_blocking(42_u64).expect("queue message");
    release_tx.send(()).expect("release mailbox poller");
    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        "drained"
    );
    drop(vm);
}

#[test]
fn thread_context_owns_scheduler_timers() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::thread(move |mut ctx| {
            let own = ctx.self_pid();
            let cancelled = ctx
                .send_after(own.clone(), Duration::from_secs(60), 99_u64)
                .expect("arm cancellable timer");
            assert!(ctx.read_timer(&cancelled).expect("read timer").is_some());
            assert!(
                ctx.cancel_timer(&cancelled)
                    .expect("cancel timer")
                    .is_some()
            );
            assert_eq!(ctx.read_timer(&cancelled).expect("read cancelled"), None);

            ctx.send_after(own, Duration::from_millis(10), 42_u64)
                .expect("arm firing timer");
            if let Some(Delivery::Info(value)) = ctx.recv::<u64>() {
                seen_tx.send(value).expect("report timer message");
            }
            Ok(())
        })
        .registered(atom("thread_timer_owner")),
    )
    .expect("spawn thread timer owner");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timer message arrives"),
        42
    );
    drop(vm);
}

#[test]
fn thread_context_can_link_to_a_live_process() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    let (cancel_release_tx, cancel_release_rx) = std::sync::mpsc::channel::<()>();
    let cancelled = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let _ = cancel_release_rx.recv();
                Err(SelectedNativeExitSource::shutdown(
                    "thread_monitor_done".to_owned(),
                ))
            })
            .registered(atom("thread_monitor_target")),
        )
        .expect("spawn thread monitor target");
    let (target_release_tx, target_release_rx) = std::sync::mpsc::channel::<()>();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let _ = target_release_rx.recv();
                Err(SelectedNativeExitSource::shutdown(
                    "thread_target_done".to_owned(),
                ))
            })
            .registered(atom("thread_link_target")),
        )
        .expect("spawn thread target");

    let (armed_tx, armed_rx) = std::sync::mpsc::channel::<()>();
    let (exit_tx, exit_rx) = std::sync::mpsc::channel::<()>();
    let cancelled_pid = cancelled.pid().clone();
    let target_pid = target.pid().clone();
    let observer = ProcessSpec::thread(move |mut ctx| {
        let monitor = ctx
            .monitor(cancelled_pid)
            .expect("monitor live thread process");
        assert!(ctx.demonitor(&monitor).expect("demonitor active monitor"));
        assert!(!ctx.demonitor(&monitor).expect("repeat demonitor"));
        ctx.link(target_pid).expect("link live thread process");
        ctx.ready();
        armed_tx.send(()).expect("report link armed");
        loop {
            match ctx.recv::<i64>() {
                Some(Delivery::Exit { .. }) => {
                    exit_tx.send(()).expect("report linked exit");
                    return Ok(());
                }
                Some(Delivery::Down { .. }) => {
                    panic!("demonitored thread target must not deliver DOWN")
                }
                None => return Ok(()),
                Some(_) => {}
            }
        }
    })
    .registered(atom("thread_link_observer"))
    .trap_exit(true);
    node.spawn_process_blocking(observer)
        .expect("spawn thread observer");

    armed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("thread observer linked");
    cancel_release_tx
        .send(())
        .expect("release demonitored thread target");
    target_release_tx.send(()).expect("release linked target");
    exit_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("thread observer receives linked exit");
    drop(vm);
}

#[test]
fn thread_context_unlink_is_idempotent_and_stops_exit_delivery() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                release_rx.recv().ok();
                Err(SelectedNativeExitSource::shutdown("unlinked".to_owned()))
            })
            .registered(atom("thread_unlink_target")),
        )
        .expect("spawn unlink target");

    let target_pid = target.pid().clone();
    let absent = node
        .try_assume_pid_scope(erly_symbols::Pid::new(atom(NODE), (1 << 28) - 1 - 12, 0, 0))
        .expect("the absent PID is valid in this VM's local identity range")
        .pid()
        .clone();
    let (armed_tx, armed_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let observer = ProcessSpec::thread(move |mut ctx| {
        ctx.link(target_pid.clone()).expect("link target");
        ctx.unlink(target_pid).expect("unlink target");
        ctx.unlink(absent)
            .expect("unlinking a missing local pid is idempotent");
        ctx.ready();
        armed_tx.send(()).expect("report unlink complete");

        assert!(
            matches!(
                ctx.recv_timeout::<i64>(Duration::from_millis(200)),
                Err(RecvTimeout::Timeout)
            ),
            "the unlinked exit must not be delivered"
        );
        done_tx.send(()).expect("report quiet mailbox");
        Ok(())
    })
    .registered(atom("thread_unlink_observer"))
    .trap_exit(true);
    node.spawn_process_blocking(observer)
        .expect("spawn unlink observer");

    armed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("observer unlinked before target exit");
    release_tx.send(()).expect("release unlinked target");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("observer saw no linked exit");
    drop(vm);
}

#[test]
fn thread_tier_recv_timeout_idiom_does_real_blocking_work() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();
    // The recv_timeout idiom: wake periodically to do real blocking work
    // (std::thread::sleep) and still answer a call when one arrives.
    let spec = ProcessSpec::thread(move |mut ctx| {
        loop {
            match ctx.recv_timeout::<MulReq>(Duration::from_millis(25)) {
                Ok(Delivery::Call { msg, from }) => {
                    let _ = ctx.reply(from, msg.a * msg.b);
                }
                Ok(_) => {}
                Err(RecvTimeout::Timeout) => {
                    // Genuine blocking work is legal on this tier.
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(RecvTimeout::Closed) => return Ok(()),
            }
        }
    })
    .registered(atom("ticker"));

    let pid = node.spawn_process_blocking(spec).expect("spawn ticker");
    let reply: i64 = node
        .call_blocking(
            pid,
            MulReq { a: 7, b: 3 },
            std::time::Duration::from_secs(2),
        )
        .expect("call ticker");
    assert_eq!(reply, 21);

    drop(vm);
}

#[test]
fn thread_pool_saturates_at_the_ceiling_then_frees_on_exit() {
    // Ceiling of 1: one thread-tier process at a time.
    let vm = vm_with_ceiling(1);
    let node = vm.node().clone();

    // A hog: acks init immediately (so spawn returns), then holds its permit
    // until the test explicitly releases it. An explicit gate (vs a fixed
    // ~250ms sleep) means the saturation assertion below cannot race the hog's
    // hold window under heavy oversubscription -- the permit is provably still
    // held when `overflow` is spawned.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let hog = ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let _ = release_rx.recv();
        Ok(())
    })
    .registered(atom("hog"));
    node.spawn_process_blocking(hog).expect("spawn the hog");

    // A second spawn while the hog holds the only permit reports the ceiling
    // directly instead of queueing silently.
    let overflow = ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        Ok(())
    })
    .registered(atom("overflow"));
    assert!(
        matches!(
            node.spawn_process_blocking(overflow),
            Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
        ),
        "spawning past the ceiling must report ThreadPoolSaturated"
    );

    // Release the hog; its permit frees and a later spawn succeeds.
    release_tx.send(()).expect("release the hog");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut freed = false;
    while Instant::now() < deadline {
        let after = ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            Ok(())
        })
        .registered(atom("after"));
        match node.spawn_process_blocking(after) {
            Ok(_) => {
                freed = true;
                break;
            }
            Err(SpawnError::ThreadPoolSaturated { ceiling: 1 }) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(other) => panic!("unexpected spawn error: {other:?}"),
        }
    }
    assert!(
        freed,
        "a thread-tier slot should free after the hog exits, letting a spawn succeed"
    );

    drop(vm);
}

#[test]
fn thread_body_err_before_ack_is_a_typed_init_failure() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();

    // The exit contract holds on the thread tier too: an Err before ack is a
    // typed InitFailed (P3), and the permit is returned.
    let spec =
        ProcessSpec::thread(|_ctx| Err(SelectedNativeExitSource::stop(InitFailure { code: 42 })))
            .registered(atom("bad_thread_init"));
    match node.spawn_process_blocking(spec) {
        Err(SpawnError::InitFailed { reason }) => {
            assert_eq!(
                decode_owned::<InitFailure>(reason),
                InitFailure { code: 42 }
            )
        }
        other => panic!("a thread body Err before ack must be InitFailed, got {other:?}"),
    }

    drop(vm);
}

#[test]
fn thread_body_panic_before_ack_preserves_the_rust_panic_reason() {
    let vm = vm_with_ceiling(4);
    let node = vm.node().clone();

    let spec = ProcessSpec::thread(|_ctx| {
        panic!("kaboom in thread init");
    })
    .registered(atom("panic_thread_init"));
    match node.spawn_process_blocking(spec) {
        Err(SpawnError::InitFailed { reason }) => assert_eq!(
            decode_owned::<RustPanic>(reason),
            RustPanic {
                message: Bytes::from(b"kaboom in thread init".to_vec())
            }
        ),
        other => panic!("a pre-ack thread panic must be InitFailed, got {other:?}"),
    }

    drop(vm);
}

#[test]
fn thread_creation_failure_preserves_io_source_and_releases_the_name() {
    let vm = vm_with_ceiling(1);
    let node = vm.node().clone();
    let name = Atom::from_utf8(b"invalid\0thread").expect("NUL is valid in an atom");
    let error = node
        .spawn_process_blocking(
            ProcessSpec::thread(|mut ctx| {
                ctx.ready();
                Ok(())
            })
            .registered(name.clone()),
        )
        .expect_err("OS thread names reject NUL bytes");

    match error {
        SpawnError::ThreadCreation { source } => {
            assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
        }
        other => panic!("expected ThreadCreation, got {other:?}"),
    }

    node.spawn_process_blocking(ProcessSpec::async_task(|_| async { Ok(()) }).registered(name))
        .expect("failed thread creation releases its provisional process and name");
    drop(vm);
}

#[cfg(feature = "beam")]
mod same_pid_apply {
    use super::*;

    fn runtime(ceiling: usize) -> SchedulerRuntime {
        let mut scheduler = common::scheduler_on_node(
            AtomTable::default(),
            BifTable::new(),
            Some("thread-apply@host"),
        );
        for fixture in [
            "convergence_apply_identity",
            "convergence_apply_mailbox",
            "convergence_apply_pdict",
            "convergence_apply_exception",
            "convergence_mixed_target",
            "otp/lists",
            "otp/erlang",
        ] {
            let parsed =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
            let module = dreamvm_ir::lower(&parsed, &BifTable::new()).unwrap();
            let activated = scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap();
            scheduler.register_module(activated);
        }
        SchedulerRuntime::spawn_with_thread_ceiling(scheduler, ceiling).unwrap()
    }

    fn name(value: &str) -> OwnedTerm {
        OwnedTerm::portable_atom(atom(value))
    }

    #[test]
    fn thread_apply_preserves_original_thread_pid_mailbox_and_dictionary() {
        let runtime = runtime(1);
        let (done, done_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let process = runtime.node().spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let thread = std::thread::current().id();
            let pid = ctx.self_pid();
            let result = ctx.apply(atom("convergence_apply_identity"), atom("target_self"), vec![]).unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Pid(pid.to_erly()));
            let _ = ctx.apply(atom("convergence_apply_pdict"), atom("write"), vec![name("shared"), name("kept")]).unwrap();
            ctx.send(pid.clone(), (atom("left"), 1_u64)).unwrap();
            ctx.send(pid.clone(), (atom("chosen"), 2_u64)).unwrap();
            ctx.send(pid.clone(), (atom("left"), 3_u64)).unwrap();
            let taken = ctx.apply(atom("convergence_apply_mailbox"), atom("take"), vec![name("chosen")]).unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(taken).unwrap(), erly_etf::Term::SmallInteger(2));
            let retained = ctx.apply(atom("convergence_apply_pdict"), atom("read"), vec![name("shared")]).unwrap();
            for function in ["yield_then_self", "gc_then_self"] {
                let result = ctx.apply(atom("convergence_mixed_target"), atom(function), vec![]).unwrap();
                assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), erly_etf::Term::Pid(pid.to_erly()));
                assert_eq!(std::thread::current().id(), thread, "apply returns to original OS thread");
            }
            assert_eq!(dreamvm_etf::owned_to_etf(retained).unwrap(), erly_etf::Term::Atom(atom("kept")));
            for expected in [1, 3] {
                assert!(matches!(ctx.recv::<(Atom, u64)>(), Some(Delivery::Info((tag, value))) if tag == atom("left") && value == expected));
            }
            let _ = ctx.apply(atom("convergence_apply_mailbox"), atom("post_send"), vec![]).unwrap();
            assert!(matches!(ctx.recv::<(Atom, u64)>(), Some(Delivery::Info((tag, 42))) if tag == atom("post")));
            let read = ctx.apply(atom("convergence_apply_pdict"), atom("read"), vec![name("shared")]).unwrap();
            assert_eq!(dreamvm_etf::owned_to_etf(read).unwrap(), erly_etf::Term::Atom(atom("kept")));
            done.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        })).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("same-pid thread returns through real BEAM and native mail");
        assert!(matches!(
            runtime
                .node()
                .spawn_process_blocking(ProcessSpec::thread(|_| Ok(()))),
            Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
        ));
        assert!(process.summary_blocking().unwrap().is_some());
        release.send(()).unwrap();
    }

    #[test]
    fn thread_fun_apply_preserves_original_home_and_captured_roots() {
        let runtime = runtime(1);
        let (done, received) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        runtime
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                let thread = std::thread::current().id();
                let pid = ctx.self_pid();
                let small = |value| OwnedTerm::portable_small(value).unwrap();
                let _ = ctx
                    .apply(
                        atom("convergence_apply_pdict"),
                        atom("write"),
                        vec![name("retained_key"), name("thread_dictionary")],
                    )
                    .unwrap();
                ctx.send(pid.clone(), 99_u64).unwrap();
                let capture = ctx
                    .apply(atom("lists"), atom("seq"), vec![small(300), small(302)])
                    .unwrap();
                let fun = ctx
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("captured_fun"),
                        vec![capture],
                    )
                    .unwrap();
                let _ = ctx
                    .apply(
                        atom("convergence_mixed_target"),
                        atom("gc_then_self"),
                        vec![],
                    )
                    .unwrap();
                let result = ctx.apply_fun(fun, vec![small(37)]).unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(result).unwrap(),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Pid(pid.to_erly()),
                        erly_etf::Term::List {
                            elements: (300..=302).map(erly_etf::Term::Integer).collect(),
                            tail: Box::new(erly_etf::Term::Nil),
                        },
                        erly_etf::Term::SmallInteger(37),
                        erly_etf::Term::Atom(atom("thread_dictionary")),
                    ])
                );
                assert_eq!(std::thread::current().id(), thread);
                let error = ctx.apply_fun_caught(small(7), vec![]).unwrap_err();
                let dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                } = error
                else {
                    panic!("ordinary caught badfun");
                };
                assert_eq!(class, atom("error"));
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reason).unwrap(),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(atom("badfun")),
                        erly_etf::Term::SmallInteger(7),
                    ])
                );
                assert!(!stacktrace.is_portable_nil());
                let external = ctx
                    .apply(
                        atom("convergence_apply_identity"),
                        atom("external_fun"),
                        vec![],
                    )
                    .unwrap();
                let result = ctx.apply_fun(external, vec![]).unwrap();
                assert_eq!(
                    dreamvm_etf::owned_to_etf(result).unwrap(),
                    erly_etf::Term::Pid(pid.to_erly())
                );
                assert_eq!(std::thread::current().id(), thread);
                assert!(matches!(ctx.recv::<u64>(), Some(Delivery::Info(99))));
                done.send(()).unwrap();
                released.recv().unwrap();
                Ok(())
            }))
            .unwrap();
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("real fun returns to original thread");
        assert!(matches!(
            runtime
                .node()
                .spawn_process_blocking(ProcessSpec::thread(|_| Ok(()))),
            Err(SpawnError::ThreadPoolSaturated { ceiling: 1 })
        ));
        release.send(()).unwrap();
    }

    #[test]
    fn thread_caught_apply_preserves_errors_and_reuses_its_context() {
        let runtime = runtime(1);
        let (done, done_rx) = std::sync::mpsc::channel();
        runtime
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                let thread = std::thread::current().id();
                for (function, class, reason) in [
                    ("raise_error", "error", "boom"),
                    ("raise_throw", "throw", "thrown"),
                    ("raise_exit", "exit", "exited"),
                ] {
                    let error = ctx
                        .apply_caught(atom("convergence_apply_exception"), atom(function), vec![])
                        .unwrap_err();
                    let dreamvm_host_runtime::ProcessApplyError::Exception {
                        class: observed_class,
                        reason: observed_reason,
                        stacktrace,
                    } = error
                    else {
                        panic!("expected caught BEAM exception");
                    };
                    assert_eq!(observed_class, atom(class));
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(observed_reason).unwrap(),
                        erly_etf::Term::Atom(atom(reason))
                    );
                    assert!(!stacktrace.is_portable_nil());
                    assert_eq!(std::thread::current().id(), thread);
                }
                let failure = ctx
                    .apply_caught(atom("missing_thread_target"), atom("run"), vec![])
                    .unwrap_err();
                let dreamvm_host_runtime::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                } = failure
                else {
                    panic!("missing target follows ordinary caught undef");
                };
                assert_eq!(class, atom("error"));
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reason).unwrap(),
                    erly_etf::Term::Atom(atom("undef"))
                );
                let stack = dreamvm_etf::owned_to_etf(stacktrace).unwrap();
                let erly_etf::Term::List { elements, tail } = &stack else {
                    panic!("undef stack list");
                };
                assert_eq!(tail.as_ref(), &erly_etf::Term::Nil);
                let erly_etf::Term::Tuple(frame) = &elements[0] else {
                    panic!("undef frame tuple");
                };
                assert_eq!(
                    frame.as_slice(),
                    &[
                        erly_etf::Term::Atom(atom("missing_thread_target")),
                        erly_etf::Term::Atom(atom("run")),
                        erly_etf::Term::Nil,
                        erly_etf::Term::Nil,
                    ]
                );
                assert_eq!(std::thread::current().id(), thread);
                ctx.send(ctx.self_pid(), 43_u64).unwrap();
                assert!(matches!(ctx.recv::<u64>(), Some(Delivery::Info(43))));
                done.send(()).unwrap();
                Ok(())
            }))
            .unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("caught and missing targets preserve original thread");
    }
    #[test]
    fn thread_uncaught_apply_closes_its_original_context() {
        let runtime = runtime(1);
        let (done, done_rx) = std::sync::mpsc::channel();
        runtime
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                assert!(matches!(
                    ctx.apply(
                        atom("convergence_apply_exception"),
                        atom("raise_error"),
                        vec![]
                    ),
                    Err(dreamvm_host_runtime::ProcessApplyError::Closed)
                ));
                assert!(matches!(ctx.probe::<u64>(), Err(TryRecvError::Closed)));
                assert!(ctx.send(ctx.self_pid(), 1_u64).is_err());
                done.send(()).unwrap();
                Ok(())
            }))
            .unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("uncaught exception closes and wakes its original thread");
    }
}
