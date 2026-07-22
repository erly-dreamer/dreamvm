//! Unit tests for GenServer callback dispatch: drive-loop event routing verified
//! without a live Node (callbacks are pure functions; dispatch logic is
//! testable in isolation against a stub mailbox).

use erly_etf::Term;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply, SysReply};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, SystemMessage};
use erly_symbols::{Atom, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_pid() -> Pid {
    Pid::new(Atom::known("test@host"), 1, 0, 1)
}

fn test_ref() -> Ref {
    Ref::new(Atom::known("test@host"), 1, &[1, 0, 0]).expect("valid ref")
}

fn ping_envelope() -> GenCallEnvelope {
    GenCallEnvelope {
        from_pid: test_pid(),
        tag: GenCallTag::Mref(test_ref()),
        request: Term::Atom(Atom::known("ping")),
    }
}

// ---------------------------------------------------------------------------
// EchoServer: replies to calls, casts increment a counter.
// ---------------------------------------------------------------------------

struct EchoServer;

#[derive(Debug, PartialEq)]
struct EchoState {
    cast_count: u32,
}

impl GenServer for EchoServer {
    type State = EchoState;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(EchoState { cast_count: 0 })
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        // Echo the request back as the reply.
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    fn handle_cast(mut state: Self::State, _msg: Term) -> CastReply<Self::State> {
        state.cast_count += 1;
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// StopServer: stops on the atom 'stop'.
// ---------------------------------------------------------------------------

struct StopServer;

impl GenServer for StopServer {
    type State = Vec<String>;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(vec![])
    }

    fn handle_call(mut state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        if matches!(&envelope.request, Term::Atom(a) if a.as_str() == "stop") {
            state.push("stopping".into());
            CallReply::Stop {
                reply_term: Term::Atom(Atom::from_utf8(b"ok").expect("static")),
                reason: Term::Atom(Atom::from_utf8(b"normal").expect("static")),
                state,
            }
        } else {
            CallReply::Reply {
                reply_term: envelope.request.clone(),
                state,
            }
        }
    }

    fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// SysAwareServer: responds to sys:get_state with the state count.
// ---------------------------------------------------------------------------

struct SysAwareServer;

impl GenServer for SysAwareServer {
    type State = u32;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(0)
    }

    fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: Term::Nil,
            state,
        }
    }

    fn handle_cast(mut state: Self::State, _msg: Term) -> CastReply<Self::State> {
        state += 1;
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            SystemMessage::GetState => SysReply::Reply {
                reply_term: Term::Integer(state as i32),
                state,
            },
            _ => SysReply::Ignore { state },
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// GenServer::init with Term::Nil produces Ok(initial_state).
#[test]
fn echo_server_init_ok() {
    let state = EchoServer::init(Term::Nil).expect("init should succeed");
    assert_eq!(state.cast_count, 0);
}

/// handle_call with 'ping' replies with 'ping' (echo shape).
#[test]
fn echo_server_call_echoes_request() {
    let state = EchoState { cast_count: 0 };
    let envelope = ping_envelope();
    let reply = EchoServer::handle_call(state, envelope);
    match reply {
        CallReply::Reply { reply_term, state } => {
            assert_eq!(reply_term, Term::Atom(Atom::known("ping")));
            assert_eq!(state.cast_count, 0);
        }
        _ => panic!("expected Reply variant"),
    }
}

/// handle_cast increments the counter.
#[test]
fn echo_server_cast_increments_counter() {
    let state = EchoState { cast_count: 0 };
    let result = EchoServer::handle_cast(state, Term::Nil);
    match result {
        CastReply::Continue { state } => assert_eq!(state.cast_count, 1),
        CastReply::ContinueTimeout { .. } => panic!("expected Continue, got ContinueTimeout"),
        CastReply::Hibernate { .. } => panic!("expected Continue, got Hibernate"),
        CastReply::Stop { .. } => panic!("expected Continue, got Stop"),
    }
}

/// Consecutive casts accumulate.
#[test]
fn echo_server_multiple_casts_accumulate() {
    let mut state = EchoState { cast_count: 0 };
    for _ in 0..5 {
        state = match EchoServer::handle_cast(state, Term::Nil) {
            CastReply::Continue { state } => state,
            CastReply::ContinueTimeout { state, .. } => state,
            CastReply::Hibernate { state } => state,
            CastReply::Stop { state, .. } => state,
        };
    }
    assert_eq!(state.cast_count, 5);
}

/// handle_call with 'stop' returns Stop variant.
#[test]
fn stop_server_call_stop_returns_stop_variant() {
    let state: Vec<String> = vec![];
    let stop_envelope = GenCallEnvelope {
        from_pid: test_pid(),
        tag: GenCallTag::Mref(test_ref()),
        request: Term::Atom(Atom::known("stop")),
    };
    let reply = StopServer::handle_call(state, stop_envelope);
    match reply {
        CallReply::Stop {
            reply_term, reason, ..
        } => {
            assert_eq!(reply_term, Term::Atom(Atom::known("ok")));
            assert_eq!(reason, Term::Atom(Atom::known("normal")));
        }
        _ => panic!("expected Stop variant"),
    }
}

/// handle_call with non-stop atom returns Reply.
#[test]
fn stop_server_call_nonstop_returns_reply() {
    let state: Vec<String> = vec![];
    let reply = StopServer::handle_call(state, ping_envelope());
    assert!(matches!(reply, CallReply::Reply { .. }));
}

/// init returning Err propagates the reason term.
#[test]
fn init_failure_propagates_reason() {
    struct FailingServer;
    impl GenServer for FailingServer {
        type State = ();
        fn init(_args: Term) -> Result<(), Term> {
            Err(Term::Atom(Atom::known("nope")))
        }
        fn handle_call(state: (), _: GenCallEnvelope) -> CallReply<()> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }
        fn handle_cast(state: (), _: Term) -> CastReply<()> {
            CastReply::Continue { state }
        }
        fn handle_info(state: (), _: Term) -> InfoReply<()> {
            InfoReply::Continue { state }
        }
    }
    let result = FailingServer::init(Term::Nil);
    assert!(matches!(&result, Err(Term::Atom(a)) if a.as_str() == "nope"));
}

/// SysAwareServer::handle_sys(GetState) returns Reply with the state count.
#[test]
fn sys_aware_server_get_state_replies() {
    let state: u32 = 42;
    let msg = SystemMessage::GetState;
    let reply = SysAwareServer::handle_sys(state, msg);
    match reply {
        SysReply::Reply { reply_term, state } => {
            // State is returned as a Term::Integer(42); use Term::Integer which
            // accepts larger values. SmallInteger is u8 (0-255).
            assert_eq!(reply_term, Term::Integer(42));
            assert_eq!(state, 42);
        }
        SysReply::Ignore { .. } => panic!("expected Reply, got Ignore"),
    }
}

/// SysAwareServer::handle_sys(GetStatus) ignores unknown sys messages.
#[test]
fn sys_aware_server_get_status_ignored() {
    let state: u32 = 7;
    let msg = SystemMessage::GetStatus;
    let reply = SysAwareServer::handle_sys(state, msg);
    assert!(matches!(reply, SysReply::Ignore { state: 7 }));
}

/// The default handle_sys implementation (from GenServer trait) ignores all.
#[test]
fn default_handle_sys_ignores_all() {
    let state = EchoState { cast_count: 0 };
    let msg = SystemMessage::GetState;
    let reply = EchoServer::handle_sys(state, msg);
    assert!(matches!(reply, SysReply::Ignore { .. }));
}

/// GenCallEnvelope is Clone -- drive loop clones it before passing to callback.
#[test]
fn gen_call_envelope_clones() {
    let env = ping_envelope();
    let cloned = env.clone();
    assert_eq!(env.from_pid, cloned.from_pid);
    assert_eq!(env.request, cloned.request);
}

// ---------------------------------------------------------------------------
// Additional dispatch tests: stop/defer/StopNoReply through dispatch_event +
// apply_outcome, exercising the full callback->outcome->apply chain.
// ---------------------------------------------------------------------------

/// handle_info returning Stop terminates the loop: apply_outcome returns Stop.
#[test]
fn handle_info_returning_stop_terminates_loop() {
    use erly_genserver_core::{ApplyResult, InfoReply, apply_outcome, dispatch_event};
    use erly_node_substrate::SubstrateEvent;
    use erly_node_substrate_conformance::StubSubstrate;

    struct InfoStopper;
    impl GenServer for InfoStopper {
        type State = u32;
        fn init(_args: Term) -> Result<u32, Term> {
            Ok(0)
        }
        fn handle_call(state: u32, _e: GenCallEnvelope) -> CallReply<u32> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }
        fn handle_cast(state: u32, _m: Term) -> CastReply<u32> {
            CastReply::Continue { state }
        }
        fn handle_info(state: u32, _m: Term) -> InfoReply<u32> {
            InfoReply::Stop {
                reason: Term::Atom(Atom::known("stop_now")),
                state,
            }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    let event = SubstrateEvent::Message(Term::Atom(Atom::known("any")));
    let outcome = dispatch_event::<InfoStopper>(event, 42u32);
    let result = apply_outcome(&mut stub, outcome);
    match result {
        ApplyResult::Stop { reason, state } => {
            assert_eq!(reason, Term::Atom(Atom::known("stop_now")));
            assert_eq!(state, 42u32);
        }
        _ => panic!("expected ApplyResult::Stop"),
    }
}

/// handle_cast returning Stop terminates the loop: apply_outcome returns Stop.
#[test]
fn handle_cast_returning_stop_terminates_loop() {
    use erly_genserver_core::{ApplyResult, apply_outcome, dispatch_event};
    use erly_node_substrate::SubstrateEvent;
    use erly_node_substrate_conformance::StubSubstrate;

    struct CastStopper;
    impl GenServer for CastStopper {
        type State = u32;
        fn init(_args: Term) -> Result<u32, Term> {
            Ok(0)
        }
        fn handle_call(state: u32, _e: GenCallEnvelope) -> CallReply<u32> {
            CallReply::Reply {
                reply_term: Term::Nil,
                state,
            }
        }
        fn handle_cast(state: u32, _m: Term) -> CastReply<u32> {
            CastReply::Stop {
                reason: Term::Atom(Atom::known("cast_stop")),
                state,
            }
        }
        fn handle_info(state: u32, _m: Term) -> InfoReply<u32> {
            InfoReply::Continue { state }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    // Deliver as a `{'$gen_cast', msg}` message so classify routes it to handle_cast.
    let cast_event = SubstrateEvent::Message(Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_cast")),
        Term::Atom(Atom::known("stop_please")),
    ]));
    let outcome = dispatch_event::<CastStopper>(cast_event, 7u32);
    let result = apply_outcome(&mut stub, outcome);
    match result {
        ApplyResult::Stop { reason, state } => {
            assert_eq!(reason, Term::Atom(Atom::known("cast_stop")));
            assert_eq!(state, 7u32);
        }
        _ => panic!("expected ApplyResult::Stop"),
    }
}

/// handle_call returning Defer does not send a reply immediately.
///
/// The consumer holds the envelope and replies later via
/// `Node::reply_gen_call`. No reply op should appear in the substrate after
/// apply_outcome.
#[test]
fn handle_call_returning_defer_does_not_reply_until_explicit_call() {
    use erly_genserver_core::{ApplyResult, apply_outcome, dispatch_event};
    use erly_node_substrate::{NodeSubstrate, SubstrateEvent};
    use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};

    struct DeferServer;
    impl GenServer for DeferServer {
        type State = Option<GenCallEnvelope>;
        fn init(_args: Term) -> Result<Self::State, Term> {
            Ok(None)
        }
        fn handle_call(_state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
            // Hold on to the envelope for a deferred reply.
            CallReply::Defer {
                envelope: envelope.clone(),
                state: Some(envelope),
            }
        }
        fn handle_cast(state: Self::State, _m: Term) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(state: Self::State, _m: Term) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    let envelope = GenCallEnvelope {
        from_pid: test_pid(),
        tag: GenCallTag::Mref(test_ref()),
        request: Term::Atom(Atom::known("work")),
    };
    let event = SubstrateEvent::GenCall {
        envelope: envelope.clone(),
    };
    let outcome = dispatch_event::<DeferServer>(event, None);
    let result = apply_outcome(&mut stub, outcome);

    // No reply must have been sent yet.
    let ops_so_far = stub.ops();
    let reply_ops: Vec<_> = ops_so_far
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert!(
        reply_ops.is_empty(),
        "Defer must not send a reply immediately; ops: {ops_so_far:?}"
    );

    // The loop should still be running (Continue).
    assert!(
        matches!(result, ApplyResult::Continue(_)),
        "expected Continue after Defer"
    );

    // Explicit deferred reply via the substrate.
    stub.reply_gen_call(&envelope, Term::Atom(Atom::known("deferred_ok")))
        .expect("reply succeeds");

    let ops_after = stub.ops();
    let reply_ops: Vec<_> = ops_after
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert_eq!(reply_ops.len(), 1, "exactly one reply after explicit call");
}

/// handle_call returning StopNoReply terminates the loop with no reply sent.
#[test]
fn handle_call_stop_noreply_terminates_without_reply() {
    use erly_genserver_core::{ApplyResult, apply_outcome, dispatch_event};
    use erly_node_substrate::SubstrateEvent;
    use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};

    struct StopNoReplyServer;
    impl GenServer for StopNoReplyServer {
        type State = u32;
        fn init(_args: Term) -> Result<u32, Term> {
            Ok(0)
        }
        fn handle_call(state: u32, _env: GenCallEnvelope) -> CallReply<u32> {
            CallReply::StopNoReply {
                reason: Term::Atom(Atom::known("fatal")),
                state,
            }
        }
        fn handle_cast(state: u32, _m: Term) -> CastReply<u32> {
            CastReply::Continue { state }
        }
        fn handle_info(state: u32, _m: Term) -> InfoReply<u32> {
            InfoReply::Continue { state }
        }
    }

    let mut stub = StubSubstrate::new("host@stub");
    let envelope = GenCallEnvelope {
        from_pid: test_pid(),
        tag: GenCallTag::Mref(test_ref()),
        request: Term::Atom(Atom::known("trigger")),
    };
    let event = SubstrateEvent::GenCall { envelope };
    let outcome = dispatch_event::<StopNoReplyServer>(event, 9u32);
    let result = apply_outcome(&mut stub, outcome);

    // No reply must have been sent.
    let reply_ops: Vec<_> = stub
        .ops()
        .into_iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert!(
        reply_ops.is_empty(),
        "StopNoReply must not send a reply; ops: {reply_ops:?}"
    );

    match result {
        ApplyResult::Stop { reason, state } => {
            assert_eq!(reason, Term::Atom(Atom::known("fatal")));
            assert_eq!(state, 9u32);
        }
        _ => panic!("expected ApplyResult::Stop"),
    }
}
