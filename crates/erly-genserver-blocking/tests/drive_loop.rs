//! Drive-loop integration tests against a real `erly-node-blocking` Node.
//!
//! These tests exercise `run_drive_loop`'s post-dispatch handling on the real
//! wire: a peer connects over an in-process dist handshake, drives the hosted
//! gen_server, and the assertions read back what the drive loop actually sent
//! (or what reason reached `terminate`). No mock adapter -- the Node, the
//! mailbox, and the dist connection are the genuine implementations, so the
//! tests catch reply-shaping and exit-reason bugs that pure-callback unit
//! tests cannot see (`callback_dispatch.rs` covers the callbacks in isolation).

use std::time::Duration;

use erly_erldist::{DistEvent, DistMessage};
use erly_erldist_blocking::{
    ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole, connect_at,
};
use erly_etf::Term;
use erly_genserver_blocking::{
    ApplyResult, CallReply, CastReply, GenServer, GenServerError, InfoReply, SysReply, Timeout,
    handle_node_event, run_drive_loop, spawn_genserver,
};
use erly_node_blocking::{
    DistConnection, GlobalStrategy, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node,
    NodeConfig, NodeDownCause, NodeEvent, NodeMode, PeerDirection, SendTarget, SystemMessage,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

fn make_config(name: &str, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: node_name(name),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().unwrap(),
        creation: 3,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

/// Run a real in-process initiator handshake against `node` and return the
/// peer-side `DistConnection`. Polls the node until it accepts the peer.
fn connect_peer(
    node: &mut Node,
    peer_name: &str,
    node_name_str: &str,
    cookie: &str,
) -> DistConnection {
    let listen_addr = node.listen_addr();
    let peer_node = node_name(peer_name);
    let acceptor_node = node_name(node_name_str);
    let cookie_str = cookie.to_string();

    let thread = std::thread::spawn(move || {
        let identity = HandshakeIdentity::new(
            peer_node,
            3,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        connect_at(
            listen_addr,
            &identity,
            &acceptor_node,
            &cookie_str,
            &ConnectOptions::default(),
        )
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = node.poll(Duration::from_millis(10));
        if events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        {
            break;
        }
    }

    thread
        .join()
        .expect("initiator thread panicked")
        .expect("connect_at should succeed")
}

/// Drive both sides until `peer_conn` surfaces an inbound `DistMessage::Send`
/// whose payload is a 2-tuple `{Tag, Reply}`, returning the `Reply` element.
/// Polls the node so buffered replies flush onto the wire.
fn poll_for_reply(node: &mut Node, peer_conn: &mut DistConnection, max_ms: u64) -> Option<Term> {
    let deadline = std::time::Instant::now() + Duration::from_millis(max_ms);
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(events) = peer_conn.poll(Duration::from_millis(5)) {
            for ev in events {
                if let DistEvent::Message(msg) = ev
                    && let DistMessage::Send { message, .. }
                    | DistMessage::SendSender { message, .. } = *msg
                    && let Term::Tuple(els) = &message
                    && els.len() == 2
                {
                    return Some(els[1].clone());
                }
            }
        }
    }
    None
}

fn pid_for_peer(peer_name: &str, id: u32) -> Pid {
    Pid::new(Atom::known(peer_name), id, 0, 1)
}

fn ref_for_peer(peer_name: &str) -> Ref {
    Ref::new(Atom::known(peer_name), 3, &[7, 0, 0]).expect("valid ref")
}

/// A `{system, {FromPid, TagRef}, Request}` wire term targeting a hosted pid.
fn system_msg(from_pid: Pid, tag: Ref, request: Term) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("system")),
        Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag)]),
        request,
    ])
}

// ---------------------------------------------------------------------------
// Test servers
// ---------------------------------------------------------------------------

// Captures the reason passed to `terminate`. The drive loop calls the static
// `terminate`, so the sink is shared via a thread-local set at test start.
thread_local! {
    static TERMINATE_REASON: std::cell::RefCell<Option<Term>> = const { std::cell::RefCell::new(None) };
}

struct ReasonCapturingServer;

impl GenServer for ReasonCapturingServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    fn terminate(reason: Term, _state: Self::State) {
        TERMINATE_REASON.with(|slot| *slot.borrow_mut() = Some(reason));
    }
}

