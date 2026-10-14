//! End-to-end tests for async Rust processes on a real scheduler runtime.

// Host bodies prove Send and Sync through the canonical Fragment and resident
// effect graph, matching the owning runtime crate's compiler recursion budget.
#![recursion_limit = "256"]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
#[cfg(not(feature = "beam"))]
use dreamvm_host_runtime::ProcessLimit;
use dreamvm_host_runtime::{
    PendingWorkLimit, PendingWorkLimits, ProcessSpec, RecvTimeout, SchedulerRuntime,
    SelectedNativeExitSource, SpawnError, TryRecvError,
};
use dreamvm_messaging::{Delivery, ProcessEffectError, Request, Sig};
use dreamvm_nif::{
    Bytes, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
#[cfg(not(feature = "beam"))]
use dreamvm_sched::Scheduler;
use dreamvm_term::Pid as DreamPid;
use erly_symbols::Atom;

#[cfg(feature = "beam")]
const NODE: &str = "dream@127.0.0.1";
#[cfg(not(feature = "beam"))]
const NODE: &str = "nonode@nohost";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> Result<T, String> {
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
                .map_err(|_| "reserve exact reason cursor".to_owned())?,
            OwnedDecodeProgress::Ready { value, .. } => return Ok(value),
            OwnedDecodeProgress::Failed { rejection, .. } => return Err(format!("{rejection:?}")),
            _ => return Err("unsupported owned decode capacity".to_owned()),
        };
    }
}

fn booted_vm() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let sched = Scheduler::new();
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

fn vm_with_process_limit(limit: u32) -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let sched = {
        let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
        let baseline =
            u32::try_from(sched.test_resident_count()).expect("test process count fits u32");
        sched.set_max_processes(baseline + limit);
        sched
    };
    #[cfg(not(feature = "beam"))]
    let sched = Scheduler::with_atom_table_and_runtime_limits(
        AtomTable::default(),
        ProcessLimit::new(limit).expect("test process limit is nonzero"),
        PendingWorkLimits::new(),
    );
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

#[test]
fn process_limit_rejects_native_spawn_then_recovers_after_exit() {
    let vm = vm_with_process_limit(1);
    let node = vm.node().clone();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();

    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        let _ = release_rx.await;
        Ok(())
    }))
    .expect("first process fits");

    let error = node
        .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            Ok(())
        }))
        .expect_err("the second process exceeds the VM limit");
    assert!(matches!(error, SpawnError::ProcessLimitReached));

    release_tx.send(()).expect("release first process");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            Ok(())
        })) {
            Ok(_) => break,
            Err(SpawnError::ProcessLimitReached) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("process limit did not recover after exit: {error:?}"),
        }
    }
}

#[test]
fn process_summary_keeps_unread_async_messages_in_resident_mailbox() {
    let vm = booted_vm();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            let _ = release_rx.await;
            assert!(ctx.recv::<i64>().await.is_some());
            assert!(ctx.recv::<i64>().await.is_some());
            Ok(())
        }))
        .expect("spawn async process");

    process.send_blocking(1_i64).expect("send first message");
    process.send_blocking(2_i64).expect("send second message");

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let summary = process
            .summary_blocking()
            .expect("scheduler answers")
            .expect("process remains alive");
        if summary.pending_message_count == 2 && summary.message_queue_len == 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "unread messages never became visible in resident mailbox: {summary:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    release_tx.send(()).expect("release process body");
}

#[test]
fn async_receive_timeout_leaves_the_mailbox_ready_for_the_next_message() {
    let vm = booted_vm();
    let (timed_out_tx, timed_out_rx) = std::sync::mpsc::channel();
    let (received_tx, received_rx) = std::sync::mpsc::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            assert!(matches!(
                ctx.recv_timeout::<u64>(Duration::from_millis(20)).await,
                Err(RecvTimeout::Timeout)
            ));
            timed_out_tx.send(()).expect("report timeout");
            let delivery = ctx
                .recv_timeout::<u64>(Duration::from_secs(2))
                .await
                .expect("receive after timeout");
            received_tx.send(delivery).expect("report delivery");
            Ok(())
        }))
        .expect("spawn async process");

    timed_out_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first receive times out");
    process.send_blocking(42_u64).expect("send after timeout");
    assert!(matches!(
        received_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second receive completes"),
        Delivery::Info(42)
    ));
}

