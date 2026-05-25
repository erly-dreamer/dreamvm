//! Unit tests for GenServer callback dispatch: drive-loop event routing verified
//! without a live Node (callbacks are pure functions; dispatch logic is
//! testable in isolation against a stub mailbox).

use rizer_etf::Term;
use rizer_genserver_blocking::{CallReply, CastReply, GenServer, InfoReply, SysReply};
use rizer_node_blocking::{GenCallEnvelope, GenCallTag, SystemMessage};
use rizer_symbols::{Atom, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_pid() -> Pid {
    Pid::new(test_atom("test@host"), 1, 0, 1)
}

fn test_ref() -> Ref {
    Ref::new(test_atom("test@host"), 1, &[1, 0, 0]).expect("valid ref")
}

fn ping_envelope() -> GenCallEnvelope {
    GenCallEnvelope {
        from_pid: test_pid(),
        tag: GenCallTag::Mref(test_ref()),
        request: Term::Atom(test_atom("ping")),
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
            assert_eq!(reply_term, Term::Atom(test_atom("ping")));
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
        request: Term::Atom(test_atom("stop")),
    };
    let reply = StopServer::handle_call(state, stop_envelope);
    match reply {
        CallReply::Stop {
            reply_term, reason, ..
        } => {
            assert_eq!(reply_term, Term::Atom(test_atom("ok")));
            assert_eq!(reason, Term::Atom(test_atom("normal")));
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
            Err(Term::Atom(test_atom("nope")))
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
    assert!(matches!(result, Err(Term::Atom(a)) if a.as_str() == "nope"));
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
