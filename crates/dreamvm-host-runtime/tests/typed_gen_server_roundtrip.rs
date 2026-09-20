//! Typed gen_server integration across Rust calls and BEAM wire terms.
//!
//! One `Add` request type serves a native `Node::call`, a raw
//! `{'$gen_call', {From, Mref}, {add, A, B}}`, and the typed service callback.
//! Foreign messages exercise the channel-specific fallback policies.
//!
//! The tests run a real scheduler and gen_server dispatcher. The BEAM wrapper
//! used by the get-state cases is a committed fixture rather than source
//! compiled during the test.

#![cfg(feature = "beam")]

mod common;

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, HandleCall, NoMessage, SchedulerRuntime, ShutdownOutcome, TypedAction,
    TypedCallReply, TypedGenServer, calls, spawn_registered_typed_gen_server,
    spawn_typed_gen_server,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, Inspect, OwnedTerm, TermBuilder, TermRef};
use dreamvm_process::{ExitReason, ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{
    AtomIndex, OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term as DreamTerm,
};
use erly_symbols::{Atom, Ref as ErlRef};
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

fn load_get_state_probe(sched: &mut Scheduler) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("native_get_state_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse probe fixture");
    let module: DreamModule = lower(&repr, &get_state_bif_table()).expect("lower probe");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate get-state probe through the canonical module owner");
}

fn get_state_bif_table() -> BifTable {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    bifs
}

// ===========================================================================
// The protocol definition shared by callers and the service.
// ===========================================================================

/// `{add, A, B}` on the wire (`#[term(tuple)]` on a named struct is the TAGGED
/// form, tag = `snake(TypeName)` -- exactly what a hand-written Erlang record
/// clause reads). The reply is `{Sum, ForeignSoFar}`: the sum, plus how many
/// foreign (undecodable) messages the service has absorbed -- so a caller can
/// observe that the channel-specific fallback ran without crashing the service.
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

#[derive(Encode, Decode, Request, Debug)]
#[term(tuple)]
#[reply(OwnedTerm)]
struct UnknownCall {
    value: i64,
}

/// A transparent request used to prove owned binary backing survives the
/// complete off-VM call, mailbox, typed callback, and reply route.
struct EchoOwned(OwnedTerm);

impl Encode for EchoOwned {
    fn encode(&self, builder: &mut TermBuilder) {
        self.0.encode(builder);
    }

    fn encode_owned(self, builder: &mut TermBuilder) {
        self.0.encode_owned(builder);
    }
}

impl Decode for EchoOwned {
    fn decode(term: TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        <OwnedTerm as Decode>::decode(term).map(Self)
    }
}

impl Request for EchoOwned {
    type Reply = OwnedTerm;
}

struct EchoOwnedService;

impl TypedGenServer for EchoOwnedService {
    type Calls = EchoOwned;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<EchoOwned> for EchoOwnedService {
    fn handle_call(&mut self, request: EchoOwned, _: &mut SvcCtx<'_>) -> TypedCallReply<OwnedTerm> {
        TypedCallReply::Reply(request.0)
    }
}

struct DefaultForeignPolicy {
    terminated: Arc<Mutex<Option<OwnedTerm>>>,
}

impl TypedGenServer for DefaultForeignPolicy {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, reason: OwnedTerm, _: &mut SvcCtx<'_>) {
        *self.terminated.lock().expect("termination probe lock") = Some(reason);
    }
}

/// The typed service, written against `Add` through the codec -- no
/// `erly_etf::Term` in the callback bodies. State is the running foreign tally.
struct Calc {
    foreign_count: i64,
}

impl TypedGenServer for Calc {
    type Calls = calls![Add, GetForeignCount];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign_call(
        &mut self,
        _term: TermRef<'_>,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<OwnedTerm> {
        self.foreign_count += 1;
        TypedCallReply::Reply(OwnedTerm::encode_owned(atom("unsupported_call")))
    }

    fn handle_foreign_cast(&mut self, _term: TermRef<'_>, _: &mut SvcCtx<'_>) -> TypedAction {
        self.foreign_count += 1;
        TypedAction::Continue
    }

    fn handle_foreign_info(&mut self, _term: TermRef<'_>, _: &mut SvcCtx<'_>) -> TypedAction {
        self.foreign_count += 1;
        TypedAction::Continue
    }
}

impl HandleCall<Add> for Calc {
    fn handle_call(&mut self, req: Add, _: &mut SvcCtx<'_>) -> TypedCallReply<(i64, i64)> {
        TypedCallReply::Reply((req.a + req.b, self.foreign_count))
    }
}