// ---------------------------------------------------------------------------
// F-0001: kill reason reaches terminate verbatim
// ---------------------------------------------------------------------------

/// A `KillSubscription`-dead-lettered mailbox forwards its configured exit
/// reason (`shutdown`) to `terminate`, not a synthesised `normal`. OTP's
/// gen_server passes the parent EXIT's actual reason verbatim
/// (gen_server.erl:2377-2379). Pre-fix the drive loop discarded the reason and
/// called `terminate(normal, _)`; this asserts the real reason arrives.
#[test]
fn killed_mailbox_forwards_real_reason_to_terminate() {
    TERMINATE_REASON.with(|slot| *slot.borrow_mut() = None);

    let mut node =
        Node::start_no_epmd(make_config("kill@127.0.0.1", "kill_cookie")).expect("start");

    let name = Atom::known("kill_server");
    let options = MailboxOptions {
        // max=1 means the slot is dead-lettered once len exceeds 1.
        policy: MailboxOverflowPolicy::KillSubscription {
            max: 1,
            reason: Term::Atom(Atom::known("shutdown")),
        },
        trap_exit: false,
    };

    let (pid, mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn");

    // Trip the kill: send 2 messages to the local name so the slot overflows.
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("m1")),
    )
    .expect("send 1");
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("m2")),
    )
    .expect("send 2");

    let mut mailbox = mailbox;
    run_drive_loop::<ReasonCapturingServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);

    let captured = TERMINATE_REASON.with(|slot| slot.borrow().clone());
    assert_eq!(
        captured,
        Some(Term::Atom(Atom::known("shutdown"))),
        "terminate must receive the killed mailbox's real reason (shutdown), \
         not a synthesised normal; got {captured:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// F-0002: sys replies are sent verbatim, no universal {ok, _} wrap
// ---------------------------------------------------------------------------

/// Answers each sys command with its OTP-faithful reply term, then stops on a
/// `stop` info message so the blocking drive loop returns.
struct SysServer;

impl GenServer for SysServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        } else {
            InfoReply::Continue { state }
        }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        let reply_term = match message {
            // suspend / resume / {terminate,_} -> bare `ok` (sys.erl do_cmd
            // lines 931, 933, 946).
            SystemMessage::Suspend | SystemMessage::Resume | SystemMessage::Terminate { .. } => {
                Term::Atom(Atom::known("ok"))
            }
            // get_status -> the status term verbatim, no {ok,_} (sys.erl
            // do_cmd line 940 + get_status helper line 1005).
            SystemMessage::GetStatus => Term::Tuple(vec![
                Term::Atom(Atom::known("status")),
                Term::Atom(Atom::known("a_pid_placeholder")),
            ]),
            // get_state / replace_state -> {ok, State} (sys.erl do_cmd lines
            // 935, 937 + do_get_state / do_replace_state).
            SystemMessage::GetState | SystemMessage::ReplaceState(_) => Term::Tuple(vec![
                Term::Atom(Atom::known("ok")),
                Term::Atom(Atom::known("the_state")),
            ]),
            _ => return SysReply::Ignore { state },
        };
        SysReply::Reply { reply_term, state }
    }
}

/// Drive one sys command end-to-end and return the reply term the peer
/// observed on the wire. Pre-loads the sys request plus a trailing `stop`
/// info message so the (blocking) drive loop processes the sys reply and then
/// returns; the buffered reply is then flushed and read off the peer.
fn drive_one_sys_command(request: Term) -> Term {
    let cookie = "sys_cookie";
    let node_name_str = "sysnode@127.0.0.1";
    let peer_name_str = "syspeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config(node_name_str, cookie)).expect("start");
    let mut peer_conn = connect_peer(&mut node, peer_name_str, node_name_str, cookie);

    let name = Atom::known("sys_server");
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    // Allocate the hosted pid + mailbox directly. `spawn_genserver` hands the
    // mailbox into a consumer-supplied `thread_fn`; here the test owns the
    // mailbox so it can drive `run_drive_loop` itself on this thread.
    let (pid, mut mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn local");

    // Deliver the sys request to the hosted pid over the wire.
    let from_pid = pid_for_peer(peer_name_str, 1);
    let tag = ref_for_peer(peer_name_str);
    peer_conn
        .send(DistMessage::Send {
            to: pid.clone(),
            message: system_msg(from_pid, tag, request),
            trace_token: None,
        })
        .expect("send sys request");

    // Pump the node so the inbound sys message lands in the mailbox, then
    // queue a `stop` so the drive loop returns after replying.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if !mailbox.is_empty() {
            break;
        }
    }
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("stop")),
    )
    .expect("send stop");

    run_drive_loop::<SysServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);

    let reply =
        poll_for_reply(&mut node, &mut peer_conn, 500).expect("peer should receive a reply");
    node.shutdown().unwrap();
    reply
}

