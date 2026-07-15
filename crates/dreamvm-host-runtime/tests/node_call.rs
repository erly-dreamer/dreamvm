//! End-to-end tests for calls and sends through an off-VM `Node`.
//!
//! A real scheduler and gen_server exercise alias-backed replies, typed calls,
//! partial multi-call results, runtime ownership, and destination resolution.
//! The via-registry case loads a committed callback fixture, so the suite does
//! not need an Erlang compiler at runtime.

#![cfg(feature = "beam")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, Node, NodeDest, SchedulerRuntime, SpawnError, ThreadTierPool, spawn_gen_server,
};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, OffHeapTerm, Term};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::Atom;
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &Atom) -> AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

/// A `{via, Module, Name}` destination for the committed resolver fixture.
fn via_dest(module: &str, target: &erly_symbols::Pid) -> NodeDest {
    let name_term = OffHeapTerm::detach(&Term::tuple(vec![
        Term::pid(dreamvm_term::Pid::new(target.clone())),
        Term::atom_indexed(AtomIndex::pack(atom("resolver_probe"), 0, 0)),
    ]));
    NodeDest::Via(atom(module), name_term)
}

fn int_of(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

/// A multi-thread runtime so the gen_server drive task makes progress while the
/// `SchedulerRuntime` thread drives `run_one`.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// Build a public `Node` without starting the scheduler and fill its bounded
/// ingress lane. The next async operation must wait for capacity.
fn node_with_saturated_ingress(sched: &Scheduler) -> Node {
    let ingress = sched.host_op_bounded_sender();
    loop {
        let op = dreamvm_node_substrate::HostOp::Unregister {
            name: atom("unused"),
        };
        match ingress.try_send(op) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => break,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                panic!("scheduler ingress closed before the test started")
            }
        }
    }

    Node::new(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    )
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

struct FailsInit;

impl GenServer for FailsInit {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Err(EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("bad_config")),
            EtfTerm::Atom(atom("missing_port")),
        ]))
    }

    fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: EtfTerm::Atom(atom("unreachable")),
            state,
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

    let vm = SchedulerRuntime::spawn(sched);

    // The off-VM caller gen_calls the server by name and decodes the i64 reply,
    // which routed back through the channel alias.
    let reply: i64 = vm
        .node()
        .call_blocking(
            atom("sum"),
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .expect("call sum");
    assert_eq!(reply, 42);

    // A second call on the same running VM (a fresh alias each time).
    let again: i64 = vm
        .node()
        .call_blocking(
            atom("sum"),
            SumReq { a: 1, b: 2 },
            std::time::Duration::from_secs(2),
        )
        .expect("call sum again");
    assert_eq!(again, 3);

    drop(vm);
    drop(rt);
}

