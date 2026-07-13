//! v0.8 C2b proof: the two-term-worlds close. ONE `Request` protocol type,
//! `Add`, serves all three audiences at once --
//!
//! - (a) a native `Node::call` (the Rust caller tier, over `SchedulerRuntime`);
//! - (b) a raw wire `{'$gen_call', {From, Mref}, {add, A, B}}` -- the exact
//!   shape an Elixir `GenServer.call` puts on the wire (the C1 seam standard);
//! - (c) a garbage call, which routes to the REQUIRED `handle_foreign` arm
//!   without crashing the service (a foreign call is left un-replied,
//!   BEAM-faithfully) --
//!
//! and the SERVICE itself is written against the same `Add` type through the
//! typed callbacks: `handle_call` receives a decoded `Add` and returns a typed
//! reply the layer encodes back. No hand-written `erly_etf::Term` matching in the
//! callback body. Nothing mocked: a real `dreamvm_sched::Scheduler`, the real
//! `spawn_typed_gen_server` install over the C1 home, the real
//! `erly-genserver-core` dispatch.

#![cfg(feature = "beam")]

use std::time::Duration;
use std::{path::PathBuf, process::Command, sync::Arc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    HandleCall, NoMessage, SchedulerRuntime, TypedAction, TypedCallReply, TypedGenServer, calls,
    spawn_registered_typed_gen_server, spawn_typed_gen_server,
};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, Inspect, TermRef};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> DreamTerm {
    DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
}

/// A multi-thread runtime so the drive task makes progress while the test thread
/// polls `run_one`.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn load_get_state_probe(sched: &mut Scheduler) -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let erlc = PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    if !erlc.is_file() {
        return false;
    }
    let dir = std::env::temp_dir().join(format!(
        "dreamvm-get-state-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create probe dir");
    let source = dir.join("native_get_state_probe.erl");
    std::fs::write(
        &source,
        "-module(native_get_state_probe).\n-export([get_state/1, busy/1]).\nget_state(Pid) -> dreamvm_native:get_state(Pid).\nbusy(Pid) -> dreamvm_native:get_state(Pid, 10).\n",
    )
    .expect("write probe");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&source)
        .status()
        .expect("run erlc");
    assert!(status.success(), "compile get_state probe");
    let bytes = std::fs::read(dir.join("native_get_state_probe.beam")).expect("read probe");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower probe");
    sched.register_module(Arc::new(module));
    let _ = std::fs::remove_dir_all(dir);
    true
}

// ===========================================================================
// THE one protocol definition -- used caller-side AND server-side.
// ===========================================================================

/// `{add, A, B}` on the wire (`#[term(tuple)]` on a named struct is the TAGGED
/// form, tag = `snake(TypeName)` -- exactly what a hand-written Erlang record
/// clause reads). The reply is `{Sum, ForeignSoFar}`: the sum, plus how many
/// foreign (undecodable) messages the service has absorbed -- so a caller can
/// observe that `handle_foreign` ran without the service ever crashing.
#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply((i64, i64))]
struct Add {
    a: i64,
    b: i64,
}

#[derive(Encode, Decode, Request, Clone)]
#[term(tuple)]
#[reply(i64)]
struct GetForeignCount;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct DeferredAdd {
    value: i64,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Ping;

/// The typed service, written against `Add` through the codec -- no
/// `erly_etf::Term` in the callback bodies. State is the running foreign tally.
struct Calc {
    foreign_count: i64,
}

impl TypedGenServer for Calc {
    type Calls = calls![Add, GetForeignCount];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        self.foreign_count += 1;
        TypedAction::Continue
    }
}

impl HandleCall<Add> for Calc {
    fn handle_call(&mut self, req: Add) -> TypedCallReply<(i64, i64)> {
        TypedCallReply::Reply((req.a + req.b, self.foreign_count))
    }
}

impl HandleCall<GetForeignCount> for Calc {
    fn handle_call(&mut self, _request: GetForeignCount) -> TypedCallReply<i64> {
        TypedCallReply::Reply(self.foreign_count)
    }
}