impl HandleCall<GetForeignCount> for Calc {
    fn handle_call(
        &mut self,
        _request: GetForeignCount,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<i64> {
        TypedCallReply::Reply(self.foreign_count)
    }
}

struct DeferredCalc {
    release: Option<tokio::sync::oneshot::Receiver<()>>,
    started: Option<std::sync::mpsc::Sender<()>>,
}

impl TypedGenServer for DeferredCalc {
    type Calls = calls![DeferredAdd, Ping];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<DeferredAdd> for DeferredCalc {
    fn handle_call(&mut self, request: DeferredAdd, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        let release = self.release.take().expect("one deferred request");
        if let Some(started) = self.started.take() {
            let _ = started.send(());
        }
        TypedCallReply::defer(async move {
            let _ = release.await;
            request.value + 1
        })
    }
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct PanicDeferred;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct PendingDeferred;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct StopDeferred;

struct DeferredLifecycle {
    pending: Option<PendingProbe>,
    termination_observer: Option<DreamPid>,
}

struct PendingProbe {
    started: std::sync::mpsc::Sender<()>,
    dropped: std::sync::mpsc::Sender<()>,
}

struct DropNotice(Option<std::sync::mpsc::Sender<()>>);

impl Drop for DropNotice {
    fn drop(&mut self) {
        if let Some(dropped) = self.0.take() {
            let _ = dropped.send(());
        }
    }
}

impl TypedGenServer for DeferredLifecycle {
    type Calls = calls![PanicDeferred, PendingDeferred, StopDeferred, Ping];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, context: &mut SvcCtx<'_>) {
        if let Some(observer) = self.termination_observer {
            context
                .send(observer, 88_i64)
                .expect("deferred lifecycle cleanup notification queues");
        }
    }
}

impl HandleCall<PanicDeferred> for DeferredLifecycle {
    fn handle_call(&mut self, _request: PanicDeferred, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::defer(async move {
            tokio::task::yield_now().await;
            panic!("deferred reply failed")
        })
    }
}

impl HandleCall<PendingDeferred> for DeferredLifecycle {
    fn handle_call(
        &mut self,
        _request: PendingDeferred,
        _: &mut SvcCtx<'_>,
    ) -> TypedCallReply<i64> {
        let probe = self.pending.take().expect("one pending deferred request");
        TypedCallReply::defer(async move {
            let _drop_notice = DropNotice(Some(probe.dropped));
            let _ = probe.started.send(());
            std::future::pending::<i64>().await
        })
    }
}

impl HandleCall<StopDeferred> for DeferredLifecycle {
    fn handle_call(&mut self, _request: StopDeferred, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::stop_no_reply(atom("stop_requested"))
    }
}

impl HandleCall<Ping> for DeferredLifecycle {
    fn handle_call(&mut self, _request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::Reply(7)
    }
}

impl HandleCall<Ping> for DeferredCalc {
    fn handle_call(&mut self, _request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::Reply(7)
    }
}

/// A typed service that explicitly turns linked exits into mailbox messages.
struct TrappingTypedService;

impl TypedGenServer for TrappingTypedService {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn trap_exit() -> bool {
        true
    }
}

struct StartedEffects {
    deliveries: i64,
}

impl TypedGenServer for StartedEffects {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = i64;

    fn started(&mut self, context: &mut SvcCtx<'_>) -> TypedAction {
        assert_eq!(self.deliveries, -1, "started runs exactly once");
        self.deliveries = 0;
        let destination = context.self_pid().clone();
        context.send_self(1_i64).expect("self-send queues");
        let cancelled = context
            .start_timer(destination.clone(), Duration::ZERO, 9_i64)
            .expect("wrapped timer queues");
        context
            .cancel_timer(&cancelled)
            .expect("cancellation queues after its arm");
        context
            .send_after(destination, Duration::ZERO, 2_i64)
            .expect("bare timer queues");
        TypedAction::Continue
    }