#[test]
fn async_process_pending_limit_exits_owner_with_typed_reason() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                std::future::pending::<()>().await;
                Ok(())
            })
            .pending_work_limits(
                PendingWorkLimits::new()
                    .with_pending_messages(PendingWorkLimit::new(2).expect("valid process limit")),
            ),
        )
        .expect("spawn capped process");

    let target_pid = target.pid().clone();
    let (armed_tx, armed_rx) = std::sync::mpsc::channel();
    let (reason_tx, reason_rx) = std::sync::mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        let _monitor = ctx
            .monitor(target_pid)
            .await
            .expect("monitor capped process");
        ctx.ready();
        armed_tx.send(()).expect("report monitor armed");
        while let Some(delivery) = ctx.recv::<i64>().await {
            if let Delivery::Down { reason, .. } = delivery {
                reason_tx
                    .send(decode_owned::<(Atom, i64)>(reason))
                    .expect("report overflow reason");
                break;
            }
        }
        Ok(())
    }))
    .expect("spawn observer");
    armed_rx.recv().expect("monitor is armed");

    target.send_blocking(1_i64).expect("send first message");
    let forwarded_deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let summary = target
            .summary_blocking()
            .expect("scheduler answers")
            .expect("target remains live below the cap");
        if summary.pending_message_count == 1 && summary.message_queue_len == 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < forwarded_deadline,
            "first message was not resident below the cap: {summary:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    target.send_blocking(2_i64).expect("send second message");

    assert_eq!(
        reason_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("queue overflow terminates owner")
            .expect("decode overflow reason"),
        (atom("message_queue_overflow"), 2)
    );
}

/// `{A, B}` -> `A + B`. The codec `#[term(tuple)]` tagged form `{add_req, A, B}`,
/// so a native `.call()` and an Elixir `gen_server:call` would both land in the
/// server's one match arm.
#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct AddReq {
    a: i64,
    b: i64,
}

#[derive(Debug, PartialEq, Eq, Decode)]
#[term(tuple)]
struct Shutdown {
    reason: String,
}

#[derive(Debug, PartialEq, Eq, Decode)]
#[term(tuple)]
struct RustPanic {
    message: Bytes,
}

#[test]
fn async_tier_serves_a_call_through_its_context() {
    let vm = booted_vm();
    let node = vm.node().clone();
    // An async task that IS a pid: recv a Delivery::Call and answer as that
    // process. The first recv acks init, so spawn_process returns
    // as soon as the loop is live.
    let spec = ProcessSpec::async_task(move |mut ctx| async move {
        loop {
            match ctx.recv::<AddReq>().await {
                None => return Ok(()),
                Some(Delivery::Call { msg, from }) => {
                    let _ = ctx.reply(from, msg.a + msg.b);
                }
                Some(_) => {}
            }
        }
    });

    let pid = node.spawn_process_blocking(spec).expect("spawn adder");

    let reply: i64 = node
        .call_blocking(
            pid.clone(),
            AddReq { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .expect("call adder");
    assert_eq!(reply, 42);

    // A second call on the same live task (fresh alias each time).
    let again: i64 = node
        .call_blocking(
            pid,
            AddReq { a: 1, b: 2 },
            std::time::Duration::from_secs(2),
        )
        .expect("call adder again");
    assert_eq!(again, 3);

    drop(vm);
}

#[test]
fn async_context_sends_a_typed_message() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            if let Some(Delivery::Info(value)) = ctx.recv::<u64>().await {
                seen_tx.send(value).expect("report received value");
            }
            Ok(())
        })
        .registered(atom("async_send_target")),
    )
    .expect("spawn send target");

    node.spawn_process_blocking(
        ProcessSpec::async_task(move |ctx| async move {
            ctx.send(atom("async_send_target"), 42_u64)
                .expect("send from async body");
            Ok(())
        })
        .registered(atom("async_sender")),
    )
    .expect("spawn async sender");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("target receives message"),
        42
    );
    drop(vm);
}