/// `suspend` replies the bare atom `ok` -- not `{ok, ok}`. Pre-fix the drive
/// loop wrapped every sys reply in `{ok, _}`, producing `{ok, ok}`.
#[test]
fn sys_suspend_replies_bare_ok() {
    let reply = drive_one_sys_command(Term::Atom(Atom::known("suspend")));
    assert_eq!(
        reply,
        Term::Atom(Atom::known("ok")),
        "suspend must reply bare `ok`, not `{{ok, ok}}`; got {reply:?}"
    );
}

/// `get_status` replies the status term verbatim -- not `{ok, status_term}`.
#[test]
fn sys_get_status_replies_status_term_unwrapped() {
    let reply = drive_one_sys_command(Term::Atom(Atom::known("get_status")));
    assert_eq!(
        reply,
        Term::Tuple(vec![
            Term::Atom(Atom::known("status")),
            Term::Atom(Atom::known("a_pid_placeholder")),
        ]),
        "get_status must reply the status term verbatim, not wrapped in {{ok, _}}; got {reply:?}"
    );
}

/// `get_state` replies `{ok, State}` -- the handler already produces the full
/// term, so the wire reply is `{ok, the_state}` (single wrap, not
/// `{ok, {ok, _}}`).
#[test]
fn sys_get_state_replies_single_ok_wrap() {
    let reply = drive_one_sys_command(Term::Atom(Atom::known("get_state")));
    assert_eq!(
        reply,
        Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Atom(Atom::known("the_state"))
        ]),
        "get_state must reply {{ok, State}} once, not doubly wrapped; got {reply:?}"
    );
}

// ---------------------------------------------------------------------------
// MailboxEvent -> SubstrateEvent bridge through run_drive_loop
// ---------------------------------------------------------------------------

thread_local! {
    static CAST_MSGS: std::cell::RefCell<Vec<Term>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct CastCapturingServer;

impl GenServer for CastCapturingServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, msg: Term) -> CastReply<Self::State> {
        CAST_MSGS.with(|v| v.borrow_mut().push(msg));
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        } else {
            InfoReply::Continue { state }
        }
    }
}

