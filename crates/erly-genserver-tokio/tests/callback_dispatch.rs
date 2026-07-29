//! Unit tests for `AsyncGenServer` callback dispatch.
//!
//! Tests verify callback routing without a live Node: the drive loop is wired
//! manually via a `Node::new` with a minimal config so `spawn_local_named` and
//! `send` work, but no outbound TCP connections are made.

use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock};

use erly_etf::Term;
use erly_genserver_tokio::{
    AsyncGenServer, CallReply, CastReply, GenServerError, InfoReply, SysReply,
};
use erly_node_tokio::{
    GenCallEnvelope, GenCallTag, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
    MonitorTarget, Node, NodeConfig, NodeError, NodeMode, SendTarget, SystemMessage,
    decode_gen_call,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("testgs@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn test_pid(node: &Node) -> Pid {
    // Build a synthetic pid for the caller side of gen_call envelopes.
    // The node atom must match the node name for reply routing; but for
    // these tests we only verify callback routing, not actual wire replies.
    let node_atom = Atom::from_utf8(node.name().as_str().as_bytes()).expect("valid atom");
    Pid::new(node_atom, 999, 0, 1)
}

fn test_ref() -> Ref {
    Ref::new(Atom::known("testgs@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
}

fn gen_call_term(request: Term, from_pid: Pid, tag_ref: Ref) -> Term {
    // {'$gen_call', {FromPid, Ref}, Request}
    Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref)]),
        request,
    ])
}

fn gen_cast_term(msg: Term) -> Term {
    Term::Tuple(vec![Term::Atom(Atom::known("$gen_cast")), msg])
}

fn gen_call_envelope(node: &Node, request: Term) -> GenCallEnvelope {
    let caller_pid = test_pid(node);
    let tag_ref = test_ref();
    let raw = gen_call_term(request, caller_pid, tag_ref);
    GenCallEnvelope::try_from_term(&raw).expect("valid gen_call")
}

// ---------------------------------------------------------------------------
// EchoServer: replies to calls, counts casts.
// ---------------------------------------------------------------------------

struct EchoServer;

struct EchoState {
    cast_count: u32,
}

impl AsyncGenServer for EchoServer {
    type State = EchoState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(EchoState { cast_count: 0 })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(mut state: Self::State, _msg: Term) -> CastReply<Self::State> {
        state.cast_count += 1;
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// ProbeServer: records which callback fired so routing tests can assert on
// the actual dispatched callback rather than relying on indirect signals
// (e.g. "the server is still registered").
//
// The probe is a thread_local `Arc<Mutex<Vec<CallbackKind>>>` set by the test
// before `spawn_genserver` is called; the server snapshots it into state on
// `init`, then each callback pushes its kind on entry. Tests sleep briefly
// for the tokio task to process, then lock the probe and assert on its
// contents.
//
// Same pattern as `TerminateCapturingServer` below (thread_local sink set
// pre-spawn, snapshotted on init).
// ---------------------------------------------------------------------------

/// Which callback fired. Used by `ProbeServer` to record dispatch decisions
/// for the routing tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallbackKind {
    Call,
    Cast,
    Info,
    Sys,
}

type ProbeSink = std::sync::Arc<std::sync::Mutex<Vec<CallbackKind>>>;

thread_local! {
    static PROBE_SINK: std::cell::RefCell<Option<ProbeSink>>
        = const { std::cell::RefCell::new(None) };
}

fn new_probe_sink() -> ProbeSink {
    std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))
}

fn set_probe_sink(sink: ProbeSink) {
    PROBE_SINK.with(|slot| *slot.borrow_mut() = Some(sink));
}

struct ProbeServer;

struct ProbeState {
    sink: ProbeSink,
}

impl AsyncGenServer for ProbeServer {
    type State = ProbeState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        PROBE_SINK.with(|slot| {
            let sink = slot
                .borrow()
                .clone()
                .expect("probe sink must be set before init");
            Ok(ProbeState { sink })
        })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        state.sink.lock().unwrap().push(CallbackKind::Call);
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        state.sink.lock().unwrap().push(CallbackKind::Cast);
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        state.sink.lock().unwrap().push(CallbackKind::Info);
        InfoReply::Continue { state }
    }

    async fn handle_sys(state: Self::State, _message: SystemMessage) -> SysReply<Self::State> {
        state.sink.lock().unwrap().push(CallbackKind::Sys);
        SysReply::Ignore { state }
    }
}

// ---------------------------------------------------------------------------
// InfoRecordingServer: records exact handle_info terms on an async channel.
// ---------------------------------------------------------------------------

type InfoSender = tokio::sync::mpsc::UnboundedSender<Term>;

