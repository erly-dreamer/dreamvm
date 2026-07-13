//! End-to-end proofs of the async process tier (v0.8 D1, Home 3): a
//! `ProcessSpec::async_task` task that IS a pid, spawned off-VM through the `Node`,
//! answering a `Node::call` via `reply_via`, plus the init-handshake matrix
//! (P3). The full seam, nothing mocked: a real `SchedulerRuntime` scheduler thread, a
//! real spawn through the C1 `SpawnChildRequest` seam, a real tokio drive task,
//! and the alias-form gen_call reply routing back through the channel alias.

use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    ExitReason, ExitReasonExt, ProcessSpec, SchedulerRuntime, SpawnProcessError,
};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Bytes, Decode, Encode};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

#[cfg(feature = "beam")]
const NODE: &str = "dream@127.0.0.1";
#[cfg(not(feature = "beam"))]
const NODE: &str = "nonode@nohost";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn booted_vm() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let sched = Scheduler::new();
    SchedulerRuntime::spawn(sched)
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
fn async_tier_serves_a_call_via_reply_via() {
    let vm = booted_vm();
    let node = vm.node().clone();
    let body_node = node.clone();

    // An async task that IS a pid: recv a Delivery::Call, answer it off-Env
    // through the Node handle. The first recv acks init, so spawn_process returns
    // as soon as the loop is live.
    let spec = ProcessSpec::async_task(atom("adder"), move |mut ctx| async move {
        loop {
            match ctx.recv::<AddReq>().await {
                None => return Ok(()),
                Some(Delivery::Call { msg, from }) => {
                    let _ = from.reply_via(&body_node, msg.a + msg.b);
                }
                Some(_) => {}
            }
        }
    });

    let pid = node.spawn_process(spec).expect("spawn adder");

    let reply: i64 = node
        .call_blocking(pid.clone(), AddReq { a: 20, b: 22 })
        .expect("call adder");
    assert_eq!(reply, 42);

    // A second call on the same live task (fresh alias each time).
    let again: i64 = node
        .call_blocking(pid, AddReq { a: 1, b: 2 })
        .expect("call adder again");
    assert_eq!(again, 3);

    drop(vm);
}

#[test]
fn init_ack_on_ready_for_a_loopless_body() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that never recvs: it acks explicitly with ready(), then parks. The
    // spawn must return Ok because ready() fired the ack.
    let spec = ProcessSpec::async_task(atom("ready_only"), move |mut ctx| async move {
        ctx.ready();
        // Park forever; the test tears the VM down. (recv would also ack, so we
        // avoid it to prove ready() alone unblocks the spawner.)
        std::future::pending::<()>().await;
        Ok(())
    });

    let pid = node.spawn_process(spec).expect("spawn acked via ready()");
    assert_eq!(pid.pid().node().as_str(), NODE);
    drop(vm);
}

#[test]
fn init_ack_on_completion_for_a_fire_and_forget_body() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that completes immediately without recv/ready: completion acks init,
    // then the process exits normal. The spawn still returns Ok.
    let spec = ProcessSpec::async_task(atom("fire_forget"), move |_ctx| async move { Ok(()) });

    let pid = node
        .spawn_process(spec)
        .expect("spawn acked via completion");
    assert_eq!(pid.pid().node().as_str(), NODE);
    drop(vm);
}

#[test]
fn init_err_before_ack_is_a_typed_init_failure() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // The body raises before acking: a typed InitFailed, NOT a generic crash.
    let spec = ProcessSpec::async_task(atom("bad_init"), move |_ctx| async move {
        Err(ExitReason::shutdown("boom".to_owned()))
    });

    match node.spawn_process(spec) {
        Err(SpawnProcessError::InitFailed { reason }) => assert_eq!(
            reason.decode::<Shutdown>(),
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
    let spec = ProcessSpec::async_task(atom("panic_init"), move |_ctx| async move {
        panic!("kaboom in init");
        #[allow(unreachable_code)]
        Ok(())
    });

    let outcome = node.spawn_process(spec);
    match outcome {
        Err(SpawnProcessError::InitFailed { reason }) => assert_eq!(
            reason.decode::<RustPanic>(),
            Ok(RustPanic {
                message: Bytes(b"kaboom in init".to_vec())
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
    let obs_spec = ProcessSpec::async_task(atom("observer"), move |mut ctx| async move {
        loop {
            match ctx.recv::<i64>().await {
                None => return Ok(()),
                Some(Delivery::Exit { reason, .. }) => {
                    let _ = tx.send(format!("{:?}", reason.as_term()));
                    return Ok(());
                }
                Some(_) => {}
            }
        }
    })
    .trap_exit(true);
    let observer = node.spawn_process(obs_spec).expect("spawn observer");

    // A worker linked to the observer: it acks init, then exits abnormally
    // post-ack. The abnormal exit propagates to the linked trapping observer.
    let worker_spec = ProcessSpec::async_task(atom("worker"), move |mut ctx| async move {
        ctx.ready();
        Err(ExitReason::shutdown("worker_done".to_owned()))
    })
    .link_to_parent(observer.pid().clone());
    node.spawn_process(worker_spec).expect("spawn worker");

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
fn finite_init_timeout_kills_the_pid_and_reports_timeout() {
    let vm = booted_vm();
    let node = vm.node().clone();

    // A body that neither recvs, readies, nor completes within the window: the
    // spawner's finite init timeout fires, kills the pid, and returns InitTimeout.
    let spec = ProcessSpec::async_task(atom("slow_init"), move |_ctx| async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    })
    .init_timeout(Duration::from_millis(150));

    let outcome = node.spawn_process(spec);
    assert!(
        matches!(outcome, Err(SpawnProcessError::InitTimeout)),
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

    node.spawn_process(ProcessSpec::async_task(atom("singleton"), looper))
        .expect("first spawn");

    // The second spawn under the same name must FAIL loudly (the OTP
    // {already_started, Pid} posture) -- a silently unregistered process
    // would let call(name, ..) reach a different process than the one
    // this spawn returned.
    let outcome = node.spawn_process(ProcessSpec::async_task(atom("singleton"), looper));
    match outcome {
        Err(SpawnProcessError::Spawn(error)) => {
            assert!(
                error.to_string().contains("already_started"),
                "the failure must carry already_started, got: {error}"
            );
        }
        other => panic!("expected Spawn(already_started..), got {other:?}"),
    }
    drop(vm);
}