#[cfg(feature = "beam")]
#[test]
fn async_context_routes_remote_lifecycle_effects() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let remote = DreamPid::external(erly_symbols::Pid::new(atom("peer@127.0.0.1"), 42, 0, 1));

    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            ctx.link(remote.clone()).await.expect("route remote link");
            ctx.unlink(remote.clone())
                .await
                .expect("route remote unlink");
            let monitor = ctx.monitor(remote).await.expect("route remote monitor");
            assert!(
                ctx.demonitor(&monitor)
                    .await
                    .expect("route remote demonitor")
            );
            seen_tx.send(()).expect("report lifecycle completion");
            Ok(())
        })
        .registered(atom("async_remote_lifecycle"))
        .trap_exit(true),
    )
    .expect("spawn remote lifecycle process");

    seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("remote lifecycle operations complete");
    drop(vm);
}

#[test]
fn async_context_subscribes_to_node_events() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            let snapshot = ctx.monitor_nodes().await.expect("monitor nodes");
            seen_tx.send(snapshot).expect("report node snapshot");
            Ok(())
        })
        .registered(atom("async_node_monitor")),
    )
    .expect("spawn node monitor");

    assert!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("node snapshot arrives")
            .is_empty(),
        "a fresh runtime has no connected peers"
    );
    drop(vm);
}

#[test]
fn async_context_reports_the_runtime_signal_capability() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        seen_tx
            .send(ctx.trap_signal(Sig::Winch).await)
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
    assert_eq!(result, Err(ProcessEffectError::SignalUnsupported));
    drop(vm);
}

#[test]
fn async_context_probe_distinguishes_empty_and_queued_messages() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    let process = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                assert!(matches!(ctx.probe::<u64>().await, Err(TryRecvError::Empty)));
                seen_tx.send("empty").expect("report empty mailbox");
                release_rx.await.expect("release receive poll");
                let delivery = loop {
                    match ctx.probe::<u64>().await {
                        Err(TryRecvError::Empty) => tokio::task::yield_now().await,
                        result => break result,
                    }
                };
                assert!(matches!(delivery, Ok(Delivery::Info(42))));
                assert!(matches!(ctx.probe::<u64>().await, Err(TryRecvError::Empty)));
                seen_tx.send("drained").expect("report drained mailbox");
                Ok(())
            })
            .registered(atom("async_try_recv")),
        )
        .expect("spawn async mailbox poller");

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
fn async_context_owns_scheduler_timers() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            let own = ctx.self_pid();
            let cancelled = ctx
                .send_after(own.clone(), Duration::from_secs(60), 99_u64)
                .await
                .expect("arm cancellable timer");
            assert!(
                ctx.read_timer(&cancelled)
                    .await
                    .expect("read timer")
                    .is_some()
            );
            assert!(
                ctx.cancel_timer(&cancelled)
                    .await
                    .expect("cancel timer")
                    .is_some()
            );
            assert_eq!(
                ctx.read_timer(&cancelled).await.expect("read cancelled"),
                None
            );

            ctx.send_after(own, Duration::from_millis(10), 42_u64)
                .await
                .expect("arm firing timer");
            if let Some(Delivery::Info(value)) = ctx.recv::<u64>().await {
                assert_eq!(value, 42);
            }

            let own = ctx.self_pid();
            let wrapped = ctx
                .start_timer(own, Duration::from_millis(10), 7_u64)
                .await
                .expect("arm wrapped timer");
            match ctx
                .recv::<(Atom, dreamvm_nif::Ref, u64)>()
                .await
                .expect("wrapped timer message")
            {
                Delivery::Info((tag, reference, value)) => {
                    assert_eq!(tag.as_str(), "timeout");
                    assert_eq!(reference, wrapped);
                    seen_tx.send(value).expect("report timer message");
                }
                _ => panic!("unexpected wrapped timer delivery"),
            }
            Ok(())
        })
        .registered(atom("async_timer_owner")),
    )
    .expect("spawn async timer owner");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timer message arrives"),
        7
    );
    drop(vm);
}