struct DeferredCalc {
    release: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl TypedGenServer for DeferredCalc {
    type Calls = calls![DeferredAdd, Ping];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<DeferredAdd> for DeferredCalc {
    fn handle_call(&mut self, request: DeferredAdd) -> TypedCallReply<i64> {
        let release = self.release.take().expect("one deferred request");
        TypedCallReply::defer(async move {
            let _ = release.await;
            request.value + 1
        })
    }
}

impl HandleCall<Ping> for DeferredCalc {
    fn handle_call(&mut self, _request: Ping) -> TypedCallReply<i64> {
        TypedCallReply::Reply(7)
    }
}

// ===========================================================================
// E3: a service whose state renders for get_state (Inspect + inspect_state).
// ===========================================================================

/// A session state that derives `Inspect`: `hits` renders, `token` is redacted
/// (a secret an introspection tool must never surface).
#[derive(Encode, Inspect, Clone)]
struct SessionState {
    hits: i64,
    #[inspect(redact)]
    token: i64,
}

/// A typed service that OPTS IN to `dreamvm_native:get_state` by overriding
/// `inspect_state` to render its `Inspect` state.
struct Session {
    state: SessionState,
}

impl TypedGenServer for Session {
    type Calls = Add;
    type Cast = Add;
    type Info = Add;

    fn handle_cast(&mut self, _msg: Add) -> TypedAction {
        TypedAction::Continue
    }

    fn handle_info(&mut self, _msg: Add) -> TypedAction {
        TypedAction::Continue
    }

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }

    // The one-line opt-in: render the derived-Inspect state for get_state.
    fn inspect_state(&self) -> Option<&dyn Inspect> {
        Some(&self.state)
    }
}

impl HandleCall<Add> for Session {
    fn handle_call(&mut self, _req: Add) -> TypedCallReply<(i64, i64)> {
        TypedCallReply::Reply((self.state.hits, 0))
    }
}

/// Enqueue `{system, {Caller, Tag}, get_state}` -- the exact wire term
/// `sys:get_state` (and `dreamvm_native:get_state`) put on the target's mailbox.
fn send_sys_get_state(sched: &mut Scheduler, server: &ErlPid, caller: &ErlPid, tag: &ErlRef) {
    let envelope = DreamTerm::tuple(vec![
        atom_term("system"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(tag.clone())),
        ]),
        atom_term("get_state"),
    ]);
    assert!(
        sched.process_table_mut().send(server, envelope),
        "the sys get_state message must enqueue into the server's mailbox"
    );
}

// ===========================================================================
// harness (raw-wire path -- the Elixir-caller stand-in)
// ===========================================================================

fn whereis(sched: &Scheduler, name: &str) -> ErlPid {
    match sched
        .process_table()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => p,
        other => panic!("{name} must resolve to a pid, got {other:?}"),
    }
}

/// A fresh caller parked `Waiting` so a reply wakes it.
fn spawn_caller(sched: &mut Scheduler) -> ErlPid {
    let caller = sched.process_table_mut().spawn(SpawnOpts::default());
    sched.process_table_mut().get_mut(&caller).unwrap().status = ProcessStatus::Waiting;
    caller
}

/// Enqueue `{'$gen_call', {Caller, Mref}, Request}` -- the exact wire term
/// `gen_server:call` emits for a local caller.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &ErlPid,
    caller: &ErlPid,
    mref: &ErlRef,
    request: DreamTerm,
) {
    let envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(dreamvm_term::Pid::new(caller.clone())),
            DreamTerm::reference(dreamvm_term::Ref::new(mref.clone())),
        ]),
        request,
    ]);
    assert!(
        sched.process_table_mut().send(server, envelope),
        "gen_call must enqueue into the server's mailbox"
    );
}

fn send_message(sched: &mut Scheduler, server: &ErlPid, message: DreamTerm) {
    assert!(
        sched.process_table_mut().send(server, message),
        "the message must enqueue into the server's mailbox"
    );
}