thread_local! {
    static INFO_SENDER: std::cell::RefCell<Option<InfoSender>>
        = const { std::cell::RefCell::new(None) };
}

struct InfoRecordingServer;

struct InfoRecordingState {
    tx: InfoSender,
}

impl AsyncGenServer for InfoRecordingServer {
    type State = InfoRecordingState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        INFO_SENDER.with(|slot| {
            let tx = slot
                .borrow()
                .clone()
                .expect("info sender must be set before init");
            Ok(InfoRecordingState { tx })
        })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        state.tx.send(msg).expect("test receiver should stay open");
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// StopServer: stops on the atom 'stop' and records the terminate reason.
//
// `STOP_TERMINATE_REASON` is written from `terminate(reason, _)`; the
// `stop_server_*` test reads it back to assert the drive loop ran the
// `Stop` arm through to `G::terminate`, rather than only checking "no
// panic occurred." The stop signal arrives as a plain `MailboxEvent::Message`
// from `node.send(LocalPid, Term::Atom('stop'))` and routes to handle_info;
// the raw `'$gen_call'` envelope shape would not exercise the call dispatch
// here because `node.send` on a local pid delivers `MailboxEvent::Message`
// rather than the structured `MailboxEvent::GenCall` produced by the peer-
// side wire decoder. Stopping from handle_info exercises the drive loop's
// `Stop` arm without depending on local gen_call decoding semantics.
// ---------------------------------------------------------------------------

fn stop_terminate_reason() -> &'static Mutex<Option<Term>> {
    static SLOT: OnceLock<Mutex<Option<Term>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

struct StopServer;

impl AsyncGenServer for StopServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        } else {
            InfoReply::Continue { state }
        }
    }

    async fn terminate(reason: Term, _state: Self::State) {
        *stop_terminate_reason().lock().unwrap() = Some(reason);
    }
}

// ---------------------------------------------------------------------------
// CastStopServer: stops from handle_cast and records terminate.
// ---------------------------------------------------------------------------

type TerminateSink = std::sync::Arc<std::sync::Mutex<Option<Term>>>;

thread_local! {
    static CAST_STOP_SINK: std::cell::RefCell<Option<TerminateSink>>
        = const { std::cell::RefCell::new(None) };
}

struct CastStopServer;

struct CastStopState {
    sink: TerminateSink,
}

impl AsyncGenServer for CastStopServer {
    type State = CastStopState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        CAST_STOP_SINK.with(|slot| {
            let sink = slot
                .borrow()
                .clone()
                .expect("cast stop sink must be set before init");
            Ok(CastStopState { sink })
        })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Stop {
            reason: term_atom("cast_stop"),
            state,
        }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    async fn terminate(reason: Term, state: Self::State) {
        *state.sink.lock().unwrap() = Some(reason);
    }
}

// ---------------------------------------------------------------------------
// CallVariantServer: exercises Defer, Stop, and StopNoReply from handle_call.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CallVariantMode {
    Defer,
    Stop,
    StopNoReply,
}

#[derive(Default)]
struct CallVariantRecord {
    calls: u32,
    terminate_reason: Option<Term>,
}

type CallVariantSink = std::sync::Arc<std::sync::Mutex<CallVariantRecord>>;

thread_local! {
    static CALL_VARIANT_CONFIG: std::cell::RefCell<Option<(CallVariantMode, CallVariantSink)>>
        = const { std::cell::RefCell::new(None) };
}

struct CallVariantServer;

struct CallVariantState {
    mode: CallVariantMode,
    sink: CallVariantSink,
}

impl AsyncGenServer for CallVariantServer {
    type State = CallVariantState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        CALL_VARIANT_CONFIG.with(|slot| {
            let (mode, sink) = slot
                .borrow()
                .clone()
                .expect("call variant config must be set before init");
            Ok(CallVariantState { mode, sink })
        })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        state.sink.lock().unwrap().calls += 1;
        match state.mode {
            CallVariantMode::Defer => CallReply::Defer { envelope, state },
            CallVariantMode::Stop => CallReply::Stop {
                reply_term: term_atom("call_stop_reply"),
                reason: term_atom("call_stop"),
                state,
            },
            CallVariantMode::StopNoReply => CallReply::StopNoReply {
                reason: term_atom("call_stop_no_reply"),
                state,
            },
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            InfoReply::Stop {
                reason: term_atom("normal"),
                state,
            }
        } else {
            InfoReply::Continue { state }
        }
    }

    async fn terminate(reason: Term, state: Self::State) {
        state.sink.lock().unwrap().terminate_reason = Some(reason);
    }
}