    fn handle_info(&mut self, message: i64, _context: &mut SvcCtx<'_>) -> TypedAction {
        self.deliveries = self.deliveries * 10 + message;
        TypedAction::Continue
    }
}

impl HandleCall<Ping> for StartedEffects {
    fn handle_call(&mut self, _request: Ping, _context: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::Reply(self.deliveries)
    }
}

struct TerminationEffects {
    observer: DreamPid,
    timer: Option<DreamRef>,
    published_timer: Arc<Mutex<Option<DreamRef>>>,
}

impl TypedGenServer for TerminationEffects {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn started(&mut self, context: &mut SvcCtx<'_>) -> TypedAction {
        let timer = context
            .send_after(self.observer.clone(), Duration::from_secs(60), 99_i64)
            .expect("termination probe timer queues");
        *self.published_timer.lock().expect("timer probe lock") = Some(timer.clone());
        self.timer = Some(timer);
        context
            .send(self.observer.clone(), 1_i64)
            .expect("ready notification queues");
        TypedAction::Continue
    }

    fn terminate(mut self, _reason: OwnedTerm, context: &mut SvcCtx<'_>) {
        let timer = self.timer.take().expect("started installed a timer");
        context
            .cancel_timer(&timer)
            .expect("termination cancellation queues");
        context
            .send(self.observer, 7_i64)
            .expect("termination cleanup notification queues");
    }
}

struct TerminationPanic;

impl TypedGenServer for TerminationPanic {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _reason: OwnedTerm, _context: &mut SvcCtx<'_>) {
        panic!("termination callback failed");
    }
}

// ===========================================================================
// A service whose state renders for get_state (Inspect + inspect_state).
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

    fn handle_cast(&mut self, _msg: Add, _: &mut SvcCtx<'_>) -> TypedAction {
        TypedAction::Continue
    }

    fn handle_info(&mut self, _msg: Add, _: &mut SvcCtx<'_>) -> TypedAction {
        TypedAction::Continue
    }

    // The one-line opt-in: render the derived-Inspect state for get_state.
    fn inspect_state(&self) -> Option<&dyn Inspect> {
        Some(&self.state)
    }
}

impl HandleCall<Add> for Session {
    fn handle_call(&mut self, _req: Add, _: &mut SvcCtx<'_>) -> TypedCallReply<(i64, i64)> {
        TypedCallReply::Reply((self.state.hits, 0))
    }
}

/// Enqueue `{system, {Caller, Tag}, get_state}` -- the exact wire term
/// `sys:get_state` (and `dreamvm_native:get_state`) put on the target's mailbox.
fn send_sys_get_state(sched: &mut Scheduler, server: &DreamPid, caller: &DreamPid, tag: &ErlRef) {
    let tag = common::local_ref(sched, tag.clone());
    let envelope = DreamTerm::tuple(vec![
        atom_term("system"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(caller.clone()),
            DreamTerm::reference(tag),
        ]),
        atom_term("get_state"),
    ]);
    assert!(
        sched.test_with_resident_ops(|residents| residents.send(server, envelope)),
        "the sys get_state message must enqueue into the server's mailbox"
    );
}

// ===========================================================================
// harness (raw-wire path -- the Elixir-caller stand-in)
// ===========================================================================

fn whereis(sched: &Scheduler, name: &str) -> DreamPid {
    match sched
        .process_services()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => p,
        other => panic!("{name} must resolve to a pid, got {other:?}"),
    }
}

/// A fresh caller parked `Waiting` so a reply wakes it.
fn spawn_caller(sched: &mut Scheduler) -> DreamPid {
    let caller = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_rescheduled(&caller, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    caller
}

/// Enqueue `{'$gen_call', {Caller, Mref}, Request}` -- the exact wire term
/// `gen_server:call` emits for a local caller.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &DreamPid,
    caller: &DreamPid,
    mref: &ErlRef,
    request: DreamTerm,
) {
    let mref = common::local_ref(sched, mref.clone());
    let envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(caller.clone()),
            DreamTerm::reference(mref),
        ]),
        request,
    ]);
    assert!(
        sched.test_with_resident_ops(|residents| residents.send(server, envelope)),
        "gen_call must enqueue into the server's mailbox"
    );
}

fn send_message(sched: &mut Scheduler, server: &DreamPid, message: DreamTerm) {
    assert!(
        sched.test_with_resident_ops(|residents| residents.send(server, message)),
        "the message must enqueue into the server's mailbox"
    );
}

