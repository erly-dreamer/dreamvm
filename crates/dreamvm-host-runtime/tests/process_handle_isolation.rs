//! Off-VM process handles keep colliding local pid values attached to one VM.

use std::collections::HashSet;
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, HandleCall, IntoNodeDest, NoMessage, NodeDestError, ProcessSpec, SchedulerRuntime,
    SendError, TypedAction, TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::{Delivery, ProcessEffectError, ReplyScopeError, Request};
use dreamvm_nif::{Decode, Encode, TermRef};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Add(i64);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Get;

struct Counter(i64);

impl TypedGenServer for Counter {
    type Calls = calls![Add, Get];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Add> for Counter {
    fn handle_call(&mut self, request: Add) -> TypedCallReply<i64> {
        self.0 += request.0;
        TypedCallReply::Reply(self.0)
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(&mut self, _request: Get) -> TypedCallReply<i64> {
        TypedCallReply::Reply(self.0)
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    SchedulerRuntime::spawn(scheduler)
}

#[test]
fn colliding_pids_never_cross_vm_process_handles() {
    let vm_a = runtime();
    let vm_b = runtime();
    let process_a = vm_a
        .node()
        .spawn_named_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn A counter");
    let process_b = vm_b
        .node()
        .spawn_named_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn B counter");

    assert_eq!(
        process_a.pid(),
        process_b.pid(),
        "independent nonode pid spaces must exercise the collision"
    );
    let process_a_clone = process_a.clone();
    assert_eq!(process_a, process_a_clone);
    assert_ne!(process_a, process_b);

    // ProcessHandle owns mutable routing machinery, but its Eq and Hash
    // implementations observe only its immutable pid and VM-scope identity.
    #[allow(clippy::mutable_key_type)]
    let mut handles = HashSet::new();
    assert!(handles.insert(process_a.clone()));
    assert!(!handles.insert(process_a_clone));
    assert!(handles.insert(process_b.clone()));
    assert_eq!(handles.len(), 2);

    let encoded = dreamvm_nif::encode_to_term(&process_a);
    assert_eq!(
        encoded.as_pid().expect("handle encodes as pid").inner(),
        process_a.pid()
    );
    assert_eq!(
        process_a
            .call_blocking(Add(7), CALL_TIMEOUT)
            .expect("call A"),
        7
    );
    let explicitly_bound = vm_a.node().assume_pid_scope(process_a.pid().clone());
    assert_eq!(
        explicitly_bound
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("bound A"),
        7
    );

    let cross: Result<i64, CallError> =
        vm_b.node()
            .call_blocking(&process_a, Add(100), CALL_TIMEOUT);
    assert!(matches!(
        cross,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_b.call_blocking(Get, CALL_TIMEOUT).expect("read B"),
        0,
        "rejecting A's handle must happen before B's colliding process receives"
    );
    let outcomes = vm_b.node().multi_call_blocking::<Add>(
        vec![process_a.clone().into_node_dest()],
        Add(100),
        std::time::Duration::from_millis(20),
    );
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes[0].result(),
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_b
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("read B again"),
        0
    );

    drop(vm_a);
    let vm_c = runtime();
    let process_c = vm_c
        .node()
        .spawn_named_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn recreated counter");
    assert_eq!(process_a.pid(), process_c.pid());

    let stale: Result<i64, CallError> =
        vm_c.node().call_blocking(process_a, Add(100), CALL_TIMEOUT);
    assert!(matches!(
        stale,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_c.call_blocking(Get, CALL_TIMEOUT).expect("read C"),
        0
    );
    assert_eq!(
        process_c
            .call_blocking(Add(3), CALL_TIMEOUT)
            .expect("call C"),
        3
    );
}

#[test]
fn detached_reply_capabilities_remain_bound_to_their_vm() {
    let vm_a = runtime();
    let vm_b = runtime();
    let node_a = vm_a.node().clone();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let server = node_a
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                while let Some(delivery) = ctx.recv::<Add>().await {
                    if let Delivery::Call { from, .. } = delivery {
                        reply_tx.send(from).expect("hand reply to detached work");
                    }
                }
                Ok(())
            })
            .registered(atom("reply_scope_server")),
        )
        .expect("spawn reply-scope server");

    let foreign_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(7), std::time::Duration::from_millis(50)))
        })
    };
    let foreign_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes first reply capability");
    assert!(matches!(
        vm_b.node().reply(foreign_reply, 7_i64),
        Err(SendError::ReplyScope(ReplyScopeError::ForeignVm))
    ));
    assert!(matches!(
        foreign_call.join().expect("foreign call thread"),
        Err(CallError::Timeout)
    ));

    let (cross_tx, cross_rx) = tokio::sync::oneshot::channel();
    let (cross_result_tx, cross_result_rx) = std::sync::mpsc::channel();
    vm_b.node()
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let reply = cross_rx.await.expect("receive foreign reply capability");
                cross_result_tx
                    .send(ctx.reply(reply, 8_i64))
                    .expect("report context reply result");
                Ok(())
            })
            .registered(atom("foreign_reply_context")),
        )
        .expect("spawn foreign reply context");
    let context_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(8), std::time::Duration::from_millis(50)))
        })
    };
    let context_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes context reply capability");
    assert!(
        cross_tx.send(context_reply).is_ok(),
        "send capability to foreign process context"
    );
    assert!(matches!(
        cross_result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("foreign context reports reply result"),
        Err(ProcessEffectError::ReplyScope(ReplyScopeError::ForeignVm))
    ));
    assert!(matches!(
        context_call.join().expect("context call thread"),
        Err(CallError::Timeout)
    ));

    let local_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(9), std::time::Duration::from_secs(5)))
        })
    };
    let local_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes second reply capability");
    node_a
        .reply(local_reply, 9_i64)
        .expect("originating node accepts detached reply");
    assert_eq!(
        local_call
            .join()
            .expect("local call thread")
            .expect("local reply arrives"),
        9
    );
}