// ---------------------------------------------------------------------------
// IdleProbeServer: never stops on its own. Records the terminate reason so
// tests can assert the drive loop's mailbox-closed (`Err(Closed)`) arm
// at `src/drive.rs` ran `G::terminate(normal, _)` after the substrate
// dropped the mailbox slot.
// ---------------------------------------------------------------------------

fn idle_terminate_reason() -> &'static Mutex<Option<Term>> {
    static SLOT: OnceLock<Mutex<Option<Term>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

struct IdleProbeServer;

impl AsyncGenServer for IdleProbeServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    async fn terminate(reason: Term, _state: Self::State) {
        *idle_terminate_reason().lock().unwrap() = Some(reason);
    }
}

// ---------------------------------------------------------------------------
// FailInitServer: init always fails.
// ---------------------------------------------------------------------------

struct FailInitServer;

impl AsyncGenServer for FailInitServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Err(Term::Atom(Atom::known("init_failed")))
    }

    async fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: Term::Atom(Atom::known("ok")),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// SysEchoServer: overrides handle_sys to reply with the atom 'sys_ok'.
// Uses default handle_sys for the ignore case.
// ---------------------------------------------------------------------------

struct SysEchoServer;

struct SysEchoState {
    sys_call_count: u32,
}

impl AsyncGenServer for SysEchoServer {
    type State = SysEchoState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(SysEchoState { sys_call_count: 0 })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    async fn handle_sys(mut state: Self::State, _message: SystemMessage) -> SysReply<Self::State> {
        state.sys_call_count += 1;
        SysReply::Reply {
            reply_term: term_atom("sys_ok"),
            state,
        }
    }
}

// SysIgnoreServer: uses the default handle_sys (ignore).
struct SysIgnoreServer;

impl AsyncGenServer for SysIgnoreServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    async fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: term_atom("ok"),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
    // handle_sys: default (ignore)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn spawn_genserver_registers_pid_under_name() {
    let node = test_node();
    let name = Atom::known("echo_server");

    let pid = erly_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
        .await
        .expect("spawn succeeds");

    // The pid should be registered under the name.
    let registered = node.whereis(&name).await;
    assert_eq!(registered, Some(pid));
}

#[tokio::test]
async fn spawn_genserver_init_failure_returns_error() {
    let node = test_node();
    let name = Atom::known("fail_server");

    let result =
        erly_genserver_tokio::spawn_genserver::<FailInitServer>(&node, name.clone(), Term::Nil)
            .await;

    assert!(
        matches!(result, Err(GenServerError::InitFailed { .. })),
        "expected InitFailed, got {:?}",
        result
    );
    // Name should not be registered after failed init (terminate_local freed it).
    assert_eq!(node.whereis(&name).await, None);
}

#[tokio::test]
async fn spawn_genserver_duplicate_name_returns_error() {
    let node = test_node();
    let name = Atom::known("dup_server");

    // First spawn succeeds.
    erly_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
        .await
        .expect("first spawn succeeds");

    // Second spawn with same name fails with a substrate error (name taken).
    let result: Result<_, GenServerError<NodeError>> =
        erly_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil).await;

    assert!(
        matches!(result, Err(GenServerError::Substrate(_))),
        "expected Substrate error on duplicate name, got {:?}",
        result
    );
}

/// Inject a structured `MailboxEvent::GenCall` directly into the server's
/// mailbox (the same shape the wire decoder produces in
/// `conn.rs::route_pid_message`) and assert `handle_call` fires.
///
/// `Node::send` for a local pid always enqueues `MailboxEvent::Message`; the
/// structured `MailboxEvent::GenCall` variant is only produced by the peer-
/// side wire decoder, so testing call-routing requires the injection seam
/// (see `Node::_test_inject_mailbox_event`). Without it, a `$gen_call`-shaped
/// term delivered via `Node::send` reaches `handle_info`, not `handle_call`
/// (see `local_gen_call_term_routes_to_handle_info` below for the by-design
/// behaviour).
#[tokio::test]
async fn drive_loop_routes_gen_call_to_handle_call() {
    let sink = new_probe_sink();
    set_probe_sink(sink.clone());

    let node = test_node();
    let name = Atom::known("echo_call");

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<ProbeServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Build the gen_call envelope the wire decoder would produce.
    let caller_pid = test_pid(&node);
    let tag_ref = test_ref();
    let request = Term::Atom(Atom::known("ping"));
    let raw = gen_call_term(request, caller_pid, tag_ref);
    let envelope = GenCallEnvelope::try_from_term(&raw).expect("valid gen_call");

    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::GenCall { envelope })
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let fired = sink.lock().unwrap().clone();
    assert_eq!(
        fired,
        vec![CallbackKind::Call],
        "structured MailboxEvent::GenCall must route to handle_call"
    );
}