#[test]
fn init_ack_on_ready_for_a_loopless_body() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that never recvs: it acks explicitly with ready(), then parks. The
    // spawn must return Ok because ready() fired the ack.
    let spec = ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        // Park forever; the test tears the VM down. (recv would also ack, so we
        // avoid it to prove ready() alone unblocks the spawner.)
        std::future::pending::<()>().await;
        Ok(())
    })
    .registered(atom("ready_only"));

    let pid = node
        .spawn_process_blocking(spec)
        .expect("spawn acked via ready()");
    assert_eq!(pid.pid().node_atom().as_str(), NODE);
    drop(vm);
}

#[test]
fn init_ack_on_completion_for_a_fire_and_forget_body() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that completes immediately without recv/ready: completion acks init,
    // then the process exits normal. The spawn still returns Ok.
    let spec =
        ProcessSpec::async_task(move |_ctx| async move { Ok(()) }).registered(atom("fire_forget"));

    let pid = node
        .spawn_process_blocking(spec)
        .expect("spawn acked via completion");
    assert_eq!(pid.pid().node_atom().as_str(), NODE);
    drop(vm);
}

#[test]
fn init_err_before_ack_is_a_typed_init_failure() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // The body raises before acking: a typed InitFailed, NOT a generic crash.
    let spec = ProcessSpec::async_task(move |_ctx| async move {
        Err(SelectedNativeExitSource::shutdown("boom".to_owned()))
    })
    .registered(atom("bad_init"));

    match node.spawn_process_blocking(spec) {
        Err(SpawnError::InitFailed { reason }) => assert_eq!(
            decode_owned::<Shutdown>(reason),
            Ok(Shutdown {
                reason: "boom".to_owned()
            })
        ),
        other => panic!("an Err before ack must be InitFailed, got {other:?}"),
    }
    drop(vm);
}

#[test]
fn init_panic_before_ack_is_a_typed_init_failure() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A panic before ack is caught at the drive boundary and surfaces as
    // InitFailed with the rust_panic reason -- not a lost task, not a generic
    // crash.
    let spec = ProcessSpec::async_task(move |_ctx| async move {
        panic!("kaboom in init");
        #[allow(unreachable_code)]
        Ok(())
    })
    .registered(atom("panic_init"));

    let outcome = node.spawn_process_blocking(spec);
    match outcome {
        Err(SpawnError::InitFailed { reason }) => assert_eq!(
            decode_owned::<RustPanic>(reason),
            Ok(RustPanic {
                message: Bytes::from(b"kaboom in init".to_vec())
            })
        ),
        other => panic!("a pre-ack panic must be InitFailed, got {other:?}"),
    }
    drop(vm);
}

#[test]
fn trapping_peer_observes_a_linked_exit_as_delivery_exit() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = std::sync::mpsc::channel::<String>();

    // A trapping observer: on a linked EXIT it reads Delivery::Exit from its
    // mailbox (the signal folded in by drain_rust_host_signals), records the
    // reason, and returns. This is the P5 exit contract's trapping arm.
    let obs_spec = ProcessSpec::async_task(move |mut ctx| async move {
        loop {
            match ctx.recv::<i64>().await {
                None => return Ok(()),
                Some(Delivery::Exit { reason, .. }) => {
                    let _ = tx.send(format!(
                        "{:?}",
                        dreamvm_etf::owned_to_etf(reason).expect("project exact reason")
                    ));
                    return Ok(());
                }
                Some(_) => {}
            }
        }
    })
    .registered(atom("observer"))
    .trap_exit(true);
    let observer = node
        .spawn_process_blocking(obs_spec)
        .expect("spawn observer");

    // A worker linked to the observer: it acks init, then exits abnormally
    // post-ack. The abnormal exit propagates to the linked trapping observer.
    let worker_spec = ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        Err(SelectedNativeExitSource::shutdown("worker_done".to_owned()))
    })
    .registered(atom("worker"))
    .link_to_parent(observer);
    node.spawn_process_blocking(worker_spec)
        .expect("spawn worker");

    let seen = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the trapping observer received the linked exit");
    assert!(
        seen.contains("shutdown"),
        "the trapping peer should see the {{shutdown, _}} reason, got {seen:?}"
    );

    drop(vm);
}

