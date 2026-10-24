//! End-to-end tests for calls and sends through an off-VM `Node`.
//!
//! A real scheduler and gen_server exercise alias-backed replies, typed calls,
//! partial multi-call results, runtime ownership, and destination resolution.
//! The via-registry case loads a committed callback fixture, so the suite does
//! not need an Erlang compiler at runtime.

#![cfg(feature = "beam")]

mod common;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::raw_gen_server::{Action, Call, CallReply, GenServer};
use dreamvm_host_runtime::{
    CallError, IntoNodeDest, MultiCallOutcome, Node, NodeDest, RegisteredNameOwner, ResolveError,
    SchedulerRuntime, ServiceSpec, SpawnError, ThreadTierPool, runtime_assembly, spawn_gen_server,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_messaging::Request;
use dreamvm_nif::{
    Decode, Encode, EncodeContext, EncodeSource, OwnedDecodeCapacityRequest, OwnedDecodeProgress,
    OwnedDecodeSession, OwnedTerm, OwnedTermDocumentCapacityRequest, SemanticTermDocumentProgress,
    SemanticTermDocumentSession,
};
use dreamvm_sched::Scheduler;
use dreamvm_term::AtomIndex;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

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
                .map_err(|_| "reserve exact reply cursor".to_owned())?,
            OwnedDecodeProgress::Ready { value, .. } => return Ok(value),
            OwnedDecodeProgress::Failed { rejection, .. } => return Err(format!("{rejection:?}")),
            _ => return Err("unsupported owned decode capacity".to_owned()),
        };
    }
}

fn registered_raw_service<G: GenServer>(name: Atom) -> ServiceSpec {
    ServiceSpec::gen_server::<G>(EtfTerm::Nil).registered(name)
}

/// A `{via, Module, Name}` destination for the committed resolver fixture.
fn via_dest(node: &Node, module: &str, target: &dreamvm_term::Pid) -> NodeDest {
    let name = node
        .eval_selected_sources_blocking(
            module,
            "name",
            vec![EncodeSource::from_owned(target.clone())],
            std::time::Duration::from_secs(5),
        )
        .expect("the BEAM registry fixture constructs its exact tuple name");
    let mut session = SemanticTermDocumentSession::new(name);
    loop {
        session = match session.resume() {
            SemanticTermDocumentProgress::Pending { session, .. } => session,
            SemanticTermDocumentProgress::NeedCapacity {
                session,
                request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("reserve exact resolver-name cursor")),
            SemanticTermDocumentProgress::Ready {
                source, document, ..
            } => {
                source
                    .retire()
                    .expect("retire projected resolver-name source");
                return NodeDest::via(atom(module), document);
            }
            SemanticTermDocumentProgress::Failed { rejection, .. } => {
                panic!("project exact resolver name: {rejection:?}");
            }
            SemanticTermDocumentProgress::NeedCapacity { request, .. } => {
                panic!("unexpected resolver-name capacity request: {request:?}");
            }
        };
    }
}