#[test]
fn gen_cast_mailbox_event_reaches_handle_cast() {
    CAST_MSGS.with(|v| v.borrow_mut().clear());

    let mut node =
        Node::start_no_epmd(make_config("cast@127.0.0.1", "cast_cookie")).expect("start");

    let name = Atom::known("cast_server");
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mut mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn local");

    let payload = Term::Tuple(vec![
        Term::Atom(Atom::known("payload")),
        Term::Atom(Atom::known("one")),
    ]);
    let envelope = Term::Tuple(vec![Term::Atom(Atom::known("$gen_cast")), payload.clone()]);

    node.send(SendTarget::LocalName(name.clone()), envelope)
        .expect("send cast");
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Atom(Atom::known("stop")),
    )
    .expect("send stop");

    run_drive_loop::<CastCapturingServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);

    let msgs = CAST_MSGS.with(|v| v.borrow().clone());
    assert_eq!(
        msgs,
        vec![payload],
        "run_drive_loop must convert a concrete '$gen_cast' mailbox event \
         into a substrate Cast event before dispatch"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Receive-timeout: loud fail on a timerless substrate
// ---------------------------------------------------------------------------

/// A gen_server whose `handle_cast` returns `{noreply, State, Timeout}`.
struct TimeoutOnCastServer;

impl GenServer for TimeoutOnCastServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(
        state: Self::State,
        _envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: Term::Atom(Atom::known("ok")),
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::ContinueTimeout {
            state,
            after_ms: 100,
        }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

/// `run_drive_loop` arms the receive-timeout a callback returns, so returning
/// one on `erly-node-blocking`'s `Node` -- which hosts no timer engine -- fails
/// loud rather than silently dropping the requested timeout (the timer
/// contract's `Unsupported` case, part of the OTP receive-timeout leg). This
/// proves the bridge actually wires the arm, not just the core primitives.
#[test]
#[should_panic(expected = "no timer engine")]
fn timeout_return_on_timerless_node_panics_loud() {
    let mut node =
        Node::start_no_epmd(make_config("timeout@127.0.0.1", "timeout_cookie")).expect("start");

    let name = Atom::known("timeout_server");
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mut mailbox) = node
        .spawn_local_named(name.clone(), options)
        .expect("spawn local");

    // Deliver a cast whose handle_cast returns a timeout. The drive loop arms it
    // against `Node`, which reports Unsupported -> panic.
    node.send(
        SendTarget::LocalName(name.clone()),
        Term::Tuple(vec![
            Term::Atom(Atom::known("$gen_cast")),
            Term::Atom(Atom::known("go")),
        ]),
    )
    .expect("send cast");

    run_drive_loop::<TimeoutOnCastServer>(&mut node, pid, &mut mailbox, (), Timeout::Infinity);
}

// ---------------------------------------------------------------------------
// F-0001: failed init does not leak the mailbox slot
// ---------------------------------------------------------------------------

/// A gen_server whose `init` always fails with reason `no_config`.
struct FailingInitServer;

impl GenServer for FailingInitServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Err(Term::Atom(Atom::known("no_config")))
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

/// When `G::init` returns `Err`, `spawn_genserver` itself tears down the
/// process it allocated via `spawn_local_named` -- it must free the mailbox
/// slot, not just unregister the name (ADR 0034 restores this to the generic
/// spawn path via `NodeSubstrate::terminate_local`).
///
/// OTP's `gen_server:init_it/6` (gen_server.erl:2249-2272) unregisters the name
/// AND exits the process on every init-failure path, freeing the mailbox. A
/// bare `unregister_name` would leak one `MailboxSlot` per failed init --
/// unbounded growth under a supervisor restart loop. We observe the leak via
/// the subscribed-pid count: after `spawn_genserver` returns `InitFailed` it
/// must equal the pre-spawn baseline, and the name must not stay registered.
#[test]
fn failed_init_frees_mailbox_slot() {
    let mut node =
        Node::start_no_epmd(make_config("init_fail@127.0.0.1", "init_fail_cookie")).expect("start");

    let baseline = node._test_subscribed_pid_count();
    let name = Atom::known("doomed_server");

    let result = spawn_genserver::<FailingInitServer, Node>(
        &mut node,
        name.clone(),
        Term::Atom(Atom::known("ignored_args")),
        |_mailbox, _state, _pid, _init_timeout| {
            panic!("thread_fn must not run when init fails");
        },
    );

    assert!(
        matches!(&result, Err(GenServerError::InitFailed { reason }) if *reason == Term::Atom(Atom::known("no_config"))),
        "init failure must surface as InitFailed with the server's reason; got {result:?}"
    );
    assert_eq!(
        node._test_subscribed_pid_count(),
        baseline,
        "spawn_genserver must free the spawned mailbox slot on init failure, not leak it"
    );
    assert_eq!(
        node.whereis(&name),
        None,
        "spawn_genserver must leave the name unregistered on init failure"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// handle_node_event: NodeUp / NodeDown dispatch
//
// These tests use synthetic NodeEvent values (the variants have public named
// fields and no private constructor) so no real peer connection is required.
//
// The genserver dispatch path maps SubstrateEvent::NodeUp to
// Dispatch::Info({nodeup, NodeName}) and SubstrateEvent::NodeDown to
// Dispatch::Info({nodedown, NodeName}), both forwarded to handle_info.
// The tests confirm the full chain: NodeEvent -> SubstrateEvent ->
// Dispatch::Info -> handle_info -> state mutation.
// ---------------------------------------------------------------------------

/// A gen_server that records every `{nodeup, _}` / `{nodedown, _}` message
/// received via `handle_info`, plus a `stop` message to exit the loop.
struct NodeLifecycleServer;

thread_local! {
    static INFO_MSGS: std::cell::RefCell<Vec<Term>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl GenServer for NodeLifecycleServer {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(
        state: Self::State,
        envelope: erly_node_blocking::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request,
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, msg: Term) -> InfoReply<Self::State> {
        if matches!(&msg, Term::Atom(a) if a.as_str() == "stop") {
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("normal")),
                state,
            }
        } else {
            INFO_MSGS.with(|v| v.borrow_mut().push(msg));
            InfoReply::Continue { state }
        }
    }
}

/// `handle_node_event` with `PeerConnected` reaches `handle_info` as
/// `{nodeup, PeerNodeName}`. Pre-fix: `SubstrateEvent::NodeUp` was unreachable
/// via any blocking drive helper -- this proves the new helper routes it.
#[test]
fn handle_node_event_peer_connected_dispatches_nodeup_to_handle_info() {
    INFO_MSGS.with(|v| v.borrow_mut().clear());

    let mut node =
        Node::start_no_epmd(make_config("nodeup@127.0.0.1", "nodeup_cookie")).expect("start");

    let peer = node_name("some_peer@127.0.0.1");
    let ev = NodeEvent::PeerConnected {
        node: peer.clone(),
        direction: PeerDirection::Outbound,
    };

    let state = ();
    let result = handle_node_event::<NodeLifecycleServer>(&mut node, state, ev);
    assert!(
        matches!(result, ApplyResult::Continue(())),
        "PeerConnected must continue the loop"
    );

    let msgs = INFO_MSGS.with(|v| v.borrow().clone());
    assert_eq!(msgs.len(), 1, "exactly one handle_info call expected");
    let peer_atom = Term::Atom(Atom::from_utf8(peer.as_str().as_bytes()).unwrap());
    let expected = Term::Tuple(vec![Term::Atom(Atom::known("nodeup")), peer_atom]);
    assert_eq!(
        msgs[0], expected,
        "handle_info must receive {{nodeup, PeerNodeName}}"
    );

    node.shutdown().unwrap();
}

/// `handle_node_event` with `PeerDisconnected` reaches `handle_info` as
/// `{nodedown, PeerNodeName}`. Pre-fix: `SubstrateEvent::NodeDown` was
/// unreachable via any blocking drive helper.
#[test]
fn handle_node_event_peer_disconnected_dispatches_nodedown_to_handle_info() {
    INFO_MSGS.with(|v| v.borrow_mut().clear());

    let mut node =
        Node::start_no_epmd(make_config("nodedown@127.0.0.1", "nodedown_cookie")).expect("start");

    let peer = node_name("gone_peer@127.0.0.1");
    let ev = NodeEvent::PeerDisconnected {
        node: peer.clone(),
        reason: NodeDownCause::Closed,
    };

    let state = ();
    let result = handle_node_event::<NodeLifecycleServer>(&mut node, state, ev);
    assert!(
        matches!(result, ApplyResult::Continue(())),
        "PeerDisconnected must continue the loop"
    );

    let msgs = INFO_MSGS.with(|v| v.borrow().clone());
    assert_eq!(msgs.len(), 1, "exactly one handle_info call expected");
    let peer_atom = Term::Atom(Atom::from_utf8(peer.as_str().as_bytes()).unwrap());
    let expected = Term::Tuple(vec![Term::Atom(Atom::known("nodedown")), peer_atom]);
    assert_eq!(
        msgs[0], expected,
        "handle_info must receive {{nodedown, PeerNodeName}}"
    );

    node.shutdown().unwrap();
}

/// `handle_node_event` with an unrelated `NodeEvent` variant is a silent
/// no-op: `ApplyResult::Continue` with no `handle_info` call.
#[test]
fn handle_node_event_other_variants_are_silently_ignored() {
    INFO_MSGS.with(|v| v.borrow_mut().clear());

    let mut node =
        Node::start_no_epmd(make_config("ignoreev@127.0.0.1", "ignoreev_cookie")).expect("start");

    // Construct a NodeEvent variant that is NOT peer lifecycle. Use
    // MailboxBackpressureReleased (struct variant, no complex payload).
    let ev = NodeEvent::MailboxBackpressureReleased {
        peer: node_name("some_peer@127.0.0.1"),
    };

    let state = ();
    let result = handle_node_event::<NodeLifecycleServer>(&mut node, state, ev);
    assert!(
        matches!(result, ApplyResult::Continue(())),
        "non-peer NodeEvent must be silently ignored"
    );

    let msgs = INFO_MSGS.with(|v| v.borrow().clone());
    assert!(
        msgs.is_empty(),
        "handle_info must not be called for non-peer NodeEvent variants"
    );

    node.shutdown().unwrap();
}
