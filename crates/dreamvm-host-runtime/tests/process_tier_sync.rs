//! End-to-end tests for the fiber process home through the public host runtime.
//!
//! These use a real scheduler thread and coroutine-backed process. They cover
//! spawning, registered-name routing, calls and replies, initialization,
//! timeouts, links, exit propagation, and process-local replies.

// Host bodies prove Send and Sync through the canonical Fragment and resident
// effect graph, matching the owning runtime crate's compiler recursion budget.
#![recursion_limit = "256"]

mod common;

use std::sync::mpsc::channel;
use std::time::Duration;

#[cfg(feature = "beam")]
use std::sync::Arc;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
#[cfg(not(feature = "beam"))]
use dreamvm_fiber::EvalError as FiberEvalError;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime, SelectedNativeExitSource, SpawnError};
use dreamvm_messaging::{Delivery, Dest, Request};
use dreamvm_nif::{
    Bytes, Decode, Encode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm,
};
use dreamvm_sched::Scheduler;
#[cfg(feature = "beam")]
use dreamvm_term::Pid as DreamPid;
use erly_symbols::{Atom, NodeName};

#[cfg(feature = "beam")]
use dreamvm_ir::{DreamModule, lower};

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

fn vm_with_message_cap(cap: u64) -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let sched = Scheduler::new();
    sched.set_max_message_queue_len(cap).unwrap();
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

#[test]
fn fiber_pending_limit_exits_owner_with_typed_reason() {
    let vm = vm_with_message_cap(2);
    let node = vm.node().clone();
    let target = node
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            let _ = fiber.try_recv::<i64>();
            fiber.sleep(Duration::from_millis(30_000));
            Ok(())
        }))
        .expect("spawn capped fiber");

    let target_pid = target.pid().clone();
    let (armed_tx, armed_rx) = channel();
    let (reason_tx, reason_rx) = channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        let _monitor = ctx.monitor(target_pid).await.expect("monitor capped fiber");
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
    target.send_blocking(2_i64).expect("send second message");

    assert_eq!(
        reason_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("queue overflow terminates fiber")
            .expect("decode overflow reason"),
        (atom("message_queue_overflow"), 2)
    );
}

#[cfg(feature = "beam")]
fn install_resolver_fixture(sched: &mut Scheduler, module: &str) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(module);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse resolver beam");
    let lowered: DreamModule = lower(&repr, &BifTable::new()).expect("lower resolver beam");
    let activated = sched
        .activate_portable_module(Arc::new(lowered))
        .expect("activate resolver fixture through the canonical module owner");
    sched.register_module(activated);
}

#[cfg(feature = "beam")]
fn resolver_name(pid: DreamPid) -> (DreamPid, Atom) {
    (pid, atom("resolver_probe"))
}

/// `{A, B}` -> `A + B` (the codec `#[term(tuple)]` tagged form). A native
/// `.call()` and an Elixir `gen_server:call` both land in the one match arm.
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

// ===========================================================================
// A fiber gen-loop serving Delivery::Call through its process context.
// ===========================================================================
#[cfg(not(feature = "beam"))]
#[test]
fn native_only_fiber_eval_reports_that_beam_is_unavailable() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(
            ProcessSpec::fiber(move |fiber| {
                let outcome: Result<i64, FiberEvalError> =
                    fiber.eval("erlang", "abs", &[-1_i64], Duration::from_secs(1));
                tx.send(matches!(outcome, Err(FiberEvalError::Unavailable)))
                    .expect("test receiver remains alive");
                Ok(())
            })
            .registered(atom("eval_unavailable")),
        )
        .expect("spawn native-only fiber");

    assert!(
        rx.recv_timeout(Duration::from_secs(1))
            .expect("fiber reports eval outcome")
    );
}

#[cfg(not(feature = "beam"))]
#[test]
fn native_only_fiber_registry_send_refuses_and_preserves_direct_send() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _ = fiber.try_recv::<u8>();
            let thread = std::thread::current().id();
            let values = vec![1_u64, 2, 3];
            let destinations = [
                Dest::global(atom("native_registry_name"))
                    .unwrap_or_else(|_| panic!("prepare global name")),
                Dest::via(atom("fiber_via_registry"), atom("native_registry_name"))
                    .unwrap_or_else(|_| panic!("prepare via name")),
            ];
            for destination in destinations {
                assert_eq!(
                    fiber.send(destination, &values),
                    Err(dreamvm_messaging::ProcessEffectError::UnroutableDestination)
                );
                assert_eq!(std::thread::current().id(), thread);
            }
            let pid = fiber.self_pid();
            fiber.send(pid.clone(), &values).unwrap();
            assert!(matches!(fiber.recv::<Vec<u64>>(), Delivery::Info(value) if value == values));
            tx.send(pid).unwrap();
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        *process.pid()
    );
}