#[test]
fn async_context_links_monitors_and_demonitors_live_processes() {
    let vm = booted_vm();
    let node = vm.node().clone();

    let (cancel_exit_tx, cancel_exit_rx) = tokio::sync::oneshot::channel::<()>();
    let cancel_target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let _ = cancel_exit_rx.await;
                Err(SelectedNativeExitSource::shutdown(
                    "cancelled_target".to_owned(),
                ))
            })
            .registered(atom("cancel_target")),
        )
        .expect("spawn target for demonitor");

    let (watched_exit_tx, watched_exit_rx) = tokio::sync::oneshot::channel::<()>();
    let watched_target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let _ = watched_exit_rx.await;
                Err(SelectedNativeExitSource::shutdown(
                    "watched_target".to_owned(),
                ))
            })
            .registered(atom("watched_target")),
        )
        .expect("spawn linked and monitored target");

    let (armed_tx, armed_rx) = std::sync::mpsc::channel::<()>();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel::<(bool, bool)>();
    let cancel_pid = cancel_target.pid().clone();
    let watched_pid = watched_target.pid().clone();
    let observer = ProcessSpec::async_task(move |mut ctx| async move {
        let cancelled = ctx.monitor(cancel_pid).await.expect("monitor live target");
        assert!(
            ctx.demonitor(&cancelled)
                .await
                .expect("demonitor live target"),
            "the first demonitor reports an active monitor"
        );
        assert!(
            !ctx.demonitor(&cancelled).await.expect("repeat demonitor"),
            "demonitor is idempotent and reports an inactive monitor"
        );

        ctx.link(watched_pid.clone())
            .await
            .expect("link live target");
        let watched = ctx
            .monitor(watched_pid)
            .await
            .expect("monitor linked target");
        ctx.ready();
        armed_tx.send(()).expect("report lifecycle effects armed");

        let mut saw_exit = false;
        let mut saw_down = false;
        while !(saw_exit && saw_down) {
            match ctx.recv::<i64>().await {
                Some(Delivery::Exit { .. }) => saw_exit = true,
                Some(Delivery::Down { mref, .. }) => {
                    assert_eq!(mref, *watched.as_ref());
                    saw_down = true;
                }
                None => return Ok(()),
                Some(_) => {}
            }
        }
        seen_tx
            .send((saw_exit, saw_down))
            .expect("report deliveries");
        Ok(())
    })
    .registered(atom("lifecycle_observer"))
    .trap_exit(true);
    node.spawn_process_blocking(observer)
        .expect("spawn lifecycle observer");

    armed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("observer armed lifecycle effects");
    cancel_exit_tx.send(()).expect("exit demonitored target");
    watched_exit_tx.send(()).expect("exit watched target");
    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("observer receives EXIT and DOWN"),
        (true, true)
    );

    drop(vm);
}

#[test]
fn async_context_reports_dead_link_and_delivers_dead_monitor_down() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let node_for_body = node.clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel::<()>();

    let observer = ProcessSpec::async_task(move |mut ctx| async move {
        let own = ctx.self_pid();
        let absent_for_body = node_for_body
            .try_assume_pid_scope(erly_symbols::Pid::new(
                own.node_atom(),
                (1 << 28) - 1 - 7,
                0,
                own.creation(),
            ))
            .expect("the absent PID belongs to the active local incarnation")
            .pid()
            .clone();
        assert_eq!(
            ctx.link(absent_for_body.clone()).await,
            Err(ProcessEffectError::NoProcess),
            "link translates BEAM's noproc failure into a typed Rust error"
        );
        let monitor = ctx
            .monitor(absent_for_body.clone())
            .await
            .expect("monitoring a dead pid still returns its ref");
        match ctx.recv::<i64>().await {
            Some(Delivery::Down {
                mref,
                object: dreamvm_messaging::DownObject::Pid(pid),
                reason,
            }) => {
                assert_eq!(mref, *monitor.as_ref());
                assert_eq!(pid, absent_for_body);
                assert!(
                    format!(
                        "{:?}",
                        dreamvm_etf::owned_to_etf(reason).expect("project exact reason")
                    )
                    .contains("noproc")
                );
            }
            _ => panic!("dead target monitor must immediately deliver DOWN"),
        }
        seen_tx.send(()).expect("report immediate DOWN");
        Ok(())
    })
    .registered(atom("dead_target_observer"));
    node.spawn_process_blocking(observer)
        .expect("spawn dead-target observer");
    seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("observer receives immediate noproc DOWN");
    drop(vm);
}

