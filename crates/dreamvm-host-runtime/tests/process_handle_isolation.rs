//! Off-VM process handles keep colliding local pid values attached to one VM.

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, HandleCall, IntoNodeDest, NoMessage, NodeDest, NodeDestError, SchedulerRuntime,
    TypedAction, TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, TermRef};
use dreamvm_sched::Scheduler;
use erly_symbols::Atom;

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
        .spawn_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn A counter");
    let process_b = vm_b
        .node()
        .spawn_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn B counter");

    assert_eq!(
        process_a.pid(),
        process_b.pid(),
        "independent nonode pid spaces must exercise the collision"
    );
    let encoded = dreamvm_nif::encode_to_term(&process_a);
    assert_eq!(
        encoded.as_pid().expect("handle encodes as pid").inner(),
        process_a.pid()
    );
    assert_eq!(process_a.call_blocking(Add(7)).expect("call A"), 7);
    let explicitly_bound = vm_a.node().bind_pid(process_a.pid().clone());
    assert_eq!(explicitly_bound.call_blocking(Get).expect("bound A"), 7);

    let cross: Result<i64, CallError> = vm_b.node().call_blocking(&process_a, Add(100));
    assert!(matches!(
        cross,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_b.call_blocking(Get).expect("read B"),
        0,
        "rejecting A's handle must happen before B's colliding process receives"
    );
    let (replies, failed): (Vec<(NodeDest, i64)>, Vec<NodeDest>) = vm_b.node().multi_call_blocking(
        vec![process_a.clone().into_node_dest()],
        Add(100),
        std::time::Duration::from_millis(20),
    );
    assert!(replies.is_empty());
    assert_eq!(failed.len(), 1);
    assert_eq!(process_b.call_blocking(Get).expect("read B again"), 0);

    drop(vm_a);
    let vm_c = runtime();
    let process_c = vm_c
        .node()
        .spawn_typed_gen_server_blocking(atom("counter"), Counter(0))
        .expect("spawn recreated counter");
    assert_eq!(process_a.pid(), process_c.pid());

    let stale: Result<i64, CallError> = vm_c.node().call_blocking(process_a, Add(100));
    assert!(matches!(
        stale,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(process_c.call_blocking(Get).expect("read C"), 0);
    assert_eq!(process_c.call_blocking(Add(3)).expect("call C"), 3);
}