#[test]
fn sync_tier_serves_a_call_through_its_context() {
    let vm = booted_vm();
    let node = vm.node().clone();
    // A straight-line fiber receive loop: recv a Delivery::Call and answer as
    // that process. The first recv acks init, so spawning
    // returns as soon as the loop is live.
    let spec = ProcessSpec::fiber(move |fib| {
        loop {
            if let Delivery::Call { msg, from } = fib.recv::<AddReq>() {
                let _ = fib.reply(from, msg.a + msg.b);
            }
        }
    });

    let pid = node.spawn_process_blocking(spec).expect("spawn fib_adder");

    let reply: i64 = node
        .call_blocking(
            pid.clone(),
            AddReq { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .expect("call fib_adder");
    assert_eq!(reply, 42);

    // A second call on the same live fiber (fresh alias each time).
    let again: i64 = node
        .call_blocking(
            pid,
            AddReq { a: 1, b: 2 },
            std::time::Duration::from_secs(2),
        )
        .expect("call fib_adder again");
    assert_eq!(again, 3);

    drop(vm);
}

#[test]
fn fiber_name_on_node_send_and_call_use_the_registered_process() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (info_tx, info_rx) = channel();

    let server = ProcessSpec::fiber(move |fib| {
        loop {
            match fib.recv::<AddReq>() {
                Delivery::Call { msg, from } => {
                    let _ = fib.reply(from, msg.a + msg.b);
                }
                Delivery::Info(msg) => {
                    let _ = info_tx.send(msg.a + msg.b);
                }
                Delivery::Foreign(_) => {}
                _ => {}
            }
        }
    })
    .registered(atom("named_fiber_server"));
    node.spawn_process_blocking(server)
        .expect("spawn named fiber server");

    let (reply_tx, reply_rx) = channel();
    let caller = ProcessSpec::fiber(move |fib| {
        // Acknowledge startup before the body parks in its outbound call.
        let _ = fib.try_recv::<u8>();
        let destination = (
            atom("named_fiber_server"),
            NodeName::parse(NODE).expect("valid node name"),
        );
        fib.send(destination.clone(), AddReq { a: 10, b: 11 })
            .expect("the local {Name, Node} send routes");
        fib.send_after(destination.clone(), Duration::ZERO, AddReq { a: 14, b: 16 })
            .expect("the local {Name, Node} timer routes through the live node identity");
        let reply = fib
            .call(
                destination,
                AddReq { a: 20, b: 22 },
                Duration::from_millis(1_000),
            )
            .expect("the local {Name, Node} call routes");
        let _ = reply_tx.send(reply);
        Ok(())
    })
    .registered(atom("name_on_node_caller"));
    node.spawn_process_blocking(caller)
        .expect("spawn tuple-address caller");

    let mut infos = vec![
        info_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("tuple-addressed send reaches the registered process"),
        info_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("tuple-addressed timer reaches the registered process"),
    ];
    infos.sort_unstable();
    assert_eq!(infos, vec![21, 30]);
    assert_eq!(
        reply_rx.recv_timeout(Duration::from_secs(5)),
        Ok(42),
        "the tuple-addressed call reaches the same registered process"
    );
}

#[cfg(feature = "beam")]
#[test]
fn fiber_global_and_via_destinations_run_beam_resolvers_then_resume() {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install_resolver_fixture(&mut sched, "global");
    install_resolver_fixture(&mut sched, "fiber_via_registry");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let node = vm.node().clone();
    let (events_tx, events_rx) = channel();

    let target = node
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                loop {
                    match ctx.recv::<AddReq>().await {
                        Some(Delivery::Call { msg, from }) => {
                            events_tx.send("call").expect("record call");
                            ctx.reply(from, msg.a + msg.b).expect("reply to call");
                        }
                        Some(Delivery::Info(_)) => events_tx.send("send").expect("record send"),
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            })
            .registered(atom("resolver_target")),
        )
        .expect("spawn resolver target");
    let target_pid = target.pid().clone();

    let (done_tx, done_rx) = channel();
    node.spawn_process_blocking(
        ProcessSpec::fiber(move |fiber| {
            let _ = fiber.try_recv::<u8>();
            fiber
                .send(
                    Dest::global(resolver_name(target_pid.clone()))
                        .unwrap_or_else(|_| panic!("prepare global resolver name")),
                    AddReq { a: 10, b: 11 },
                )
                .expect("global send resolves");
            let reply = fiber.call(
                Dest::via(atom("fiber_via_registry"), resolver_name(target_pid))
                    .unwrap_or_else(|_| panic!("prepare via resolver name")),
                AddReq { a: 20, b: 22 },
                Duration::from_millis(1_000),
            );
            done_tx.send(reply).expect("report reply");
            Ok(())
        })
        .registered(atom("resolver_caller")),
    )
    .expect("spawn resolver caller");

    let reply = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the caller resumes after the BEAM resolver");
    let mut events = (0..2)
        .map(|_| events_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect::<Vec<_>>();
    events.sort_unstable();
    assert_eq!(events, vec!["call", "send"]);
    assert_eq!(reply.expect("the gen_call completes"), 42);
}

// ===========================================================================
// recv_timeout: the deadline arm resolves as a typed timeout.
// ===========================================================================
#[test]
fn sync_recv_timeout_times_out_when_no_message_arrives() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel::<&'static str>();

    let spec = ProcessSpec::fiber(move |fib| {
        // No one sends: the 50ms deadline elapses -> Err(RecvTimeout).
        match fib.recv_timeout::<i64>(Duration::from_millis(50)) {
            Err(_timeout) => {
                let _ = tx.send("timeout");
                Ok(())
            }
            Ok(_) => {
                let _ = tx.send("unexpected_message");
                Ok(())
            }
        }
    })
    .registered(atom("waiter"));

    node.spawn_process_blocking(spec).expect("spawn waiter");
    let outcome = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the fiber reported its recv_timeout outcome");
    assert_eq!(outcome, "timeout", "recv_timeout must resolve to a timeout");
    drop(vm);
}