/// Poll `run_one` until the caller's mailbox holds the `{Mref, Reply}` reply,
/// returning the `Reply` element; or `None` after `tries` slots (no reply).
fn poll_reply(
    sched: &mut Scheduler,
    caller: &DreamPid,
    mref: &ErlRef,
    tries: usize,
) -> Option<DreamTerm> {
    for _ in 0..tries {
        let _ = sched.run_one();
        let received = sched
            .test_with_resident_mut_preserving_membership(caller, |process| {
                process.inbox.try_receive(|term| {
                    matches!(term.view(), ReprView::Tuple(parts) if parts.len() == 2
                        && matches!(parts[0].view(), ReprView::Ref(reference) if reference.to_erly() == *mref))
                })
            })
            .expect("caller alive");
        if let dreamvm_mailbox::RecvResult::Consumed(msg) = received {
            let ReprView::Tuple(pair) = msg.view() else {
                unreachable!("matched a 2-tuple")
            };
            return Some(pair[1].clone());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

fn pop_message(sched: &mut Scheduler, pid: &DreamPid) -> Option<DreamTerm> {
    sched
        .test_with_resident_mut_preserving_membership(pid, |process| {
            match process.inbox.try_receive(|_| true) {
                dreamvm_mailbox::RecvResult::Consumed(message) => Some(message),
                _ => None,
            }
        })
        .flatten()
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
// Tests.
// ===========================================================================

#[test]
fn started_runs_before_first_mailbox_and_its_effects_keep_fifo_order() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("started_effects"),
        StartedEffects { deliveries: -1 },
        rt.handle(),
    )
    .expect("spawn started-effect probe");

    // Queue a call immediately, while the drive task may not have run yet.
    // It must never observe the pre-start sentinel. The exact nonnegative
    // value depends on how far the scheduler has applied the queued effects.
    let caller = spawn_caller(&mut sched);
    let first_ref = ErlRef::new(atom(NODE), 0, &[9_000, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &caller,
        &first_ref,
        DreamTerm::tuple(vec![atom_term("ping")]),
    );
    let first_reply = poll_reply(&mut sched, &caller, &first_ref, 400).expect("typed reply");
    assert!(matches!(first_reply.as_int(), Some(0 | 1 | 12)));

    for _ in 0..60 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }

    let mref = ErlRef::new(atom(NODE), 0, &[9_001, 0, 0]).expect("ref");
    send_gen_call(
        &mut sched,
        &pid,
        &caller,
        &mref,
        DreamTerm::tuple(vec![atom_term("ping")]),
    );
    let reply = poll_reply(&mut sched, &caller, &mref, 400).expect("typed reply");
    assert_eq!(reply.as_int(), Some(12));
}

#[test]
fn termination_effects_finish_before_down_is_published() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let observer = spawn_caller(&mut sched);
    let published_timer = Arc::new(Mutex::new(None));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("termination_effects"),
        TerminationEffects {
            observer: observer.clone(),
            timer: None,
            published_timer: Arc::clone(&published_timer),
        },
        rt.handle(),
    )
    .expect("spawn termination-effect probe");

    let mut ready = false;
    for _ in 0..400 {
        let _ = sched.run_one();
        if pop_message(&mut sched, &observer).is_some_and(|message| message.as_int() == Some(1)) {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(ready, "started callback publishes its readiness effect");
    let timer = published_timer
        .lock()
        .expect("timer probe lock")
        .clone()
        .expect("started callback publishes its timer ref");

    let monitor = ErlRef::new(atom(NODE), 0, &[91_000, 0, 0]).expect("monitor ref");
    let monitor_identity = common::local_ref(&sched, monitor.clone());
    assert!(
        sched
            .test_with_resident_ops(|residents| {
                residents.monitor(&observer, &pid, monitor_identity)
            })
            .is_some(),
        "observer installs a live monitor"
    );

    sched.terminate_process(&pid, ExitReason::Normal);
    assert!(
        matches!(
            sched.test_with_resident(&pid, |process| process.status.clone()),
            Some(ProcessStatus::Exiting(_))
        ),
        "orderly exit retains an Exiting process until terminate completes"
    );
    assert!(
        pop_message(&mut sched, &observer).is_none(),
        "DOWN is not published when the terminal callback is merely scheduled"
    );

    let mut observed = Vec::new();
    for _ in 0..400 {
        let _ = sched.run_one();
        while let Some(message) = pop_message(&mut sched, &observer) {
            observed.push(message);
        }
        if !sched.test_contains_resident(&pid) && observed.len() >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(
        observed.len(),
        2,
        "cleanup send and monitor DOWN should be the only observer messages: {observed:?}"
    );
    assert_eq!(observed[0].as_int(), Some(7), "cleanup send precedes DOWN");
    assert!(
        matches!(observed[1].view(), ReprView::Tuple(fields)
            if fields.len() == 5
                && fields[0].as_atom().is_some_and(|atom| atom.atom().as_str() == "DOWN")
                && matches!(fields[1].view(), ReprView::Ref(reference) if reference.to_erly() == monitor)),
        "the monitor notification follows the cleanup message: {observed:?}"
    );
    assert!(
        sched
            .test_with_resident_ops(|residents| residents.access_native_timer(&timer, false))
            .is_none(),
        "termination cancellation is applied before DOWN becomes observable"
    );
}

#[test]
fn kill_and_termination_panics_bypass_the_orderly_completion_fence() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let killed = spawn_typed_gen_server(
        &mut sched,
        atom("killed_service"),
        TrappingTypedService,
        rt.handle(),
    )
    .expect("spawn killed service");
    sched.terminate_process(&killed, ExitReason::Kill);
    assert!(
        !sched.test_contains_resident(&killed),
        "untrappable kill removes the process synchronously without waiting for terminate"
    );

    let panicking = spawn_typed_gen_server(
        &mut sched,
        atom("panicking_terminate"),
        TerminationPanic,
        rt.handle(),
    )
    .expect("spawn panicking service");
    sched.terminate_process(&panicking, ExitReason::Normal);
    for _ in 0..400 {
        let _ = sched.run_one();
        if !sched.test_contains_resident(&panicking) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        !sched.test_contains_resident(&panicking),
        "a terminate panic takes the immediate contained-panic teardown path"
    );
}

#[test]
fn typed_gen_server_propagates_link_exits_by_default_and_can_opt_in_to_trapping() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let default_pid = spawn_typed_gen_server(
        &mut sched,
        atom("default_typed_exit"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn default-policy typed server");
    let default_peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&default_pid, &default_peer)),
        "default-policy typed server and peer must link"
    );
    sched.terminate_process(
        &default_peer,
        ExitReason::Abnormal(atom_term("peer_failed")),
    );

    // Signal delivery marks a hosted server Exiting synchronously, but its
    // Tokio-owned terminate callback queues the final removal. Yield between
    // scheduler slots so this wait covers both halves of that lifecycle.
    let deadline = Instant::now() + Duration::from_secs(1);
    while sched.test_contains_resident(&default_pid) {
        assert!(
            Instant::now() < deadline,
            "typed gen_servers must use OTP's non-trapping default; status: {:?}",
            sched.test_with_resident(&default_pid, |process| process.status.clone())
        );
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(1));
    }

    let trapping_pid = spawn_typed_gen_server(
        &mut sched,
        atom("trapping_typed_exit"),
        TrappingTypedService,
        rt.handle(),
    )
    .expect("spawn trapping typed server");
    let trapping_peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&trapping_pid, &trapping_peer)),
        "trapping typed server and peer must link"
    );
    sched.terminate_process(
        &trapping_peer,
        ExitReason::Abnormal(atom_term("peer_failed")),
    );

    let deadline = Instant::now() + Duration::from_secs(1);
    while sched
        .test_with_resident(&trapping_pid, |process| process.has_pending_signals())
        .expect("trapping process survives its linked exit")
    {
        assert!(
            Instant::now() < deadline,
            "trapping process did not handle its linked exit signal"
        );
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        sched.test_contains_resident(&trapping_pid),
        "an explicit trap_exit opt-in must keep the typed server alive"
    );
}