#[test]
fn async_context_exit_delivers_exact_reason_and_ignores_absent_pid() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (reason_tx, reason_rx) = std::sync::mpsc::channel();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                match ctx.recv::<i64>().await {
                    Some(Delivery::Exit { reason, .. }) => {
                        reason_tx
                            .send(decode_owned::<i64>(reason).expect("decode exact exit reason"))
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
        .try_assume_pid_scope(erly_symbols::Pid::new(atom(NODE), (1 << 28) - 1 - 19, 0, 0))
        .expect("the absent PID is valid in this VM's local identity range")
        .pid()
        .clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.exit(absent, atom("normal"))
            .await
            .expect("an absent local pid is a successful no-op");
        let result = ctx.exit(target_pid, 42_i64).await;
        done_tx.send(result).expect("report exit result");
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
        42
    );
    drop(vm);
}

#[test]
fn async_context_exit_normal_respects_the_target_trap_policy() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (plain_tx, plain_rx) = std::sync::mpsc::channel();
    let plain = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            match ctx.recv::<i64>().await {
                Some(Delivery::Info(value)) => plain_tx.send(value).expect("report plain message"),
                other => panic!("normal exit must not stop a different non-trapper: {other:?}"),
            }
            Ok(())
        }))
        .expect("spawn non-trapping target");
    let (trapping_tx, trapping_rx) = std::sync::mpsc::channel();
    let trapping = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                match ctx.recv::<i64>().await {
                    Some(Delivery::Exit { reason, .. }) => {
                        let reason: Atom = decode_owned(reason).expect("decode normal reason");
                        trapping_tx
                            .send(reason.as_str().to_owned())
                            .expect("report trapped exit");
                    }
                    other => panic!("trapping target must receive normal EXIT: {other:?}"),
                }
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("spawn trapping target");
    let plain_pid = plain.pid().clone();
    let trapping_pid = trapping.pid().clone();

    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        ctx.exit(plain_pid.clone(), atom("normal"))
            .await
            .expect("queue normal exit to non-trapper");
        ctx.exit(trapping_pid, atom("normal"))
            .await
            .expect("queue normal exit to trapper");
        ctx.send(plain_pid, 7_i64)
            .expect("prove target remains alive");
        Ok(())
    }))
    .expect("spawn normal-exit sender");

    assert_eq!(
        plain_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("non-trapping target remains alive"),
        7
    );
    assert_eq!(
        trapping_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trapping target receives normal EXIT"),
        "normal"
    );
    drop(vm);
}

#[test]
fn async_context_reports_remote_exit_capability() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let remote = DreamPid::external(erly_symbols::Pid::new(atom("peer@127.0.0.1"), 42, 0, 1));
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        seen_tx
            .send(ctx.exit(remote, atom("shutdown")).await)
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
    assert_eq!(result, Err(ProcessEffectError::RemoteUnsupported));
    drop(vm);
}