#[test]
fn call_blocking_timeout_reclaims_the_reply_alias() {
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let node = Node::new(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    );
    let caller = std::thread::spawn(move || {
        let reply: Result<i64, CallError> = node.call_blocking(
            atom("missing_server"),
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(1),
        );
        reply
    });

    // Wait for the caller to deposit its reply sender before driving the VM.
    // Running the scheduler in this loop can admit and remove the deposit
    // between observations, which makes the intermediate assertion race under
    // full-suite contention.
    let admission_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while sched.off_vm_eval_pending_count() == 0 && std::time::Instant::now() < admission_deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        1,
        "the caller must deposit one reply route before scheduler admission"
    );

    let aliases = sched.process_table().alias_registry_handle();
    let registration_deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while aliases.read().expect("alias registry poisoned").is_empty()
        && std::time::Instant::now() < registration_deadline
    {
        let _ = sched.run_one();
        std::thread::yield_now();
    }
    assert_eq!(
        aliases.read().expect("alias registry poisoned").len(),
        1,
        "scheduler admission must register the reply channel alias"
    );
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "scheduler admission must consume the pending reply route"
    );

    assert!(matches!(
        caller.join().expect("caller thread"),
        Err(CallError::Timeout)
    ));

    let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !aliases.read().expect("alias registry poisoned").is_empty()
        && std::time::Instant::now() < cleanup_deadline
    {
        let _ = sched.run_one();
        std::thread::yield_now();
    }
    assert_eq!(
        aliases.read().expect("alias registry poisoned").len(),
        0,
        "timeout must unregister the reply alias so a late reply is dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_call_scatters_and_gathers_partial_results() {
    // Two live `Sum` servers plus one absent name: multi_call answers with both
    // replies and reports the absent dest as a non-replier (the OTP multi_call
    // shape). A single shared deadline bounds the whole gather.
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    for name in ["sum_a", "sum_b"] {
        spawn_gen_server::<Sum>(
            &mut sched,
            atom(name),
            EtfTerm::Nil,
            &tokio::runtime::Handle::current(),
        )
        .expect("spawn sum");
    }
    let vm = SchedulerRuntime::spawn(sched);
    let node = vm.node().clone();

    let dests = vec![
        NodeDest::Name(atom("sum_a")),
        NodeDest::Name(atom("sum_b")),
        NodeDest::Name(atom("nonexistent")),
    ];
    let (replies, failed) = node
        .multi_call(
            dests,
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .await;

    assert_eq!(replies.len(), 2, "both live servers replied");
    assert!(
        replies.iter().all(|(_, r)| *r == 42),
        "each Sum answered 20 + 22"
    );
    let replied: Vec<&str> = replies
        .iter()
        .map(|(d, _)| match d {
            NodeDest::Name(a) => a.as_str(),
            _ => "?",
        })
        .collect();
    assert!(replied.contains(&"sum_a") && replied.contains(&"sum_b"));

    assert_eq!(failed.len(), 1, "the absent dest is the only non-replier");
    assert!(matches!(&failed[0], NodeDest::Name(a) if a.as_str() == "nonexistent"));

    drop(vm);
}

#[test]
fn multi_call_blocking_gathers_partial_results_off_the_worker() {
    // The thread-tier twin: same scatter/gather from a non-async thread while the
    // VM drives replies on the SchedulerRuntime thread.
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    for name in ["msum_a", "msum_b"] {
        spawn_gen_server::<Sum>(&mut sched, atom(name), EtfTerm::Nil, rt.handle()).expect("spawn");
    }
    let vm = SchedulerRuntime::spawn(sched);

    let (replies, failed): (Vec<(NodeDest, i64)>, Vec<NodeDest>) = vm.node().multi_call_blocking(
        vec![
            NodeDest::Name(atom("msum_a")),
            NodeDest::Name(atom("msum_b")),
            NodeDest::Name(atom("gone")),
        ],
        SumReq { a: 20, b: 22 },
        std::time::Duration::from_secs(2),
    );

    assert_eq!(replies.len(), 2, "both live servers replied");
    assert!(replies.iter().all(|(_, r)| *r == 42));
    assert_eq!(failed.len(), 1, "the absent dest is the sole non-replier");
    assert!(matches!(&failed[0], NodeDest::Name(a) if a.as_str() == "gone"));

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
    // on the SchedulerRuntime thread.
    spawn_gen_server::<InfoCounter>(
        &mut sched,
        atom("ic"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn info counter");
    let vm = SchedulerRuntime::spawn(sched);
    let node = vm.node().clone();

    // Three bare sends -> three handle_info bumps. FIFO on the bounded lane and in
    // the mailbox, so they precede the count call below.
    for _ in 0..3 {
        node.send(atom("ic"), Ping {}).await.expect("send ping");
    }

    // A follow-up call observes the tally: the sends were delivered as info.
    let count: i64 = node
        .call(atom("ic"), Count {}, std::time::Duration::from_secs(5))
        .await
        .expect("count call");
    assert_eq!(count, 3, "each Node::send arrived as a handle_info");

    // SchedulerRuntime shuts its runtime down with shutdown_background (non-blocking),
    // so dropping it from inside this tokio task is safe.
    drop(vm);
}

#[test]
fn send_blocking_reaches_a_gen_server_from_an_os_thread() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<InfoCounter>(&mut sched, atom("blocking_ic"), EtfTerm::Nil, rt.handle())
        .expect("spawn info counter");
    let vm = SchedulerRuntime::spawn(sched);

    for _ in 0..3 {
        vm.node()
            .send_blocking(atom("blocking_ic"), Ping {})
            .expect("queue blocking send");
    }

    let count: i64 = vm
        .node()
        .call_blocking(
            atom("blocking_ic"),
            Count {},
            std::time::Duration::from_secs(2),
        )
        .expect("count call");
    assert_eq!(count, 3, "each blocking send arrived as handle_info");

    drop(vm);
    drop(rt);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_runtime_borrows_the_host_runtime() {
    // The `14-embedding.md` lent-runtime mode: the host owns the tokio runtime
    // and DREAM's scheduler thread + drive tasks land on it via a Handle.
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(
        &mut sched,
        atom("sum_lent"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn sum_lent");

    // Lend the test's own runtime -- no runtime is owned by the VM.
    let vm = SchedulerRuntime::spawn_with_handle(sched, tokio::runtime::Handle::current());

    let reply: i64 = vm
        .node()
        .call(
            atom("sum_lent"),
            SumReq { a: 19, b: 23 },
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("call over the borrowed runtime");
    assert_eq!(reply, 42);

    // Drop joins the scheduler thread but must NOT tear down the host runtime
    // (the test framework owns it) -- no shutdown_background here.
    drop(vm);
}

#[test]
fn spawn_gen_server_through_the_node_then_call_it() {
    // No pre-spawn, no separate runtime: boot the VM, then spawn the gen_server
    // OFF-VM through the Node (its drive task rides the VM's own runtime), and
    // call it -- the whole service lifecycle driven from outside the VM.
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched);

    let pid = vm
        .node()
        .spawn_gen_server_blocking::<Sum>(atom("sum2"), EtfTerm::Nil)
        .expect("spawn sum2 through the node");
    assert_eq!(
        pid.pid().node().as_str(),
        NODE,
        "the spawned pid is node-local"
    );

    let reply: i64 = vm
        .node()
        .call_blocking(
            pid,
            SumReq { a: 30, b: 12 },
            std::time::Duration::from_secs(2),
        )
        .expect("call the node-spawned pid directly");
    assert_eq!(reply, 42);

    drop(vm);
}

#[test]
fn node_spawn_preserves_the_gen_server_init_reason() {
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched);

    let result = vm
        .node()
        .spawn_gen_server_blocking::<FailsInit>(atom("fails_init"), EtfTerm::Nil);

    let expected = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("bad_config")),
        EtfTerm::Atom(atom("missing_port")),
    ]);
    assert!(
        matches!(result, Err(SpawnError::InitFailed { ref reason }) if *reason == expected),
        "the Node boundary must retain the exact BEAM init reason; got {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_resolves_a_via_dest_through_whereis_name() {
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let bytes = dreamvm_test_fixtures::fixture_bytes("fiber_via_registry");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse resolver fixture");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower resolver");
    sched.register_module(Arc::new(module));
    let target = spawn_gen_server::<Sum>(
        &mut sched,
        atom("sum_svc"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn sum_svc");

    let vm = SchedulerRuntime::spawn(sched);

    // The non-pid name forces the registry callback to run. It returns the
    // target pid, and the original call resumes against that process.
    let reply: i64 = vm
        .node()
        .call(
            via_dest("fiber_via_registry", &target),
            SumReq { a: 40, b: 2 },
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("via-resolved call");
    assert_eq!(reply, 42);

    drop(vm);
}

#[tokio::test]
async fn call_timeout_includes_the_ingress_wait() {
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let node = node_with_saturated_ingress(&sched);

    let outcome: Result<i64, CallError> = node
        .call(
            atom("sum"),
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_millis(25),
        )
        .await;

    assert!(
        matches!(outcome, Err(CallError::Timeout)),
        "a saturated ingress lane must consume the call deadline, got {outcome:?}"
    );
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "timing out before ingress must reclaim the pending reply sender"
    );
}

#[test]
fn call_to_an_unresolved_global_dest_is_a_typed_error() {
    let rt = runtime();
    let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched);

    // `{global, Name}` needs an off-VM resolver (a follow-on) -- a typed error,
    // not a hang.
    let outcome: Result<i64, CallError> = vm.node().call_blocking(
        NodeDest::Global(dreamvm_term::OffHeapTerm::detach(
            &dreamvm_term::Term::atom_indexed(dreamvm_term::AtomIndex::pack(atom("svc"), 0, 0)),
        )),
        SumReq { a: 1, b: 1 },
        std::time::Duration::from_secs(2),
    );
    assert!(
        matches!(outcome, Err(CallError::Destination(_))),
        "a global dest must be a typed destination error, got {outcome:?}"
    );

    drop(vm);
    drop(rt);
}