/// Inject a `MailboxEvent::Message({'$gen_cast', _})` directly: substrate's
/// `From<MailboxEvent>` strips the `'$gen_cast'` wrapper and produces
/// `SubstrateEvent::Cast`, which `classify` routes to `handle_cast`. Unlike
/// `'$gen_call'`, the cast-strip happens at the substrate seam (not the wire
/// decoder), so `Node::send` of a `'$gen_cast'` term also works -- both paths
/// are tested for symmetry.
#[tokio::test]
async fn drive_loop_routes_gen_cast_to_handle_cast() {
    let sink = new_probe_sink();
    set_probe_sink(sink.clone());

    let node = test_node();
    let name = Atom::known("echo_cast");

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<ProbeServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // `'$gen_cast'` is stripped at the substrate bridge (not the wire decoder),
    // so injecting `Message({'$gen_cast', _})` exercises the same path
    // `Node::send` would. We use injection here for symmetry with the
    // gen_call test above.
    let cast_msg = gen_cast_term(Term::Atom(Atom::known("hello")));
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::Message(cast_msg))
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let fired = sink.lock().unwrap().clone();
    assert_eq!(
        fired,
        vec![CallbackKind::Cast],
        "Message({{'$gen_cast', _}}) must route to handle_cast"
    );
}