#[test]
fn async_self_exit_is_terminal_and_monitors_receive_exact_reasons() {
    let cases = [
        (
            "normal",
            OwnedTerm::portable_atom(atom("normal")),
            OwnedTerm::portable_atom(atom("normal")),
        ),
        (
            "arbitrary",
            OwnedTerm::portable_small(77).expect("small exit reason"),
            OwnedTerm::portable_small(77).expect("small exit reason"),
        ),
        (
            "kill",
            OwnedTerm::portable_atom(atom("kill")),
            OwnedTerm::portable_atom(atom("killed")),
        ),
    ];

    for (label, reason, expected) in cases {
        let vm = booted_vm();
        let node = vm.node().clone();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let resumed = Arc::new(AtomicBool::new(false));
        let resumed_in_body = Arc::clone(&resumed);
        let sender = node
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let _ = release_rx.await;
                let own = ctx.self_pid();
                ctx.exit(own, reason).await.expect("self exit is accepted");
                resumed_in_body.store(true, Ordering::SeqCst);
                Ok(())
            }))
            .expect("spawn self-exiting async process");

        let sender_pid = sender.pid().clone();
        let (armed_tx, armed_rx) = std::sync::mpsc::channel();
        let (down_tx, down_rx) = std::sync::mpsc::channel();
        node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let monitor = ctx.monitor(sender_pid).await.expect("monitor sender");
            ctx.ready();
            armed_tx.send(()).expect("report monitor armed");
            match ctx.recv::<i64>().await {
                Some(Delivery::Down { mref, reason, .. }) => {
                    assert_eq!(mref, *monitor.as_ref());
                    down_tx.send(reason).expect("report exact DOWN reason");
                }
                other => panic!("expected sender DOWN, got {other:?}"),
            }
            Ok(())
        }))
        .expect("spawn async observer");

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
            "async body resumed after {label} self exit"
        );
        drop(vm);
    }
}

#[test]
fn trapping_async_self_exit_returns_and_delivers_exit() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();

    node.spawn_process_blocking(
        ProcessSpec::async_task(move |mut ctx| async move {
            let own = ctx.self_pid();
            ctx.exit(own.clone(), atom("normal"))
                .await
                .expect("trapped self exit is accepted");
            match ctx.recv::<i64>().await {
                Some(Delivery::Exit { pid, reason }) => {
                    assert_eq!(pid, own);
                    let reason: Atom = decode_owned(reason).expect("decode normal reason");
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
    .expect("spawn trapping async process");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trapping process receives its own EXIT"),
        "normal"
    );
    drop(vm);
}

#[test]
fn async_context_unlink_is_idempotent_and_stops_exit_delivery() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let _ = release_rx.await;
                Err(SelectedNativeExitSource::shutdown("unlinked".to_owned()))
            })
            .registered(atom("async_unlink_target")),
        )
        .expect("spawn unlink target");

    let target_pid = target.pid().clone();
    let absent = node
        .try_assume_pid_scope(erly_symbols::Pid::new(atom(NODE), (1 << 28) - 1 - 11, 0, 0))
        .expect("the absent PID is valid in this VM's local identity range")
        .pid()
        .clone();
    let (armed_tx, armed_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let observer = ProcessSpec::async_task(move |mut ctx| async move {
        ctx.link(target_pid.clone()).await.expect("link target");
        ctx.unlink(target_pid).await.expect("unlink target");
        ctx.unlink(absent)
            .await
            .expect("unlinking a missing local pid is idempotent");
        ctx.ready();
        armed_tx.send(()).expect("report unlink complete");

        let received = tokio::time::timeout(Duration::from_millis(200), ctx.recv::<i64>()).await;
        assert!(received.is_err(), "the unlinked exit must not be delivered");
        done_tx.send(()).expect("report quiet mailbox");
        Ok(())
    })
    .registered(atom("async_unlink_observer"))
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
fn finite_init_timeout_kills_the_pid_and_reports_timeout() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that neither recvs, readies, nor completes within the window: the
    // spawner's finite init timeout fires, kills the pid, and returns InitTimeout.
    let spec = ProcessSpec::async_task(move |_ctx| async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    })
    .registered(atom("slow_init"))
    .init_timeout(Duration::from_millis(150));

    let outcome = node.spawn_process_blocking(spec);
    assert!(
        matches!(
            outcome,
            Err(SpawnError::InitTimeout { timeout })
                if timeout == Duration::from_millis(150)
        ),
        "a body that never acks within the window must be InitTimeout, got {outcome:?}"
    );
    drop(vm);
}