/// Poll `run_one` until the caller's mailbox holds the `{Mref, Reply}` reply,
/// returning the `Reply` element; or `None` after `tries` slots (no reply).
fn poll_reply(
    sched: &mut Scheduler,
    caller: &ErlPid,
    mref: &ErlRef,
    tries: usize,
) -> Option<DreamTerm> {
    for _ in 0..tries {
        let _ = sched.run_one();
        let proc = sched
            .process_table_mut()
            .get_mut(caller)
            .expect("caller alive");
        if let dreamvm_mailbox::RecvResult::Consumed(msg) = proc.inbox.try_receive(|t| {
            matches!(t.view(), ReprView::Tuple(p) if p.len() == 2
                && matches!(p[0].view(), ReprView::Ref(r) if r.inner() == mref))
        }) {
            let ReprView::Tuple(pair) = msg.view() else {
                unreachable!("matched a 2-tuple")
            };
            return Some(pair[1].clone());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// The `{add, A, B}` request term a hand-written Elixir/Erlang caller would send
/// (the tagged tuple `#[term(tuple)]` `Add` encodes to). Built by hand -- NOT
/// via the codec -- so this genuinely stands in for a non-Rust caller.
fn add_request(a: i64, b: i64) -> DreamTerm {
    DreamTerm::tuple(vec![
        atom_term("add"),
        DreamTerm::from(a),
        DreamTerm::from(b),
    ])
}

fn foreign_count_request() -> DreamTerm {
    DreamTerm::tuple(vec![atom_term("get_foreign_count")])
}

/// Extract the `Sum` and `ForeignSoFar` from a `{Sum, Foreign}` reply tuple.
fn sum_and_foreign(reply: &DreamTerm) -> (i64, i64) {
    let ReprView::Tuple(p) = reply.view() else {
        panic!("expected a 2-tuple reply, got {:?}", reply.view())
    };
    let int = |t: &DreamTerm| match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected an int, got {other:?}"),
    };
    (int(&p[0]), int(&p[1]))
}

// ===========================================================================
// The proofs.
// ===========================================================================

/// (b) A raw wire `$gen_call` carrying the exact `{add, A, B}` shape reaches the
/// typed service and gets a typed reply -- the Elixir-caller stand-in, decoded
/// through the codec at the boundary.
#[test]
fn raw_wire_gen_call_reaches_the_typed_service() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("calc"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn calc");
    assert_eq!(
        pid,
        whereis(&sched, "calc"),
        "the service registers its name"
    );

    let caller = spawn_caller(&mut sched);
    let mref = ErlRef::new(atom(NODE), 0, &[1, 0, 0]).expect("ref");
    send_gen_call(&mut sched, &pid, &caller, &mref, add_request(20, 22));

    let reply = poll_reply(&mut sched, &caller, &mref, 400).expect("a reply reaches the caller");
    let (sum, foreign) = sum_and_foreign(&reply);
    assert_eq!(
        sum, 42,
        "the typed handle_call decoded {{add,20,22}} and summed"
    );
    assert_eq!(foreign, 0, "no foreign message seen yet");

    let count_caller = spawn_caller(&mut sched);
    let count_ref = ErlRef::new(atom(NODE), 0, &[2, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &count_caller,
        &count_ref,
        foreign_count_request(),
    );
    let count = poll_reply(&mut sched, &count_caller, &count_ref, 400)
        .expect("the second request type reaches the same service");
    assert!(
        matches!(count.view(), ReprView::Int(0)),
        "the second route keeps its distinct integer reply"
    );

    drop(rt);
}

#[test]
fn typed_deferred_reply_keeps_the_service_responsive() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("deferred_calc"),
        DeferredCalc {
            release: Some(release_rx),
        },
        rt.handle(),
    )
    .expect("spawn deferred calc");

    let slow_caller = spawn_caller(&mut sched);
    let slow_ref = ErlRef::new(atom(NODE), 0, &[30, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &slow_caller,
        &slow_ref,
        DreamTerm::tuple(vec![atom_term("deferred_add"), DreamTerm::from(41_i64)]),
    );
    assert!(
        poll_reply(&mut sched, &slow_caller, &slow_ref, 20).is_none(),
        "the deferred request waits for its future"
    );

    let ping_caller = spawn_caller(&mut sched);
    let ping_ref = ErlRef::new(atom(NODE), 0, &[31, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &ping_caller,
        &ping_ref,
        DreamTerm::tuple(vec![atom_term("ping")]),
    );
    let ping = poll_reply(&mut sched, &ping_caller, &ping_ref, 400)
        .expect("the service handles another call while the first reply waits");
    assert!(matches!(ping.view(), ReprView::Int(7)));

    release_tx.send(()).expect("release deferred reply");
    let reply = poll_reply(&mut sched, &slow_caller, &slow_ref, 400)
        .expect("the completed future replies through the original call tag");
    assert!(matches!(reply.view(), ReprView::Int(42)));

    drop(rt);
}

/// (c) A garbage `$gen_call` routes to the REQUIRED `handle_foreign` arm without
/// crashing: the garbage caller is left un-replied (times out, BEAM-faithful),
/// and a follow-up good call proves the service is alive AND that
/// `handle_foreign` ran (the foreign tally is now 1).
#[test]
fn garbage_call_routes_to_handle_foreign_without_crashing() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("calc"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn calc");

    // A call whose payload decodes as no protocol (`{bogus, "nope"}`).
    let garbage = DreamTerm::tuple(vec![
        atom_term("bogus"),
        DreamTerm::binary(b"nope".to_vec()),
    ]);
    let bad_caller = spawn_caller(&mut sched);
    let bad_mref = ErlRef::new(atom(NODE), 0, &[7, 0, 0]).expect("ref");
    send_gen_call(&mut sched, &pid, &bad_caller, &bad_mref, garbage);

    // The foreign call is never answered: poll a generous window and confirm no
    // reply arrived (the caller would time out in real gen_server:call).
    assert!(
        poll_reply(&mut sched, &bad_caller, &bad_mref, 60).is_none(),
        "a foreign call must be left un-replied (BEAM-faithful timeout)"
    );

    // The service survived and handle_foreign ran: a good call now reports a
    // foreign tally of 1.
    let good_caller = spawn_caller(&mut sched);
    let good_mref = ErlRef::new(atom(NODE), 0, &[8, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &good_caller,
        &good_mref,
        add_request(1, 2),
    );
    let reply = poll_reply(&mut sched, &good_caller, &good_mref, 400)
        .expect("the service must still answer good calls");
    let (sum, foreign) = sum_and_foreign(&reply);
    assert_eq!(sum, 3, "the service still sums after absorbing the garbage");
    assert_eq!(
        foreign, 1,
        "handle_foreign must have absorbed exactly the one garbage message"
    );

    drop(rt);
}

#[test]
fn foreign_casts_and_info_messages_preserve_updated_state() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("calc"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn calc");

    send_message(
        &mut sched,
        &pid,
        DreamTerm::tuple(vec![atom_term("$gen_cast"), atom_term("bogus")]),
    );
    send_message(&mut sched, &pid, atom_term("also_bogus"));

    let caller = spawn_caller(&mut sched);
    let mref = ErlRef::new(atom(NODE), 0, &[10, 0, 0]).expect("ref");
    send_gen_call(&mut sched, &pid, &caller, &mref, add_request(2, 3));
    let reply = poll_reply(&mut sched, &caller, &mref, 400).expect("the service still replies");
    let (sum, foreign_count) = sum_and_foreign(&reply);
    assert_eq!(sum, 5);
    assert_eq!(
        foreign_count, 2,
        "mutations made by handle_foreign must survive the raw adapter"
    );

    drop(rt);
}

#[test]
fn beam_constructor_failures_leave_the_name_available_for_retry() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let name = atom("calc");
    let name_index = AtomIndex::pack(name.clone(), 0, 0);

    let failed = spawn_registered_typed_gen_server::<Calc, _>(
        &mut sched,
        name.clone(),
        EtfTerm::Nil,
        rt.handle(),
        |_| Err(EtfTerm::Atom(atom("bad_init"))),
    );
    assert!(failed.is_err());
    assert!(sched.process_table().whereis_name(&name_index).is_none());

    let panicked = spawn_registered_typed_gen_server::<Calc, _>(
        &mut sched,
        name.clone(),
        EtfTerm::Nil,
        rt.handle(),
        |_| panic!("constructor exploded"),
    );
    assert!(panicked.is_err());
    assert!(sched.process_table().whereis_name(&name_index).is_none());

    spawn_typed_gen_server(&mut sched, name, Calc { foreign_count: 0 }, rt.handle())
        .expect("the same name can be used after both failed starts");

    drop(rt);
}

/// (a) A native `Node::call` speaks the SAME `Add` type the service is written
/// against -- one protocol definition, caller-side and server-side, end to end.
#[test]
fn native_node_call_speaks_the_same_protocol() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_typed_gen_server(
        &mut sched,
        atom("calc"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn calc");

    let vm = SchedulerRuntime::spawn(sched);

    // The off-VM caller builds `Add` (the same type `Calc::Call` decodes) and
    // gets back the typed `(i64, i64)` reply.
    let (sum, foreign): (i64, i64) = vm
        .node()
        .call_blocking(atom("calc"), Add { a: 20, b: 22 })
        .expect("native call over the typed service");
    assert_eq!(
        sum, 42,
        "the native caller and the service share one Add type"
    );
    assert_eq!(foreign, 0);

    // A second call on the same running VM.
    let (again, _): (i64, i64) = vm
        .node()
        .call_blocking(atom("calc"), Add { a: 100, b: 1 })
        .expect("second native call");
    assert_eq!(again, 101);

    let foreign_count: i64 = vm
        .node()
        .call_blocking(atom("calc"), GetForeignCount)
        .expect("a second request type with a distinct reply");
    assert_eq!(foreign_count, 0);

    drop(vm);
    drop(rt);
}

/// E3: a `sys:get_state`-shaped round trip against a native typed gen_server
/// returns `{ok, State}` where State is the `Inspect`-rendered map -- rendered
/// WHERE the state lives (synchronously in the drive task's handle_sys), with
/// the `#[inspect(redact)]` field replaced by `'$redacted'`. This is the
/// transport `dreamvm_native:get_state/1` rides.
#[test]
fn sys_get_state_returns_the_inspect_rendered_state() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("session"),
        Session {
            state: SessionState {
                hits: 3,
                token: 999,
            },
        },
        rt.handle(),
    )
    .expect("spawn session");

    let caller = spawn_caller(&mut sched);
    let tag = ErlRef::new(atom(NODE), 0, &[9, 0, 0]).expect("ref");
    send_sys_get_state(&mut sched, &pid, &caller, &tag);

    let reply = poll_reply(&mut sched, &caller, &tag, 400).expect("a get_state reply arrives");

    // reply = {ok, #{hits => 3, token => '$redacted'}}
    let ReprView::Tuple(ok_pair) = reply.view() else {
        panic!("expected {{ok, Map}}, got {:?}", reply.view())
    };
    assert_eq!(ok_pair.len(), 2);
    assert!(
        matches!(ok_pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "the sys reply is OTP-verbatim {{ok, State}}"
    );
    let map = &ok_pair[1];
    let get = |key: &str| match map.view() {
        ReprView::Map(sm) => sm
            .as_slice()
            .iter()
            .find(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == key))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("key {key} not in rendered state")),
        other => panic!("expected a map, got {other:?}"),
    };
    assert_eq!(
        get("hits"),
        DreamTerm::from(3_i64),
        "a plain field renders its value"
    );
    assert!(
        matches!(get("token").view(), ReprView::Atom(a) if a.atom().as_str() == "$redacted"),
        "a #[inspect(redact)] field never surfaces its value"
    );

    drop(rt);
}

/// The DREAM wrapper uses the same real system-message transport, but returns
/// the state directly so application diagnostics do not need to unpack the
/// internal `{ok, State}` acknowledgement.
#[test]
fn dreamvm_native_get_state_returns_the_rendered_state() {
    let rt = runtime();
    let bifs = BifTable::new();
    assert!(
        dreamvm_bif_erlang::process::ProcessBifTable::new()
            .lookup("dreamvm_native", "get_state", 1)
            .is_some()
    );
    let mut sched = Scheduler::with_node(AtomTable::default(), bifs, Some(NODE));
    if !load_get_state_probe(&mut sched) {
        eprintln!("skip: pinned erlc not installed");
        return;
    }

    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("session"),
        Session {
            state: SessionState {
                hits: 3,
                token: 999,
            },
        },
        rt.handle(),
    )
    .expect("spawn session");

    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone());
    let process = vm.node().bind_pid(pid);
    let state: dreamvm_nif::OwnedTerm = vm
        .node()
        .eval_blocking("native_get_state_probe", "get_state", &[process])
        .expect("get_state succeeds");
    let raw = state.borrow().raw();
    let ReprView::Map(map) = raw.view() else {
        panic!("expected rendered state map, got {:?}", raw.view())
    };
    let field = |name: &str| {
        map.as_slice()
            .iter()
            .find(|(key, _)| {
                matches!(key.view(), ReprView::Atom(atom) if atom.atom().as_str() == name)
            })
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    assert_eq!(field("hits"), DreamTerm::from(3_i64));
    assert!(matches!(field("token").view(), ReprView::Atom(a) if a.atom().as_str() == "$redacted"));
}