// ===========================================================================
// sleep: the fiber parks on the timer, resumes, and completes (completion acks).
// ===========================================================================
#[test]
fn submillisecond_sync_sleep_parks_then_the_body_completes() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel::<()>();

    // A sleep does NOT ack init, so spawn_process blocks until the body COMPLETES
    // (after the sleep) -- which is the completion ack.
    let spec = ProcessSpec::fiber(move |fib| {
        fib.sleep(Duration::from_nanos(1));
        let _ = tx.send(());
        Ok(())
    })
    .registered(atom("napper"));

    node.spawn_process_blocking(spec)
        .expect("spawn napper (acked on completion)");
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the fiber ran past its sleep and completed");
    drop(vm);
}

// ===========================================================================
// Init matrix: Err-before-ack is a typed init failure.
// ===========================================================================
#[test]
fn sync_init_err_before_ack_is_a_typed_init_failure() {
    let vm = booted_vm();
    let node = vm.node().clone();

    let spec =
        ProcessSpec::fiber(|_fib| Err(SelectedNativeExitSource::shutdown("boom".to_owned())))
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

// ===========================================================================
// Init matrix: a panic before ack is caught at the poll boundary and becomes a
// typed init failure (not a lost fiber, not a generic crash).
// ===========================================================================
#[test]
fn sync_init_panic_before_ack_is_a_typed_init_failure() {
    let vm = booted_vm();
    let node = vm.node().clone();

    let spec = ProcessSpec::fiber(|_fib| {
        panic!("kaboom in fiber init");
    })
    .registered(atom("panic_init"));

    let outcome = node.spawn_process_blocking(spec);
    match outcome {
        Err(SpawnError::InitFailed { reason }) => assert_eq!(
            decode_owned::<RustPanic>(reason),
            Ok(RustPanic {
                message: Bytes::from(b"kaboom in fiber init".to_vec())
            })
        ),
        other => panic!("a pre-ack panic must be InitFailed, got {other:?}"),
    }

    let target = node
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            let _ = fiber.try_recv::<u8>();
            let _ = fiber.recv::<u8>();
            panic!("kaboom after fiber startup receive");
        }))
        .expect("spawn fiber which has acknowledged startup");
    let target_pid = target.pid().clone();
    let (armed_tx, armed_rx) = channel();
    let (reason_tx, reason_rx) = channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        let _monitor = ctx
            .monitor(target_pid)
            .await
            .expect("monitor startup fiber");
        ctx.ready();
        armed_tx.send(()).expect("report panic monitor armed");
        while let Some(delivery) = ctx.recv::<u8>().await {
            if let Delivery::Down { reason, .. } = delivery {
                reason_tx
                    .send(decode_owned::<RustPanic>(reason))
                    .expect("report post-startup panic reason");
                break;
            }
        }
        Ok(())
    }))
    .expect("spawn post-startup panic observer");
    armed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("monitor is armed before panic");
    target
        .send_blocking(1_u8)
        .expect("release post-startup panic");
    assert_eq!(
        reason_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("receive panic DOWN"),
        Ok(RustPanic {
            message: Bytes::from(b"kaboom after fiber startup receive".to_vec())
        })
    );
    let reference = node.make_ref().expect("mint native fiber reason identity");
    let expected = (reference.clone(), vec![17_i64, 23]);
    let target = node
        .spawn_process_blocking(ProcessSpec::fiber(|fiber| {
            let _ = fiber.try_recv::<()>();
            let Delivery::Foreign(reason) = fiber.recv::<()>() else {
                panic!("the compound reason remains an owned input");
            };
            Err(SelectedNativeExitSource::stop((
                atom("owned_fiber_exit"),
                reason.clone(),
                reason,
            )))
        }))
        .expect("spawn fiber with a shared owned exit input");
    let target_pid = target.pid().clone();
    let (armed_tx, armed_rx) = channel();
    let (reason_tx, reason_rx) = channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        let _monitor = ctx
            .monitor(target_pid)
            .await
            .expect("monitor owned exit fiber");
        ctx.ready();
        armed_tx.send(()).expect("report owned exit monitor armed");
        while let Some(delivery) = ctx.recv::<()>().await {
            if let Delivery::Down { reason, .. } = delivery {
                reason_tx
                    .send(decode_owned::<(
                        Atom,
                        (dreamvm_term::Ref, Vec<i64>),
                        (dreamvm_term::Ref, Vec<i64>),
                    )>(reason))
                    .expect("report shared owned exit reason");
                break;
            }
        }
        Ok(())
    }))
    .expect("spawn owned exit observer");
    armed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("monitor is armed before owned exit");
    target
        .send_blocking(expected.clone())
        .expect("supply VM-qualified exit input");
    assert_eq!(
        reason_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("receive owned exit DOWN"),
        Ok((atom("owned_fiber_exit"), expected.clone(), expected)),
    );
    drop(vm);
}

