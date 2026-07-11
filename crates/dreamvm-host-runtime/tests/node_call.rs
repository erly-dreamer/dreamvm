//! End-to-end proof of `Node::call` over the DIRECT-WIRE alias gen_call
//! (v0.8 C3): an off-VM caller `gen_call`s a supervised Rust gen_server and
//! decodes its typed reply, the reply routing through the channel alias (the
//! `reply_gen_call` local-alias fix).
//!
//! The full seam, nothing mocked: a real `spawn_gen_server` install (mint pid +
//! register name + init + tokio drive task) on a real multi-thread runtime; the
//! scheduler kept alive on its own thread via `HeadlessVm` (so `call_blocking`
//! can block the test thread while the VM makes progress); a `Node` building the
//! OTP 24+ `{'$gen_call', {From, [alias | Ref]}, Req}` envelope, the server
//! answering via its ordinary `gen:reply`, and the alias-tagged reply routing
//! back through the channel alias to the off-VM caller.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{CallError, HeadlessVm, spawn_gen_server};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::Atom;
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn int_of(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

/// A multi-thread runtime so the gen_server drive task makes progress while the
/// `HeadlessVm` thread drives `run_one`.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// A server that answers `{A, B}` with `A + B`. A real `erly-genserver-core`
/// callback module; the request/reply shapes line up with the codec so the
/// off-VM `Node::call` speaks it directly.
struct Sum;

impl GenServer for Sum {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        // The codec's `#[term(tuple)]` for a named-field struct is the TAGGED
        // form `{sum_req, A, B}` (tag = snake(TypeName)), so the server matches
        // that shape -- exactly what a hand-written Erlang record clause reads.
        match &envelope.request {
            EtfTerm::Tuple(els)
                if els.len() == 3
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "sum_req") =>
            {
                CallReply::Reply {
                    reply_term: EtfTerm::Integer((int_of(&els[1]) + int_of(&els[2])) as i32),
                    state,
                }
            }
            _ => CallReply::Reply {
                reply_term: EtfTerm::Atom(atom("bad_request")),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

/// `{A, B}` -> the codec tuple the `Sum` server matches; reply is an `i64`.
#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct SumReq {
    a: i64,
    b: i64,
}

#[test]
fn call_blocking_reaches_a_supervised_gen_server_over_the_alias_wire() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(&mut sched, atom("sum"), EtfTerm::Nil, rt.handle()).expect("spawn sum");

    let vm = HeadlessVm::spawn(sched);

    // The off-VM caller gen_calls the server by name and decodes the i64 reply,
    // which routed back through the channel alias.
    let reply: i64 = vm
        .node()
        .call_blocking(atom("sum"), SumReq { a: 20, b: 22 })
        .expect("call sum");
    assert_eq!(reply, 42);

    // A second call on the same running VM (a fresh alias each time).
    let again: i64 = vm
        .node()
        .call_blocking(atom("sum"), SumReq { a: 1, b: 2 })
        .expect("call sum again");
    assert_eq!(again, 3);

    drop(vm);
    drop(rt);
}

/// Counts the info messages it receives; answers `count` with the tally.
struct InfoCounter;

impl GenServer for InfoCounter {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        match &envelope.request {
            EtfTerm::Tuple(els)
                if els.len() == 1
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "count") =>
            {
                CallReply::Reply {
                    reply_term: EtfTerm::Integer(state as i32),
                    state,
                }
            }
            _ => CallReply::Reply {
                reply_term: EtfTerm::Atom(atom("bad_request")),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state: state + 1 }
    }
}

#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct Count {}

#[derive(Encode, Clone)]
#[term(tuple)]
struct Ping {}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_reaches_a_gen_server_as_handle_info() {
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    // The gen_server drive task rides the test's own runtime; the scheduler runs
    // on the HeadlessVm thread.
    spawn_gen_server::<InfoCounter>(
        &mut sched,
        atom("ic"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn info counter");
    let vm = HeadlessVm::spawn(sched);
    let node = vm.node().clone();

    // Three bare sends -> three handle_info bumps. FIFO on the bounded lane and in
    // the mailbox, so they precede the count call below.
    for _ in 0..3 {
        node.send(atom("ic"), &Ping {}).await.expect("send ping");
    }

    // A follow-up call observes the tally: the sends were delivered as info.
    let count: i64 = node
        .call(atom("ic"), Count {}, std::time::Duration::from_secs(5))
        .await
        .expect("count call");
    assert_eq!(count, 3, "each Node::send arrived as a handle_info");

    // HeadlessVm shuts its runtime down with shutdown_background (non-blocking),
    // so dropping it from inside this tokio task is safe.
    drop(vm);
}

#[test]
fn spawn_gen_server_through_the_node_then_call_it() {
    // No pre-spawn, no separate runtime: boot the VM, then spawn the gen_server
    // OFF-VM through the Node (its drive task rides the VM's own runtime), and
    // call it -- the whole service lifecycle driven from outside the VM.
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = HeadlessVm::spawn(sched);

    let pid = vm
        .node()
        .spawn_gen_server::<Sum>(atom("sum2"), EtfTerm::Nil)
        .expect("spawn sum2 through the node");
    assert_eq!(pid.node().as_str(), NODE, "the spawned pid is node-local");

    let reply: i64 = vm
        .node()
        .call_blocking(atom("sum2"), SumReq { a: 30, b: 12 })
        .expect("call the node-spawned server");
    assert_eq!(reply, 42);

    drop(vm);
}

#[test]
fn call_to_an_unresolved_global_dest_is_a_typed_error() {
    let rt = runtime();
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = HeadlessVm::spawn(sched);

    // `{global, Name}` needs an off-VM resolver (a follow-on) -- a typed error,
    // not a hang.
    let outcome: Result<i64, CallError> = vm.node().call_blocking(
        dreamvm_messaging::Dest::Global(dreamvm_term::OffHeapTerm::detach(
            &dreamvm_term::Term::atom_indexed(dreamvm_term::AtomIndex::pack(atom("svc"), 0, 0)),
        )),
        SumReq { a: 1, b: 1 },
    );
    assert!(
        matches!(outcome, Err(CallError::UnresolvedDest(_))),
        "a global dest must be a typed UnresolvedDest error, got {outcome:?}"
    );

    drop(vm);
    drop(rt);
}