/// (b) A raw wire `$gen_call` carrying the exact `{add, A, B}` shape reaches the
/// typed service and gets a typed reply -- the Elixir-caller stand-in, decoded
/// through the codec at the boundary.
#[test]
fn raw_wire_gen_call_reaches_the_typed_service() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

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
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("deferred_calc"),
        DeferredCalc {
            release: Some(release_rx),
            started: None,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_deferred_reply_panic_exits_the_service_with_rust_panic() {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let observer = spawn_caller(&mut sched);
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("panicking_deferred"),
        DeferredLifecycle {
            pending: None,
            termination_observer: Some(observer.clone()),
        },
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred lifecycle service");
    let monitor = ErlRef::new(atom(NODE), 0, &[95_500, 0, 0]).expect("monitor ref");
    let monitor_identity = common::local_ref(&sched, monitor.clone());
    assert!(
        sched
            .test_with_resident_ops(|residents| {
                residents.monitor(&observer, &pid, monitor_identity)
            })
            .is_some(),
        "observer installs a live monitor before the deferred reply starts"
    );
    let caller = spawn_caller(&mut sched);
    let call_ref = ErlRef::new(atom(NODE), 0, &[95_501, 0, 0]).expect("call ref");
    send_gen_call(
        &mut sched,
        &pid,
        &caller,
        &call_ref,
        DreamTerm::tuple(vec![atom_term("panic_deferred")]),
    );

    let mut observed = Vec::new();
    for _ in 0..800 {
        let _ = sched.run_one();
        while let Some(message) = pop_message(&mut sched, &observer) {
            observed.push(message);
        }
        if !sched.test_contains_resident(&pid) && observed.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    assert_eq!(
        observed.len(),
        2,
        "terminate cleanup and monitor DOWN are the only observer messages: {observed:?}"
    );
    assert_eq!(
        observed[0].as_int(),
        Some(88),
        "the live host terminal callback runs once and its cleanup precedes DOWN"
    );
    let ReprView::Tuple(fields) = observed[1].view() else {
        panic!("the second observer message is DOWN: {observed:?}")
    };
    assert_eq!(fields.len(), 5);
    assert!(matches!(fields[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "DOWN"));
    assert!(matches!(fields[1].view(), ReprView::Ref(reference) if reference.to_erly() == monitor));
    assert!(matches!(fields[3].view(), ReprView::Pid(found) if found == &pid));
    let ReprView::Tuple(reason) = fields[4].view() else {
        panic!("deferred reply panic retains a structured reason: {observed:?}")
    };
    assert_eq!(reason.len(), 2);
    assert!(
        matches!(reason[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "rust_panic")
    );
    assert!(
        matches!(reason[1].view(), ReprView::Binary(message) if message == b"deferred reply failed")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_typed_service_cancels_its_pending_deferred_reply() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("stopped_deferred"),
        DeferredLifecycle {
            pending: Some(PendingProbe {
                started: started_tx,
                dropped: dropped_tx,
            }),
            termination_observer: None,
        },
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred lifecycle service");
    let vm = SchedulerRuntime::spawn_with_handle(sched, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let service = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned service PID belongs to this VM");

    let mut pending = Box::pin(service.call(PendingDeferred, Duration::from_secs(5)));
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("deferred future starts");

    let stop_result: Result<i64, CallError> =
        service.call(StopDeferred, Duration::from_secs(5)).await;
    let pending_result: Result<i64, CallError> = pending.await;
    for result in [stop_result, pending_result] {
        let Err(CallError::ServerDown(reason)) = result else {
            panic!("service stop must close every monitored call, got {result:?}");
        };
        assert_eq!(
            reason.decode::<Atom>().expect("atom reason").as_str(),
            "stop_requested"
        );
    }
    dropped_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("service stop drops its deferred future");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_shutdown_cancels_pending_deferred_reply_on_borrowed_runtime() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("shutdown_deferred"),
        DeferredLifecycle {
            pending: Some(PendingProbe {
                started: started_tx,
                dropped: dropped_tx,
            }),
            termination_observer: None,
        },
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred lifecycle service");
    let vm = SchedulerRuntime::spawn_with_handle(sched, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let service = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned service PID belongs to this VM");

    let mut pending = Box::pin(service.call(PendingDeferred, Duration::from_secs(5)));
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("deferred future starts");

    let outcome = tokio::task::spawn_blocking(move || vm.shutdown())
        .await
        .expect("shutdown worker completes");
    assert_eq!(outcome, ShutdownOutcome::Drained);
    dropped_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("VM shutdown drops the deferred future on a borrowed runtime");
    assert!(matches!(
        pending.await,
        Err(CallError::VmStopped | CallError::ServerDown(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_typed_caller_reclaims_alias_and_drops_late_reply() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("cancelled_deferred"),
        DeferredCalc {
            release: Some(release_rx),
            started: Some(started_tx),
        },
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred calculator");
    let vm = SchedulerRuntime::spawn_with_handle(sched, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let service = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned service PID belongs to this VM");

    let mut call = Box::pin(service.call(DeferredAdd { value: 41 }, Duration::from_secs(5)));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("deferred call reaches service");
    drop(call);
    assert!(vm.quiesce(), "caller cancellation reaches scheduler");

    release_tx.send(()).expect("complete deferred reply");
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(vm.quiesce(), "late reply reaches scheduler");
    assert_eq!(
        service
            .call(Ping, Duration::from_secs(2))
            .await
            .expect("service remains responsive"),
        7
    );
}

/// A foreign call override can answer through the original reply capability.
#[test]
fn foreign_call_override_replies_without_crashing() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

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

    let foreign_reply = poll_reply(&mut sched, &bad_caller, &bad_mref, 400)
        .expect("the foreign-call override answers promptly");
    assert_eq!(
        foreign_reply.as_atom().map(|atom| atom.atom().as_str()),
        Some("unsupported_call")
    );

    // The service survived and the foreign-call mutation is retained.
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
        "the foreign-call override must have seen exactly one request"
    );

    drop(rt);
}

#[test]
fn foreign_casts_and_info_messages_preserve_updated_state() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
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
        "channel-specific foreign callbacks must retain their state changes"
    );

    drop(rt);
}

#[test]
fn default_foreign_call_stops_with_the_exact_bad_call_request() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let terminated = Arc::new(Mutex::new(None));
    spawn_typed_gen_server(
        &mut sched,
        atom("default_foreign_policy"),
        DefaultForeignPolicy {
            terminated: Arc::clone(&terminated),
        },
        rt.handle(),
    )
    .expect("spawn default-policy service");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let result = vm.node().call_blocking(
        atom("default_foreign_policy"),
        UnknownCall { value: 41 },
        Duration::from_secs(2),
    );
    let Err(CallError::ServerDown(reason)) = result else {
        panic!("unknown typed call must stop promptly, got {result:?}");
    };
    let (tag, request): (Atom, UnknownCall) = reason.decode().expect("{bad_call, Request} reason");
    assert_eq!(tag.as_str(), "bad_call");
    assert_eq!(
        request.value, 41,
        "the undecodable request is preserved exactly"
    );
    let terminated_reason = terminated
        .lock()
        .expect("termination probe lock")
        .clone()
        .expect("terminate receives the reason before the process exits");
    assert_eq!(terminated_reason, reason);

    drop(vm);
    drop(rt);
}

#[test]
fn owned_binary_keeps_one_arc_backing_across_the_typed_call_path() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_typed_gen_server(
        &mut sched,
        atom("echo_owned"),
        EchoOwnedService,
        rt.handle(),
    )
    .expect("spawn owned-term echo");
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    let request = OwnedTerm::from_raw(&DreamTerm::binary(vec![0x5a; 256 * 1024]));
    let request_bytes = request
        .borrow()
        .raw()
        .as_binary()
        .expect("request is a binary");
    let request_ptr = request_bytes.as_ptr();
    let reply: OwnedTerm = vm
        .node()
        .call_blocking(
            atom("echo_owned"),
            EchoOwned(request),
            Duration::from_secs(2),
        )
        .expect("owned echo reply");
    let reply_bytes = reply.borrow().raw().as_binary().expect("reply is a binary");

    assert_eq!(
        reply_bytes.as_ptr(),
        request_ptr,
        "the shared Arc<[u8]> backing must not be reallocated"
    );
    assert_eq!(reply_bytes.len(), 256 * 1024);

    drop(vm);
    drop(rt);
}

#[test]
fn beam_constructor_failures_leave_the_name_available_for_retry() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let name = atom("calc");
    let name_index = AtomIndex::pack(name.clone(), 0, 0);

    let failed = spawn_registered_typed_gen_server::<Calc, Vec<i64>, Atom, _>(
        &mut sched,
        name.clone(),
        OffHeapTerm::detach(&DreamTerm::nil()),
        rt.handle(),
        |_| Err(atom("bad_init")),
    );
    assert!(failed.is_err());
    assert!(sched.process_services().whereis_name(&name_index).is_none());

    let panicked = spawn_registered_typed_gen_server::<Calc, Vec<i64>, Atom, _>(
        &mut sched,
        name.clone(),
        OffHeapTerm::detach(&DreamTerm::nil()),
        rt.handle(),
        |_| -> Result<Calc, Atom> { panic!("constructor exploded") },
    );
    assert!(panicked.is_err());
    assert!(sched.process_services().whereis_name(&name_index).is_none());

    spawn_typed_gen_server(&mut sched, name, Calc { foreign_count: 0 }, rt.handle())
        .expect("the same name can be used after both failed starts");

    drop(rt);
}

/// (a) A native `Node::call` speaks the SAME `Add` type the service is written
/// against -- one protocol definition, caller-side and server-side, end to end.
#[test]
fn native_node_call_speaks_the_same_protocol() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_typed_gen_server(
        &mut sched,
        atom("calc"),
        Calc { foreign_count: 0 },
        rt.handle(),
    )
    .expect("spawn calc");

    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");

    // The off-VM caller builds `Add` (the same type `Calc::Call` decodes) and
    // gets back the typed `(i64, i64)` reply.
    let (sum, foreign): (i64, i64) = vm
        .node()
        .call_blocking(
            atom("calc"),
            Add { a: 20, b: 22 },
            std::time::Duration::from_secs(2),
        )
        .expect("native call over the typed service");
    assert_eq!(
        sum, 42,
        "the native caller and the service share one Add type"
    );
    assert_eq!(foreign, 0);

    // A second call on the same running VM.
    let (again, _): (i64, i64) = vm
        .node()
        .call_blocking(
            atom("calc"),
            Add { a: 100, b: 1 },
            std::time::Duration::from_secs(2),
        )
        .expect("second native call");
    assert_eq!(again, 101);

    let foreign_count: i64 = vm
        .node()
        .call_blocking(
            atom("calc"),
            GetForeignCount,
            std::time::Duration::from_secs(2),
        )
        .expect("a second request type with a distinct reply");
    assert_eq!(foreign_count, 0);

    drop(vm);
    drop(rt);
}

/// A `sys:get_state`-shaped round trip against a native typed gen_server
/// returns `{ok, State}` where State is the `Inspect`-rendered map -- rendered
/// WHERE the state lives (synchronously in the drive task's handle_sys), with
/// the `#[inspect(redact)]` field replaced by `'$redacted'`. This is the
/// transport `dreamvm_native:get_state/1` rides.
#[test]
fn sys_get_state_returns_the_inspect_rendered_state() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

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
    let bifs = get_state_bif_table();
    assert!(
        dreamvm_bif_erlang::process::ProcessBifTable::new()
            .lookup("dreamvm_native", "get_state", 1)
            .is_some()
    );
    let mut sched = common::scheduler_on_node(AtomTable::default(), bifs, Some(NODE));
    load_get_state_probe(&mut sched);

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

    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: dreamvm_nif::OwnedTerm = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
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
fn dreamvm_native_get_state_keeps_non_inspectable_host_state_opaque() {
    let rt = runtime();
    let bifs = get_state_bif_table();
    let mut sched = common::scheduler_on_node(AtomTable::default(), bifs, Some(NODE));
    load_get_state_probe(&mut sched);

    let pid = spawn_typed_gen_server(
        &mut sched,
        atom("opaque_state"),
        EchoOwnedService,
        rt.handle(),
    )
    .expect("spawn non-inspectable service");

    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("spawned process PID belongs to this VM");
    let state: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
        .expect("opaque get_state succeeds");
    assert_eq!(
        state.as_str(),
        "$opaque",
        "a typed host opts into state rendering explicitly"
    );
}

#[test]
fn dreamvm_native_get_state_softens_timeout_to_busy() {
    let rt = runtime();
    let bifs = get_state_bif_table();
    let mut sched = common::scheduler_on_node(AtomTable::default(), bifs, Some(NODE));
    load_get_state_probe(&mut sched);
    let silent = sched.test_admit_resident(SpawnOpts::default());
    let vm = SchedulerRuntime::spawn_with_handle(sched, rt.handle().clone())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(silent.to_erly())
        .expect("spawned process PID belongs to this VM");

    let result: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "busy",
            &[process],
            Duration::from_secs(2),
        )
        .expect("timeout is a value, not an exception");
    assert_eq!(result.as_str(), "$busy");
}

#[test]
fn dreamvm_native_get_state_returns_undefined_for_a_dead_process() {
    let rt = runtime();
    let bifs = get_state_bif_table();
    let mut sched = common::scheduler_on_node(AtomTable::default(), bifs, Some(NODE));
    load_get_state_probe(&mut sched);
    let dead = sched.test_admit_resident(SpawnOpts::default());
    let boot_dead = dead.clone();
    let vm = SchedulerRuntime::spawn_with_handle_and_service(
        sched,
        rt.handle().clone(),
        move |scheduler, _runtime| {
            scheduler.terminate_process(&boot_dead, dreamvm_process::ExitReason::Normal);
            Ok::<_, std::convert::Infallible>(common::NoopRuntimeService)
        },
    )
    .expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(dead.to_erly())
        .expect("spawned process PID belongs to this VM");

    let result: Atom = vm
        .node()
        .eval_blocking(
            "native_get_state_probe",
            "get_state",
            &[process],
            Duration::from_secs(2),
        )
        .expect("a dead process is a soft result");
    assert_eq!(result.as_str(), "undefined");
}