// ===========================================================================
// Init matrix: a finite init timeout on a body that never acks (a long sleep
// before its first recv) kills the pid and reports InitTimeout.
// ===========================================================================
#[test]
fn sync_finite_init_timeout_kills_the_pid_and_reports_timeout() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // The body sleeps far past the window before its first receive verb; a sleep
    // does NOT ack, and it parks (freeing the scheduler thread for the kill), so
    // the finite init timeout fires cleanly.
    let spec = ProcessSpec::fiber(|fib| {
        fib.sleep(Duration::from_millis(30_000));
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
fn trapping_fiber_receives_a_linked_native_process_exit() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (tx, rx) = channel::<()>();

    let observer = node
        .spawn_process_blocking(
            ProcessSpec::fiber(move |fiber| {
                loop {
                    if let Delivery::Exit { .. } = fiber.recv::<i64>() {
                        tx.send(()).ok();
                        return Ok(());
                    }
                }
            })
            .registered(atom("fiber_exit_observer"))
            .trap_exit(true),
        )
        .expect("spawn trapping fiber");

    let (release_tx, release_rx) = channel::<()>();

    node.spawn_process_blocking(
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            release_rx.recv().expect("release linked worker");
            Err(SelectedNativeExitSource::shutdown(
                "worker_failed".to_owned(),
            ))
        })
        .registered(atom("failing_linked_task"))
        .link_to_parent(observer),
    )
    .expect("spawn linked thread process");
    release_tx.send(()).expect("release linked worker");

    rx.recv_timeout(Duration::from_secs(5))
        .expect("the trapping fiber received its linked peer's exit");
    drop(vm);
}