#[test]
fn a_tier_name_collision_fails_the_spawn_loudly() {
    let vm = booted_vm();
    let node = vm.node().clone();

    let looper = |mut ctx: dreamvm_host_runtime::AsyncCtx| async move {
        loop {
            if ctx.recv::<AddReq>().await.is_none() {
                return Ok(());
            }
        }
    };

    let first = node
        .spawn_process_blocking(ProcessSpec::async_task(looper).registered(atom("singleton")))
        .expect("first spawn");

    // The second spawn under the same name must FAIL loudly (the OTP
    // {already_started, Pid} posture) -- a silently unregistered process
    // would let call(name, ..) reach a different process than the one
    // this spawn returned.
    let outcome =
        node.spawn_process_blocking(ProcessSpec::async_task(looper).registered(atom("singleton")));
    match outcome {
        Err(SpawnError::AlreadyStarted { name, existing }) => {
            assert_eq!(name, atom("singleton"));
            assert_eq!(existing, dreamvm_process::RegName::Pid(first.pid().clone()));
        }
        other => panic!("expected AlreadyStarted, got {other:?}"),
    }
    drop(vm);
}

#[cfg(not(feature = "beam"))]
mod native_terminal_reply {
    use super::*;
    use dreamvm_host_runtime::ServiceSpec;
    use dreamvm_host_runtime::raw_gen_server::{
        Call, CallReply, CastReply, Context, GenServer, InfoReply,
    };
    use erly_etf::Term;

    struct PanickingTerminate;

    impl GenServer for PanickingTerminate {
        type State = ();

        fn init(_: Term) -> Result<Self::State, Term> {
            Ok(())
        }

        fn handle_call(
            state: Self::State,
            call: Call,
            _: &mut Context<'_>,
        ) -> CallReply<Self::State> {
            call.stop(Term::Integer(42), Term::Atom(atom("requested_stop")), state)
        }

        fn handle_cast(state: Self::State, _: Term, _: &mut Context<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _: Term, _: &mut Context<'_>) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }

        fn terminate(_: Term, _: Self::State, _: &mut Context<'_>) {
            panic!("termination callback failed");
        }
    }

    #[derive(Encode, Request)]
    #[term(tuple)]
    #[reply(i64)]
    struct StopRequest {
        value: i64,
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn raw_stop_reply_survives_a_terminate_panic() {
        let vm = booted_vm();
        let service = vm
            .node()
            .spawn_service(
                ServiceSpec::gen_server::<PanickingTerminate>(Term::Nil)
                    .registered(atom("native_panicking_terminate")),
            )
            .await
            .expect("raw service starts");
        let waiter = service.clone();
        let (reason, reply) = tokio::join!(
            biased;
            waiter.wait(),
            service.call(StopRequest { value: 42 }, Duration::from_secs(2)),
        );
        assert_eq!(reply.expect("the stop reply precedes DOWN"), 42);
        let (tag, message) = decode_owned::<(Atom, String)>(
            reason.expect("the registered monitor observes service exit"),
        )
        .expect("native panic reason");
        assert_eq!(tag.as_str(), "rust_panic");
        assert_eq!(message, "termination callback failed");
    }
}

#[cfg(feature = "beam")]
#[test]
fn panicking_receive_hook_exits_its_owner_without_unwinding_scheduler() {
    struct PanickingReceive;
    impl dreamvm_rust_process::RustProcess for PanickingReceive {
        fn take_message_owned(
            &mut self,
            _residents: &mut dreamvm_process::ResidentOps<'_>,
            _pid: &DreamPid,
        ) -> Result<
            Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
            dreamvm_process::ResidentNativeMailboxTakeFailure,
        > {
            panic!("receive hook fixture");
        }
        fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
            panic!("a failed receive cannot dispatch a message");
        }
    }
    let mut scheduler =
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = scheduler
        .admit_root_rust_host(
            PanickingReceive,
            dreamvm_sched::RootRustHostConfig::new(
                dreamvm_process::SpawnOpts::default(),
                "panicking-receive",
            ),
        )
        .expect("admit host");
    for _ in 0..100 {
        scheduler.run_one();
        if !scheduler.test_contains_resident(&pid) {
            break;
        }
    }
    assert!(
        !scheduler.test_contains_resident(&pid),
        "contained receive panic removes only its owner"
    );
}