fn int_of(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

#[test]
fn borrowed_destinations_convert_without_manual_cloning() {
    let name = atom("service");
    let node_name = NodeName::parse("dream@host").unwrap();

    assert_eq!((&name).into_node_dest().as_local_name(), Some(&name));
    let borrowed_pair = (&name, &node_name).into_node_dest();
    assert_eq!(borrowed_pair.as_name_on_node(), Some((&name, &node_name)));

    let pair = (name.clone(), node_name.clone());
    let converted_pair = (&pair).into_node_dest();
    assert_eq!(converted_pair.as_name_on_node(), Some((&name, &node_name)));

    let destination = NodeDest::local_name(name.clone());
    assert_eq!((&destination).into_node_dest().as_local_name(), Some(&name));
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
            Err(error) if error.is_full() => break,
            Err(_) => {
                panic!("scheduler ingress closed before the test started")
            }
        }
    }

    runtime_assembly::node_from_runtime_parts(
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

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        // The codec's `#[term(tuple)]` for a named-field struct is the TAGGED
        // form `{sum_req, A, B}` (tag = snake(TypeName)), so the server matches
        // that shape -- exactly what a hand-written Erlang record clause reads.
        match &call.request {
            EtfTerm::Tuple(els)
                if els.len() == 3
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "sum_req") =>
            {
                let reply = EtfTerm::Integer((int_of(&els[1]) + int_of(&els[2])) as i32);
                call.reply(reply, state)
            }
            _ => call.reply(EtfTerm::Atom(atom("bad_request")), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

/// Accepts the same request as `Sum` but deliberately returns the wrong reply
/// type so multi-call can prove that decode failures retain their cause.
struct WrongReply;

impl GenServer for WrongReply {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Atom(atom("not_an_integer")), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

struct WrongMapReply;

impl GenServer for WrongMapReply {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        let pairs = (0..64)
            .map(|value| {
                (
                    EtfTerm::SmallInteger(value),
                    EtfTerm::SmallInteger(value + 1),
                )
            })
            .collect();
        call.reply(EtfTerm::Map(pairs), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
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

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Atom(atom("unreachable")), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }
}

/// Exercises OTP's stop-with-reply `try ... after` contract through the public
/// raw facade. The promised reply must survive a failing termination callback;
/// the callback panic must still become the service's exit reason.
struct PanickingTerminate;

impl GenServer for PanickingTerminate {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.stop(
            EtfTerm::Integer(42),
            EtfTerm::Atom(atom("requested_stop")),
            state,
        )
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn terminate(_reason: EtfTerm, _state: Self::State, _: &mut Ctx<'_>) {
        panic!("termination callback failed");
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

/// The same wire request without `Clone`, with an observable encoder call.
struct CountedSumReq {
    a: i64,
    b: i64,
    encodes: Arc<AtomicUsize>,
}

impl Encode for CountedSumReq {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        self.encodes.fetch_add(1, Ordering::SeqCst);
        (atom("sum_req"), self.a, self.b).encode(context)
    }
}

impl Request for CountedSumReq {
    type Reply = i64;
}

#[test]
fn call_blocking_reaches_a_supervised_gen_server_over_the_alias_wire() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(&mut sched, atom("sum"), EtfTerm::Nil, rt.handle()).expect("spawn sum");

    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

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
fn call_blocking_to_an_absent_name_returns_noproc_promptly() {
    let rt = runtime();
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let started = std::time::Instant::now();

    let result: Result<i64, CallError> = vm.node().call_blocking(
        atom("missing_server"),
        SumReq { a: 20, b: 22 },
        std::time::Duration::from_secs(5),
    );

    let Err(CallError::ServerDown(reason)) = result else {
        panic!("absent server must report ServerDown(noproc), got {result:?}");
    };
    assert_eq!(
        decode_owned::<Atom>(reason.clone())
            .expect("atom reason")
            .as_str(),
        "noproc"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "noproc must not consume the five-second call deadline"
    );

    drop(vm);
    drop(rt);
}

#[test]
fn call_decode_failure_retains_the_map_payload_without_its_envelope() {
    use std::collections::HashMap;

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<WrongMapReply>(
        &mut sched,
        atom("wrong_map_reply"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("spawn wrong-map-reply server");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let result: Result<i64, CallError> = vm.node().call_blocking(
        atom("wrong_map_reply"),
        SumReq { a: 1, b: 2 },
        std::time::Duration::from_secs(5),
    );
    let Err(CallError::Decode { source, .. }) = result else {
        panic!("a map reply must retain its typed mismatch source: {result:?}");
    };
    let payload = decode_owned::<HashMap<i64, i64>>(source)
        .expect("the retained source is the reply map, not its alias envelope");
    assert_eq!(payload.len(), 64);
    assert_eq!(payload.get(&0), Some(&1));
    assert_eq!(payload.get(&63), Some(&64));

    drop(vm);
    drop(rt);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_call_scatters_and_gathers_partial_results() {
    // The slow timeout is first in the input. Outcomes must still keep input
    // order while retaining distinct timeout, decode, and resolve errors.
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(
        &mut sched,
        atom("sum_a"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn sum");
    spawn_gen_server::<WrongReply>(
        &mut sched,
        atom("wrong_reply"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn wrong-reply server");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let node = vm.node().clone();

    let dests = vec![
        NodeDest::local_name(atom("nonexistent")),
        NodeDest::local_name(atom("sum_a")),
        NodeDest::local_name(atom("wrong_reply")),
        NodeDest::via(atom("missing_registry"), atom("key")),
    ];
    let encodes = Arc::new(AtomicUsize::new(0));
    let outcomes: Vec<MultiCallOutcome<i64>> = node
        .multi_call(
            &dests,
            CountedSumReq {
                a: 20,
                b: 22,
                encodes: Arc::clone(&encodes),
            },
            std::time::Duration::from_millis(250),
        )
        .await;

    assert_eq!(encodes.load(Ordering::SeqCst), 1);
    assert_eq!(outcomes.len(), 4);
    assert_eq!(
        outcomes[0].destination().as_local_name().map(Atom::as_str),
        Some("nonexistent")
    );
    assert!(matches!(
        outcomes[0].result(),
        Err(CallError::ServerDown(reason))
            if decode_owned::<Atom>(reason.clone()).is_ok_and(|reason| reason.as_str() == "noproc")
    ));
    assert_eq!(
        outcomes[1].destination().as_local_name().map(Atom::as_str),
        Some("sum_a")
    );
    assert!(matches!(outcomes[1].result(), Ok(reply) if *reply == 42));
    assert_eq!(
        outcomes[2].destination().as_local_name().map(Atom::as_str),
        Some("wrong_reply")
    );
    match outcomes[2].result() {
        Err(CallError::Decode { source, .. }) => assert_eq!(
            decode_owned::<Atom>(source.clone())
                .expect("failed decode preserves the exact reply")
                .as_str(),
            "not_an_integer"
        ),
        other => panic!("wrong reply must retain its exact source, got {other:?}"),
    }
    assert_eq!(
        outcomes[3]
            .destination()
            .as_via()
            .map(|(module, _)| module.as_str()),
        Some("missing_registry")
    );
    let registry = match outcomes[3].result() {
        Err(CallError::Resolve(
            ResolveError::Eval { module, .. } | ResolveError::NotPid { module, .. },
        )) => module,
        other => panic!("missing via registry must retain a resolve error, got {other:?}"),
    };
    assert_eq!(registry.as_str(), "missing_registry");

    drop(vm);
}

#[tokio::test]
async fn multi_call_reports_a_stopped_vm() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let node = runtime_assembly::node_from_runtime_parts(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        ThreadTierPool::new(1),
    );
    drop(sched);

    let outcomes = node
        .multi_call(
            vec![NodeDest::local_name(atom("stopped_vm"))],
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(1),
        )
        .await;

    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0].result(), Err(CallError::VmStopped)));
}

#[test]
fn multi_call_blocking_preserves_input_order_across_mixed_outcomes() {
    // The thread-tier twin: same scatter/gather from a non-async thread while the
    // VM drives replies on the SchedulerRuntime thread.
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(&mut sched, atom("msum"), EtfTerm::Nil, rt.handle()).expect("spawn");
    spawn_gen_server::<WrongReply>(&mut sched, atom("mwrong_reply"), EtfTerm::Nil, rt.handle())
        .expect("spawn wrong-reply server");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let encodes = Arc::new(AtomicUsize::new(0));
    let outcomes: Vec<MultiCallOutcome<i64>> = vm.node().multi_call_blocking(
        vec![
            NodeDest::local_name(atom("gone")),
            NodeDest::local_name(atom("msum")),
            NodeDest::local_name(atom("mwrong_reply")),
            NodeDest::global(atom("global_service")),
        ],
        CountedSumReq {
            a: 20,
            b: 22,
            encodes: Arc::clone(&encodes),
        },
        std::time::Duration::from_millis(250),
    );

    assert_eq!(encodes.load(Ordering::SeqCst), 1);
    assert_eq!(outcomes.len(), 4);
    assert_eq!(
        outcomes[0].destination().as_local_name().map(Atom::as_str),
        Some("gone")
    );
    assert!(matches!(
        outcomes[0].result(),
        Err(CallError::ServerDown(reason))
            if decode_owned::<Atom>(reason.clone()).is_ok_and(|reason| reason.as_str() == "noproc")
    ));
    assert_eq!(
        outcomes[1].destination().as_local_name().map(Atom::as_str),
        Some("msum")
    );
    assert!(matches!(outcomes[1].result(), Ok(reply) if *reply == 42));
    assert_eq!(
        outcomes[2].destination().as_local_name().map(Atom::as_str),
        Some("mwrong_reply")
    );
    assert!(matches!(
        outcomes[2].result(),
        Err(CallError::Decode { .. })
    ));
    assert!(outcomes[3].destination().as_global().is_some());
    assert!(matches!(outcomes[3].result(), Err(CallError::Resolve(_))));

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

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        match &call.request {
            EtfTerm::Tuple(els)
                if els.len() == 1
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "count") =>
            {
                call.reply(EtfTerm::Integer(state as i32), state)
            }
            _ => call.reply(EtfTerm::Atom(atom("bad_request")), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> Action<Self::State> {
        Action::Continue { state: state + 1 }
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
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    // The gen_server drive task rides the test's own runtime; the scheduler runs
    // on the SchedulerRuntime thread.
    spawn_gen_server::<InfoCounter>(
        &mut sched,
        atom("ic"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn info counter");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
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
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<InfoCounter>(&mut sched, atom("blocking_ic"), EtfTerm::Nil, rt.handle())
        .expect("spawn info counter");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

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
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<Sum>(
        &mut sched,
        atom("sum_lent"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn sum_lent");

    // Lend the test's own runtime -- no runtime is owned by the VM.
    let vm = SchedulerRuntime::spawn_with_handle(sched, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");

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
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let pid = vm
        .node()
        .spawn_service_blocking(registered_raw_service::<Sum>(atom("sum2")))
        .expect("spawn sum2 through the node");
    assert_eq!(
        pid.pid().node_atom().as_str(),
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
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let result = vm
        .node()
        .spawn_service_blocking(registered_raw_service::<FailsInit>(atom("fails_init")));

    let expected = (atom("bad_config"), atom("missing_port"));
    assert!(
        matches!(result, Err(SpawnError::InitFailed { ref reason }) if decode_owned::<(Atom, Atom)>(reason.clone()).is_ok_and(|actual| actual == expected)),
        "the Node boundary must retain the exact BEAM init reason; got {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_stop_reply_survives_a_terminate_panic() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let service = vm
        .node()
        .spawn_service(registered_raw_service::<PanickingTerminate>(atom(
            "panicking_terminate",
        )))
        .await
        .expect("raw service starts");

    // Poll the monitor registration before the call so it observes the real
    // panic reason rather than `noproc` after the process is reclaimed.
    let waiter = service.clone();
    let (reason, reply) = tokio::join!(
        biased;
        waiter.wait(),
        service.call(SumReq { a: 20, b: 22 }, std::time::Duration::from_secs(2),),
    );

    assert_eq!(reply.expect("the stop reply is still delivered"), 42);
    let (tag, message) = decode_owned::<(Atom, String)>(
        reason.expect("the registered monitor observes service exit"),
    )
    .expect("native panic reason");
    assert_eq!(tag.as_str(), "rust_panic");
    assert_eq!(message, "termination callback failed");
}

#[test]
fn raw_service_collision_reports_a_registered_port_owner() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let name = atom("port_owned_service");
    let port = sched
        .vm_identity_domain()
        .mint_port(7)
        .expect("mint local port fixture");
    let boot_name = name.clone();
    let boot_port = port.clone();
    let vm = SchedulerRuntime::spawn_with_service(sched, move |scheduler, _runtime| {
        scheduler
            .test_with_resident_ops(|residents| {
                residents.register_port(AtomIndex::pack(boot_name.clone(), 0, 0), boot_port.clone())
            })
            .expect("register port fixture on the scheduler owner");
        Ok::<_, std::convert::Infallible>(common::NoopRuntimeService)
    })
    .expect("scheduler runtime starts");

    let error = vm
        .node()
        .spawn_service_blocking(registered_raw_service::<Sum>(name.clone()))
        .expect_err("a service cannot replace a registered port");

    assert!(matches!(
        error,
        SpawnError::AlreadyStarted {
            name: conflicting,
            existing: RegisteredNameOwner::Port(existing),
        } if conflicting == name && existing == port
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_and_blocking_service_spawns_report_the_same_collision() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let node = vm.node().clone();
    let name = atom("one_service_owner");
    let first = node
        .spawn_service(registered_raw_service::<Sum>(name.clone()))
        .await
        .expect("start the first service");

    let async_error = node
        .spawn_service(registered_raw_service::<Sum>(name.clone()))
        .await
        .expect_err("the async start sees the occupied name");
    let blocking_node = node.clone();
    let blocking_name = name.clone();
    let blocking_error = tokio::task::spawn_blocking(move || {
        blocking_node
            .spawn_service_blocking(registered_raw_service::<Sum>(blocking_name))
            .expect_err("the blocking start sees the occupied name")
    })
    .await
    .expect("blocking task joins");

    for error in [async_error, blocking_error] {
        assert!(matches!(
            error,
            SpawnError::AlreadyStarted {
                name: conflicting,
                existing: RegisteredNameOwner::Pid(pid),
            } if conflicting == name && pid == first.pid().clone()
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_resolves_a_via_dest_through_whereis_name() {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let bytes = dreamvm_test_fixtures::fixture_bytes("fiber_via_registry");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse resolver fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower resolver");
    let activated = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate resolver fixture through the canonical module owner");
    sched.register_module(activated);
    let target = spawn_gen_server::<Sum>(
        &mut sched,
        atom("sum_svc"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn sum_svc");

    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    // The non-pid name forces the registry callback to run. It returns the
    // target pid, and the original call resumes against that process.
    let reply: i64 = vm
        .node()
        .call(
            via_dest(vm.node(), "fiber_via_registry", &target),
            SumReq { a: 40, b: 2 },
            std::time::Duration::from_secs(5),
        )
        .await
        .expect("via-resolved call");
    assert_eq!(reply, 42);

    let blocking_node = vm.node().clone();
    let blocking_dest = via_dest(vm.node(), "fiber_via_registry", &target);
    let blocking_reply: i64 = tokio::task::spawn_blocking(move || {
        blocking_node.call_blocking(
            blocking_dest,
            SumReq { a: 20, b: 22 },
            std::time::Duration::from_secs(5),
        )
    })
    .await
    .expect("blocking caller joins")
    .expect("blocking via-resolved call");
    assert_eq!(blocking_reply, 42);

    drop(vm);
}

#[tokio::test]
async fn call_timeout_includes_the_ingress_wait() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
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
fn call_blocking_timeout_includes_the_ingress_wait() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let node = node_with_saturated_ingress(&sched);

    let outcome: Result<i64, CallError> = node.call_blocking(
        atom("sum"),
        SumReq { a: 20, b: 22 },
        std::time::Duration::from_millis(25),
    );

    assert!(matches!(outcome, Err(CallError::Timeout)));
    assert_eq!(
        sched.off_vm_eval_pending_count(),
        0,
        "an admission timeout must reclaim the pending reply sender"
    );
}

#[test]
fn call_blocking_reports_vm_stop_while_waiting_for_ingress() {
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let node = node_with_saturated_ingress(&sched);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(25));
        drop(sched);
    });

    let outcome: Result<i64, CallError> = node.call_blocking(
        atom("sum"),
        SumReq { a: 20, b: 22 },
        std::time::Duration::from_secs(2),
    );

    assert!(matches!(outcome, Err(CallError::VmStopped)));
    stopper.join().expect("stopper thread completes");
}

#[test]
fn blocking_call_to_an_unresolved_global_dest_is_a_typed_resolve_error() {
    let rt = runtime();
    let sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    // Blocking calls run the same resolver as async calls and retain its typed
    // error rather than rejecting the destination form.
    let outcome: Result<i64, CallError> = vm.node().call_blocking(
        NodeDest::global(atom("svc")),
        SumReq { a: 1, b: 1 },
        std::time::Duration::from_secs(2),
    );
    let registry = match outcome {
        Err(CallError::Resolve(
            ResolveError::Eval { module, .. } | ResolveError::NotPid { module, .. },
        )) => module,
        other => panic!("a missing global resolver must be a resolve error, got {other:?}"),
    };
    assert_eq!(registry, atom("global"));

    drop(vm);
    drop(rt);
}