#[test]
fn fiber_context_links_monitors_and_demonitors_live_processes() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (cancel_release_tx, cancel_release_rx) = channel::<()>();
    let cancelled = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                cancel_release_rx.recv().ok();
                Err(SelectedNativeExitSource::shutdown("cancelled".to_owned()))
            })
            .registered(atom("fiber_cancel_target")),
        )
        .expect("spawn demonitor target");
    let (watched_release_tx, watched_release_rx) = channel::<()>();
    let watched = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                watched_release_rx.recv().ok();
                Err(SelectedNativeExitSource::shutdown("watched".to_owned()))
            })
            .registered(atom("fiber_watch_target")),
        )
        .expect("spawn watched target");

    let cancelled_pid = cancelled.pid().clone();
    let watched_pid = watched.pid().clone();
    let (armed_tx, armed_rx) = channel::<()>();
    let (seen_tx, seen_rx) = channel::<()>();
    let observer = ProcessSpec::fiber(move |fiber| {
        let cancelled = fiber.monitor(cancelled_pid).expect("monitor live target");
        assert!(
            fiber
                .demonitor(&cancelled)
                .expect("demonitor active monitor")
        );
        assert!(!fiber.demonitor(&cancelled).expect("repeat demonitor"));
        fiber.link(watched_pid.clone()).expect("link live target");
        let watched = fiber.monitor(watched_pid).expect("monitor linked target");
        armed_tx.send(()).expect("report effects armed");

        let mut exit = false;
        let mut down = false;
        while !(exit && down) {
            match fiber.recv::<i64>() {
                Delivery::Exit { .. } => exit = true,
                Delivery::Down { mref, .. } => {
                    assert_eq!(mref, *watched.as_ref());
                    down = true;
                }
                _ => {}
            }
        }
        seen_tx.send(()).expect("report lifecycle deliveries");
        Ok(())
    })
    .registered(atom("fiber_lifecycle_observer"))
    .trap_exit(true);
    node.spawn_process_blocking(observer)
        .expect("spawn lifecycle fiber");
    armed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fiber armed lifecycle effects");
    cancel_release_tx
        .send(())
        .expect("release demonitored target");
    watched_release_tx.send(()).expect("release watched target");
    seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fiber receives EXIT and DOWN");
    drop(vm);
}

#[test]
fn fiber_context_unlink_is_idempotent_and_stops_exit_delivery() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (release_tx, release_rx) = channel::<()>();
    let target = node
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                release_rx.recv().ok();
                Err(SelectedNativeExitSource::shutdown("unlinked".to_owned()))
            })
            .registered(atom("fiber_unlink_target")),
        )
        .expect("spawn unlink target");

    let target_pid = target.pid().clone();
    let absent = node
        .try_assume_pid_scope(erly_symbols::Pid::new(
            target_pid.node_atom(),
            (1 << 28) - 1 - 13,
            0,
            target_pid.creation(),
        ))
        .expect("the absent PID is valid in this VM's local identity range")
        .pid()
        .clone();
    let (armed_tx, armed_rx) = channel();
    let (done_tx, done_rx) = channel();
    let observer = ProcessSpec::fiber(move |fiber| {
        fiber.link(target_pid.clone()).expect("link target");
        fiber.unlink(target_pid).expect("unlink target");
        fiber
            .unlink(absent)
            .expect("unlinking a missing local pid is idempotent");
        armed_tx.send(()).expect("report unlink complete");

        assert!(
            fiber
                .recv_timeout::<i64>(Duration::from_millis(200))
                .is_err(),
            "the unlinked exit must not be delivered"
        );
        done_tx.send(()).expect("report quiet mailbox");
        Ok(())
    })
    .registered(atom("fiber_unlink_observer"))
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
fn fiber_context_owns_scheduler_timers() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let (seen_tx, seen_rx) = channel();
    node.spawn_process_blocking(
        ProcessSpec::fiber(move |fiber| {
            let own = fiber.self_pid();
            let cancelled = fiber
                .send_after(own.clone(), Duration::from_secs(60), 99_u64)
                .expect("arm cancellable timer");
            assert!(fiber.read_timer(&cancelled).expect("read timer").is_some());
            assert!(
                fiber
                    .cancel_timer(&cancelled)
                    .expect("cancel timer")
                    .is_some()
            );
            assert_eq!(fiber.read_timer(&cancelled).expect("read cancelled"), None);

            fiber
                .send_after(own, Duration::from_millis(10), 42_u64)
                .expect("arm firing timer");
            if let Delivery::Info(value) = fiber
                .recv_timeout::<u64>(Duration::from_millis(1_000))
                .expect("timer message arrives")
            {
                seen_tx.send(value).expect("report timer message");
            }
            Ok(())
        })
        .registered(atom("fiber_timer_owner")),
    )
    .expect("spawn fiber timer owner");

    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timer message arrives"),
        42
    );
    drop(vm);
}