#[test]
fn dreamvm_native_get_state_softens_timeout_to_busy() {
    let rt = runtime();
    let bifs = BifTable::new();
    let mut sched = Scheduler::with_node(AtomTable::default(), bifs, Some(NODE));
    if !load_get_state_probe(&mut sched) {
        eprintln!("skip: pinned erlc not installed");
        return;
    }
    let silent = sched.process_table_mut().spawn(SpawnOpts::default());
    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone());
    let process = vm.node().bind_pid(silent);

    let result: Atom = vm
        .node()
        .eval_blocking("native_get_state_probe", "busy", &[process])
        .expect("timeout is a value, not an exception");
    assert_eq!(result.as_str(), "$busy");
}

#[test]
fn dreamvm_native_get_state_returns_undefined_for_a_dead_process() {
    let rt = runtime();
    let bifs = BifTable::new();
    let mut sched = Scheduler::with_node(AtomTable::default(), bifs, Some(NODE));
    if !load_get_state_probe(&mut sched) {
        eprintln!("skip: pinned erlc not installed");
        return;
    }
    let dead = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .exit_process(&dead, dreamvm_process::ExitReason::Normal);
    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone());
    let process = vm.node().bind_pid(dead);

    let result: Atom = vm
        .node()
        .eval_blocking("native_get_state_probe", "get_state", &[process])
        .expect("a dead process is a soft result");
    assert_eq!(result.as_str(), "undefined");
}