/// Deliver a plain (non-`$gen_call`, non-`$gen_cast`) term via `Node::send`.
/// `Node::send` on a local pid produces `MailboxEvent::Message(term)`, which
/// the substrate bridge passes through unchanged, and `classify` routes to
/// `handle_info`.
#[tokio::test]
async fn drive_loop_routes_plain_message_to_handle_info() {
    let sink = new_probe_sink();
    set_probe_sink(sink.clone());

    let node = test_node();
    let name = Atom::known("echo_info");

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<ProbeServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // `Node::send` is the correct entry point here: a plain term produces
    // `MailboxEvent::Message`, which is exactly the shape `handle_info`
    // expects after the substrate bridge passes it through.
    let plain = Term::Atom(Atom::known("hello_info"));
    node.send(SendTarget::LocalPid(server_pid.clone()), plain)
        .await
        .expect("send succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let fired = sink.lock().unwrap().clone();
    assert_eq!(
        fired,
        vec![CallbackKind::Info],
        "plain MailboxEvent::Message must route to handle_info"
    );
}

/// Pin the by-design contract: a `'$gen_call'`-shaped term delivered locally
/// via `Node::send` routes to `handle_info`, NOT `handle_call`.
///
/// The wire decoder in `conn.rs::route_pid_message` pre-decodes inbound
/// `'$gen_call'` envelopes into `MailboxEvent::GenCall { envelope }` for
/// subscribed pids; that pre-decode happens ONLY on the wire path. A local
/// `Node::send` enqueues `MailboxEvent::Message(term)`, the substrate bridge
/// passes it through, and `classify` sees a raw term -- not a typed call --
/// and routes to `Dispatch::Info` (see `erly_genserver_core::dispatch::
/// classify`'s `Message` arm: only `'$gen_cast'` is stripped at this layer,
/// `'$gen_call'` is not).
///
/// Pinning this is important because the previous tests injected a raw
/// `'$gen_call'` term via `Node::send` and asserted `whereis(name) == Some(pid)`,
/// which passes for any non-stopping callback outcome -- including the
/// actual route, which was `handle_info`.
#[tokio::test]
async fn local_gen_call_term_routes_to_handle_info() {
    let sink = new_probe_sink();
    set_probe_sink(sink.clone());

    let node = test_node();
    let name = Atom::known("local_gen_call_probe");

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<ProbeServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    let caller_pid = test_pid(&node);
    let tag_ref = test_ref();
    let request = Term::Atom(Atom::known("ping"));
    let msg = gen_call_term(request, caller_pid, tag_ref);

    // Local Node::send: enqueues MailboxEvent::Message, NOT MailboxEvent::GenCall.
    // The wire-decode pre-strip happens only on the peer-side connection path.
    node.send(SendTarget::LocalPid(server_pid.clone()), msg)
        .await
        .expect("send succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let fired = sink.lock().unwrap().clone();
    assert_eq!(
        fired,
        vec![CallbackKind::Info],
        "local Node::send of a '$gen_call' term routes to handle_info \
         (wire decoder runs only on the peer-side path)"
    );
}

#[tokio::test]
async fn drive_loop_routes_mailbox_exit_to_handle_info() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    INFO_SENDER.with(|slot| *slot.borrow_mut() = Some(tx));

    let node = test_node();
    let name = Atom::known("exit_info_server");
    let server_pid = erly_genserver_tokio::spawn_genserver::<InfoRecordingServer>(
        &node,
        name.clone(),
        Term::Nil,
    )
    .await
    .expect("spawn succeeds");

    let from = test_pid(&node);
    let reason = term_atom("shutdown");
    let delivered = node
        ._test_inject_mailbox_event(
            &server_pid,
            MailboxEvent::Exit {
                from: from.clone(),
                reason: reason.clone(),
            },
        )
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    let msg = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
        .await
        .expect("handle_info should receive EXIT")
        .expect("info channel should stay open");
    let expected = Term::Tuple(vec![term_atom("EXIT"), Term::Pid(from), reason]);
    assert_eq!(
        msg, expected,
        "MailboxEvent::Exit must dispatch as {{'EXIT', From, Reason}}"
    );
    assert_eq!(
        node.whereis(&name).await,
        Some(server_pid),
        "Exit routed through handle_info should not stop a continuing server"
    );
}

#[tokio::test]
async fn drive_loop_routes_monitor_down_to_handle_info() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    INFO_SENDER.with(|slot| *slot.borrow_mut() = Some(tx));

    let node = test_node();
    let name = Atom::known("monitor_info_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<InfoRecordingServer>(&node, name, Term::Nil)
            .await
            .expect("spawn succeeds");

    let target_options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (target_pid, _target_mailbox) = node.spawn_local(target_options).await;
    let monitor_ref = node
        .monitor(server_pid.clone(), MonitorTarget::Pid(target_pid.clone()))
        .await
        .expect("monitor succeeds");

    let reason = term_atom("crash");
    node.exit(target_pid.clone(), reason.clone())
        .await
        .expect("exit succeeds");

    let msg = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
        .await
        .expect("handle_info should receive DOWN")
        .expect("info channel should stay open");
    let expected = Term::Tuple(vec![
        term_atom("DOWN"),
        Term::Reference(monitor_ref),
        term_atom("process"),
        Term::Pid(target_pid),
        reason,
    ]);
    assert_eq!(
        msg, expected,
        "MailboxEvent::MonitorDown must dispatch as {{'DOWN', Ref, process, Object, Reason}}"
    );
}

#[tokio::test]
async fn stop_server_exits_on_stop_reply() {
    let node = test_node();
    let name = Atom::known("stop_server");

    // Clear the probe so prior tests can't leak into this one.
    *stop_terminate_reason().lock().unwrap() = None;

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<StopServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Send the `'stop'` atom as a plain info message. handle_info returns
    // `InfoReply::Stop`, which the drive loop's `Stop` arm routes through
    // `G::terminate` before the task returns.
    node.send(
        SendTarget::LocalPid(server_pid),
        Term::Atom(Atom::known("stop")),
    )
    .await
    .expect("send succeeds");

    // Give the spawned task time to run terminate and exit. The drive loop
    // is on a different tokio task than this test, so `yield_now` alone is
    // not enough -- the scheduler needs wallclock for the task to wake on
    // the mailbox send, dispatch the info, and return.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let recorded = stop_terminate_reason().lock().unwrap().clone();
    assert_eq!(
        recorded,
        Some(Term::Atom(Atom::known("normal"))),
        "terminate must run with the InfoReply::Stop reason before the drive loop exits"
    );

    // Name registration survives `Stop`: the drive loop does not call
    // unregister (deferred per scope-doc; consumers wanting auto-unregister
    // do it from `terminate`). This pins the documented behaviour so a
    // future deferral closure updates the test alongside the code.
    assert!(
        node.whereis(&name).await.is_some(),
        "name stays registered after Stop (scope-doc deferred item)"
    );
}

#[tokio::test]
async fn cast_stop_runs_terminate_through_drive_loop() {
    let sink: TerminateSink = std::sync::Arc::new(std::sync::Mutex::new(None));
    CAST_STOP_SINK.with(|slot| *slot.borrow_mut() = Some(sink.clone()));

    let node = test_node();
    let name = Atom::known("cast_stop_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<CastStopServer>(&node, name, Term::Nil)
            .await
            .expect("spawn succeeds");

    let cast_msg = gen_cast_term(term_atom("stop"));
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::Message(cast_msg))
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let recorded = sink.lock().unwrap().clone();
    assert_eq!(
        recorded,
        Some(term_atom("cast_stop")),
        "CastReply::Stop must terminate the async drive loop with its reason"
    );
}

#[tokio::test]
async fn call_defer_continues_drive_loop() {
    let sink: CallVariantSink =
        std::sync::Arc::new(std::sync::Mutex::new(CallVariantRecord::default()));
    CALL_VARIANT_CONFIG.with(|slot| {
        *slot.borrow_mut() = Some((CallVariantMode::Defer, sink.clone()));
    });

    let node = test_node();
    let name = Atom::known("call_defer_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<CallVariantServer>(&node, name, Term::Nil)
            .await
            .expect("spawn succeeds");

    let envelope = gen_call_envelope(&node, term_atom("defer"));
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::GenCall { envelope })
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    node.send(SendTarget::LocalPid(server_pid), term_atom("stop"))
        .await
        .expect("send stop succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let record = sink.lock().unwrap();
    assert_eq!(record.calls, 1, "handle_call must run once");
    assert_eq!(
        record.terminate_reason,
        Some(term_atom("normal")),
        "CallReply::Defer must continue the loop so a later stop is processed"
    );
}

#[tokio::test]
async fn call_stop_runs_terminate_through_drive_loop() {
    let sink: CallVariantSink =
        std::sync::Arc::new(std::sync::Mutex::new(CallVariantRecord::default()));
    CALL_VARIANT_CONFIG.with(|slot| {
        *slot.borrow_mut() = Some((CallVariantMode::Stop, sink.clone()));
    });

    let node = test_node();
    let name = Atom::known("call_stop_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<CallVariantServer>(&node, name, Term::Nil)
            .await
            .expect("spawn succeeds");

    let envelope = gen_call_envelope(&node, term_atom("stop"));
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::GenCall { envelope })
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let record = sink.lock().unwrap();
    assert_eq!(record.calls, 1, "handle_call must run once");
    assert_eq!(
        record.terminate_reason,
        Some(term_atom("call_stop")),
        "CallReply::Stop must terminate before the drive loop sends its reply"
    );
}

#[tokio::test]
async fn call_stop_no_reply_runs_terminate_through_drive_loop() {
    let sink: CallVariantSink =
        std::sync::Arc::new(std::sync::Mutex::new(CallVariantRecord::default()));
    CALL_VARIANT_CONFIG.with(|slot| {
        *slot.borrow_mut() = Some((CallVariantMode::StopNoReply, sink.clone()));
    });

    let node = test_node();
    let name = Atom::known("call_stop_no_reply_server");
    let server_pid =
        erly_genserver_tokio::spawn_genserver::<CallVariantServer>(&node, name, Term::Nil)
            .await
            .expect("spawn succeeds");

    let envelope = gen_call_envelope(&node, term_atom("stop_no_reply"));
    let delivered = node
        ._test_inject_mailbox_event(&server_pid, MailboxEvent::GenCall { envelope })
        .await;
    assert!(delivered, "pid must have a live mailbox subscription");

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let record = sink.lock().unwrap();
    assert_eq!(record.calls, 1, "handle_call must run once");
    assert_eq!(
        record.terminate_reason,
        Some(term_atom("call_stop_no_reply")),
        "CallReply::StopNoReply must terminate without sending a reply"
    );
}

#[tokio::test]
async fn mailbox_closed_terminates_with_normal() {
    // The drive loop's `Err(Closed)` arm at `src/drive.rs` runs
    // `G::terminate(atom('normal'), state)` and returns when the mailbox
    // channel closes underneath it -- the path is reached by having the
    // substrate drop the slot (here via `Node::terminate_local`, which
    // unsubscribes the mailbox and propagates the sender drop).
    let node = test_node();
    let name = Atom::known("idle_probe_server");

    *idle_terminate_reason().lock().unwrap() = None;

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<IdleProbeServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Close the mailbox by terminating the pid on the substrate. This
    // removes the MailboxSlot, dropping the sender; the drive loop's
    // `mailbox.recv().await` then returns `Err(Closed)`.
    node.terminate_local(&server_pid).await;

    // Wait for the drive task to wake, hit the Err arm, run terminate,
    // and return.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let recorded = idle_terminate_reason().lock().unwrap().clone();
    assert_eq!(
        recorded,
        Some(Term::Atom(Atom::known("normal"))),
        "mailbox-closed arm must call terminate(normal, state)"
    );
}

#[tokio::test]
async fn decode_gen_call_recognises_legacy_ref_shape() {
    let caller_pid = Pid::new(Atom::known("nonode@nohost"), 1, 0, 0);
    let tag_ref = test_ref();
    let request = Term::Atom(Atom::known("ping"));
    let term = gen_call_term(request.clone(), caller_pid.clone(), tag_ref);

    let envelope = decode_gen_call(&term).expect("decodes successfully");
    assert_eq!(envelope.from_pid, caller_pid);
    assert!(matches!(envelope.tag, GenCallTag::Mref(_)));
    assert_eq!(envelope.request, request);
}

// ---------------------------------------------------------------------------
// handle_sys parity tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handle_sys_default_ignores_sys_messages() {
    // SysIgnoreServer uses the default handle_sys (ignore).
    // A SysCall message delivered to the server should be silently dropped:
    // the server continues running (not stopped, not panicked).
    use erly_node_substrate::{GenCallTag, SubstrateEvent, SystemMessage};

    // Exercise the async dispatch path directly via classify + dispatch_async.
    // We build a SubstrateEvent::SysCall and verify it dispatches to
    // handle_sys (default: Ignore) and produces Outcome::Continue.
    let from_pid = Pid::new(Atom::known("caller@host"), 1, 0, 1);
    let tag_ref = Ref::new(Atom::known("caller@host"), 1, &[42, 0, 0]).expect("valid ref");
    let tag = GenCallTag::Mref(tag_ref);

    let sys_event = SubstrateEvent::SysCall {
        from_pid,
        tag,
        message: SystemMessage::GetState,
    };

    // classify routes SysCall to Dispatch::Sys -> handle_sys default -> SysReply::Ignore
    // -> Outcome::Continue (state unchanged).
    let outcome = erly_genserver_tokio::classify(sys_event);
    assert!(
        matches!(outcome, erly_genserver_tokio::Dispatch::Sys { .. }),
        "SysCall must classify as Dispatch::Sys"
    );

    // Verify the default handle_sys returns Ignore.
    let state = ();
    let sys_reply = SysIgnoreServer::handle_sys(state, SystemMessage::GetState).await;
    assert!(
        matches!(sys_reply, SysReply::Ignore { .. }),
        "default handle_sys must return SysReply::Ignore"
    );

    // Confirm the outcome_from_sys_reply mapper is consistent:
    // SysReply::Ignore maps to Outcome::Continue.
    let from_pid2 = Pid::new(Atom::known("caller@host"), 1, 0, 1);
    let tag_ref2 = Ref::new(Atom::known("caller@host"), 1, &[43, 0, 0]).expect("valid ref");
    let tag2 = GenCallTag::Mref(tag_ref2);
    let outcome2 = erly_genserver_tokio::outcome_from_sys_reply(
        SysReply::Ignore { state: () },
        from_pid2,
        tag2,
    );
    assert!(
        matches!(outcome2, erly_genserver_tokio::Outcome::Continue(())),
        "SysReply::Ignore must map to Outcome::Continue"
    );
}

#[tokio::test]
async fn handle_sys_override_returns_reply() {
    // SysEchoServer overrides handle_sys to reply with 'sys_ok'.
    use erly_node_substrate::SystemMessage;

    let state = SysEchoState { sys_call_count: 0 };
    let reply = SysEchoServer::handle_sys(state, SystemMessage::GetState).await;

    match reply {
        SysReply::Reply { reply_term, state } => {
            assert_eq!(reply_term, term_atom("sys_ok"), "reply_term must be sys_ok");
            assert_eq!(
                state.sys_call_count, 1,
                "sys_call_count must be incremented"
            );
        }
        SysReply::Ignore { .. } => panic!("expected SysReply::Reply from overridden handle_sys"),
    }
}

#[tokio::test]
async fn classify_routes_sys_call_to_dispatch_sys() {
    use erly_node_substrate::{GenCallTag, SubstrateEvent, SystemMessage};

    let from_pid = Pid::new(Atom::known("caller@host"), 2, 0, 1);
    let tag_ref = Ref::new(Atom::known("caller@host"), 2, &[10, 0, 0]).expect("valid ref");
    let tag = GenCallTag::Mref(tag_ref.clone());

    let sys_event = SubstrateEvent::SysCall {
        from_pid: from_pid.clone(),
        tag,
        message: SystemMessage::GetState,
    };

    match erly_genserver_tokio::classify(sys_event) {
        erly_genserver_tokio::Dispatch::Sys {
            from_pid: fp,
            message,
            ..
        } => {
            assert_eq!(fp, from_pid);
            assert!(matches!(message, SystemMessage::GetState));
        }
        other => panic!(
            "expected Dispatch::Sys, got {:?}",
            std::mem::discriminant(&other)
        ),
    }
}

#[tokio::test]
async fn classify_routes_gen_call_to_dispatch_call() {
    use erly_node_substrate::{GenCallEnvelope, SubstrateEvent};

    let from_pid = Pid::new(Atom::known("caller@host"), 3, 0, 1);
    let tag_ref = Ref::new(Atom::known("caller@host"), 3, &[20, 0, 0]).expect("valid ref");
    let raw = Term::Tuple(vec![
        term_atom("$gen_call"),
        Term::Tuple(vec![Term::Pid(from_pid.clone()), Term::Reference(tag_ref)]),
        term_atom("request"),
    ]);
    let envelope = GenCallEnvelope::try_from_term(&raw).expect("valid gen_call");

    let event = SubstrateEvent::GenCall {
        envelope: envelope.clone(),
    };

    match erly_genserver_tokio::classify(event) {
        erly_genserver_tokio::Dispatch::Call(env) => {
            assert_eq!(env.from_pid, from_pid);
            assert_eq!(env.request, term_atom("request"));
        }
        other => panic!(
            "expected Dispatch::Call, got {:?}",
            std::mem::discriminant(&other)
        ),
    }
}

#[tokio::test]
async fn drive_loop_survives_plain_message_to_sys_echo_server() {
    // Spawns a SysEchoServer and sends it a plain message (not a real SysCall).
    // Verifies the drive loop does not panic and the server stays alive.
    //
    // Sending a real SysCall through the mailbox requires internal node access;
    // the routing unit tests above (classify_routes_sys_call_to_dispatch_sys,
    // handle_sys_override_returns_reply) cover that path without a live node.
    // This test confirms the drive loop itself does not panic on SysEchoServer.
    let node = test_node();
    let name = Atom::known("sys_echo_server");

    let server_pid =
        erly_genserver_tokio::spawn_genserver::<SysEchoServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    let plain = term_atom("hello");
    node.send(SendTarget::LocalPid(server_pid.clone()), plain)
        .await
        .expect("send succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(node.whereis(&name).await, Some(server_pid));
}

// ---------------------------------------------------------------------------
// Killed-mailbox interception test
// ---------------------------------------------------------------------------

/// A gen_server that writes the `terminate` reason to a shared sink so the
/// test can assert what reason actually reached `terminate`.
struct TerminateCapturingServer;

struct TerminateCapturingState {
    sink: std::sync::Arc<tokio::sync::Mutex<Option<Term>>>,
}

impl AsyncGenServer for TerminateCapturingServer {
    type State = TerminateCapturingState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        // The sink Arc is passed via a thread-local set by the test before
        // `spawn_genserver` is called (AsyncGenServer::init is a free function
        // with no captured state).
        TERMINATE_SINK.with(|slot| {
            let sink = slot.borrow().clone().expect("sink must be set before init");
            Ok(TerminateCapturingState { sink })
        })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    async fn terminate(reason: Term, state: Self::State) {
        *state.sink.lock().await = Some(reason);
    }
}

thread_local! {
    static TERMINATE_SINK: std::cell::RefCell<Option<std::sync::Arc<tokio::sync::Mutex<Option<Term>>>>>
        = const { std::cell::RefCell::new(None) };
}

/// A killed mailbox forwards the real exit reason to `terminate`, not a
/// synthesised `normal`. This is the tokio counterpart of the blocking
/// sibling's `killed_mailbox_forwards_real_reason_to_terminate` test.
///
/// OTP's gen_server passes the EXIT reason verbatim to `terminate`
/// (gen_server.erl:2377-2379). The drive loop intercepts `MailboxEvent::Killed`
/// before `SubstrateEvent::from` conversion (which would map it to `Exit` and
/// misroute it to `handle_info`).
///
/// Coverage: code review + this test confirm the interception path. The
/// blocking sibling's integration test covers the same path against the
/// blocking node; here we exercise it against the tokio node via
/// `Node::exit`, which delivers `MailboxEvent::Killed` to a non-trapping
/// process with the supplied reason.
#[tokio::test]
async fn killed_mailbox_forwards_real_reason_to_terminate() {
    let sink: std::sync::Arc<tokio::sync::Mutex<Option<Term>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));

    TERMINATE_SINK.with(|slot| {
        *slot.borrow_mut() = Some(sink.clone());
    });

    let node = test_node();
    let name = Atom::known("killing_server");

    let server_pid = erly_genserver_tokio::spawn_genserver::<TerminateCapturingServer>(
        &node,
        name.clone(),
        Term::Nil,
    )
    .await
    .expect("spawn succeeds");

    // Send a non-normal exit to the server pid. For a non-trapping process,
    // `Node::exit` delivers `MailboxEvent::Killed` with the supplied reason.
    let shutdown = Term::Atom(Atom::known("shutdown"));
    node.exit(server_pid.clone(), shutdown.clone())
        .await
        .expect("exit succeeds");

    // Give the tokio task time to process the Killed event and call terminate.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let captured = sink.lock().await.clone();
    assert_eq!(
        captured,
        Some(shutdown.clone()),
        "terminate must receive the real exit reason (shutdown), \
         not a synthesised normal; got {captured:?}"
    );
}