// ===========================================================================
// A fiber name collision fails the spawn loudly (the OTP {already_started, Pid}
// posture), BEFORE depositing a second fiber.
// ===========================================================================
#[test]
fn a_fiber_name_collision_fails_the_spawn_loudly() {
    let vm = booted_vm();
    let node = vm.node().clone();

    let looper = |name: &str| {
        ProcessSpec::fiber(|fib| {
            loop {
                let _ = fib.recv::<i64>();
            }
        })
        .registered(atom(name))
    };

    let first = node
        .spawn_process_blocking(looper("singleton_fiber"))
        .expect("first spawn");

    let outcome = node.spawn_process_blocking(looper("singleton_fiber"));
    match outcome {
        Err(SpawnError::AlreadyStarted { name, existing }) => {
            assert_eq!(name, atom("singleton_fiber"));
            assert_eq!(existing, dreamvm_process::RegName::Pid(first.pid().clone()));
        }
        other => panic!("expected AlreadyStarted, got {other:?}"),
    }
    drop(vm);
}

#[test]
fn impossible_fiber_stack_size_preserves_the_allocation_error() {
    let vm = booted_vm();
    let error = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(|_| Ok(())).stack_size(usize::MAX))
        .expect_err("an impossible stack size must fail before spawning");

    match error {
        SpawnError::FiberStackAllocation { source } => {
            assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
        }
        other => panic!("expected FiberStackAllocation, got {other:?}"),
    }
}

#[cfg(not(feature = "beam"))]
#[test]
fn external_scope_native_only_retires_request_before_unavailable_registry_error() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Source<'a> {
        borrowed: &'a str,
        local: std::rc::Rc<()>,
        drops: Arc<AtomicUsize>,
        panic_drop: bool,
    }
    impl Encode for Source<'_> {
        fn encode<'build>(
            &self,
            context: &mut dreamvm_nif::EncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
        {
            self.borrowed.encode(context)
        }
    }
    impl Request for Source<'_> {
        type Reply = ();
    }
    impl Drop for Source<'_> {
        fn drop(&mut self) {
            assert_eq!(self.borrowed, "borrowed request");
            assert_eq!(std::rc::Rc::strong_count(&self.local), 1);
            self.drops.fetch_add(1, Ordering::Relaxed);
            if self.panic_drop {
                panic!("native-only call source retirement");
            }
        }
    }
    let vm = booted_vm();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let borrowed = String::from("borrowed request");
    for panic_drop in [false, true] {
        let drops = Arc::new(AtomicUsize::new(0));
        let source = || Source {
            borrowed: &borrowed,
            local: std::rc::Rc::new(()),
            drops: Arc::clone(&drops),
            panic_drop,
        };
        let outcome = executor.block_on(vm.node().with_process(async |context| {
            let result = context
                .call(
                    dreamvm_messaging::Dest::global(atom("missing_native_registry"))
                        .unwrap_or_else(|_| panic!("encode registry name")),
                    source(),
                    Duration::from_secs(2),
                )
                .await;
            if panic_drop {
                assert!(matches!(
                    result,
                    Err(dreamvm_messaging::ProcessCallError::Closed)
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(dreamvm_messaging::ProcessCallError::Unavailable)
                ));
                let pid = context.self_pid();
                context.send(pid, 42_i64).unwrap();
                assert!(matches!(
                    context.recv::<i64>().await,
                    Some(Delivery::Info(42))
                ));
            }
        }));
        if panic_drop {
            assert!(matches!(
                outcome,
                Err(dreamvm_host_runtime::ProcessScopeError::Closed)
            ));
        } else {
            outcome.unwrap();
        }
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}
