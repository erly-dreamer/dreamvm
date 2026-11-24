#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// `handle_continue/2` -- the OTP 21 init-returns-fast contract (C1 extension).
//
// OTP's `gen_server` runs `handle_continue(Continue, State)` immediately after
// a callback returns a `{..., {continue, Continue}}` shape, before the process
// handles its next mailbox message (`gen_server.erl:1160-1179`). The load-
// bearing use is `init` returning `{ok, State, {continue, Continue}}`: `init`
// establishes identity fast (so a supervisor's synchronous start does not block
// on heavy warm-up), and the heavy work runs in `handle_continue` after the pid
// is live.
//
// These tests pin the pure [`dispatch_continue`] step of the core:
//
// - `init_continue` returns the continue a drive loop dispatches first;
// - `handle_continue` can settle (`{noreply, State}`), arm a receive-timeout,
//   chain another continue (`{noreply, State, {continue, C2}}`), or stop;
// - a server that never returns a continue keeps the default stop-loud
//   `handle_continue`, proving the additive change breaks no existing shape.

use erly_etf::Term;
use dreamvm_core_actor::genserver::{
    CallReply, CastReply, ContinueApply, ContinueReply, GenServer, InfoReply, dispatch_continue,
};
use dreamvm_core_actor::substrate::GenCallEnvelope;
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// A warm-up server: `init` stores `0` and asks to continue with `warmup`.
/// `handle_continue(warmup)` loads the "table" (sets state to `41`) and chains a
/// second continue `finalize`; `handle_continue(finalize)` bumps to `42` and
/// settles. This exercises init_continue + the continue chain in one server.
struct WarmUp;

impl GenServer for WarmUp {
    type State = i64;

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(0)
    }

    fn init_continue(_state: &Self::State) -> Option<Term> {
        Some(atom("warmup"))
    }

    fn handle_continue(state: Self::State, msg: Term) -> ContinueReply<Self::State> {
        match &msg {
            // First leg: heavy load; chain a finalize continue.
            Term::Atom(a) if a.as_str() == "warmup" => ContinueReply::Continue {
                state: state + 41,
                cont: atom("finalize"),
            },
            // Second leg: settle.
            Term::Atom(a) if a.as_str() == "finalize" => {
                ContinueReply::NoReply { state: state + 1 }
            }
            // A continue that also wants a receive-timeout afterwards.
            Term::Atom(a) if a.as_str() == "poll" => ContinueReply::NoReplyTimeout {
                state,
                after_ms: 250,
            },
            Term::Atom(a) if a.as_str() == "sleep" => ContinueReply::Hibernate { state },
            // A continue that decides the warm-up failed.
            Term::Atom(a) if a.as_str() == "abort" => ContinueReply::Stop {
                reason: atom("warmup_failed"),
                state,
            },
            other => ContinueReply::Stop {
                reason: Term::Tuple(vec![atom("unexpected_continue"), other.clone()]),
                state,
            },
        }
    }

    fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: Term::SmallInteger(state as u8),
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

/// Drive the init_continue chain to completion exactly as a drive loop does:
/// dispatch the continue, and re-enter on `Chain` until it settles. Returns the
/// terminal `ContinueApply` so the test can assert the settled state / verdict.
fn run_continue_chain(mut state: i64, mut cont: Term) -> ContinueApply<i64> {
    loop {
        match dispatch_continue::<WarmUp>(state, cont) {
            ContinueApply::Chain {
                state: next,
                cont: next_cont,
            } => {
                state = next;
                cont = next_cont;
            }
            settled => return settled,
        }
    }
}

#[test]
fn init_continue_returns_the_warmup_instruction() {
    // OTP `{ok, State, {continue, Continue}}`: init stays fast (state 0) and
    // hands the drive loop the continue to run before the first mailbox message.
    let state = WarmUp::init(Term::Nil).expect("init ok");
    assert_eq!(state, 0, "init returns fast with the bare state");
    assert_eq!(
        WarmUp::init_continue(&state),
        Some(atom("warmup")),
        "init_continue yields the warm-up continue the loop dispatches first"
    );
}

#[test]
fn continue_chain_runs_before_the_mailbox() {
    // warmup -> (+41, chain finalize) -> (+1, settle). The whole chain runs to a
    // settled state of 42 in one uninterrupted sub-loop, before any mailbox
    // message is handled -- OTP's handle_continue ordering.
    let state = WarmUp::init(Term::Nil).expect("init ok");
    let cont = WarmUp::init_continue(&state).expect("has a continue");
    match run_continue_chain(state, cont) {
        ContinueApply::Done { state } => assert_eq!(state, 42, "chained continue settles at 42"),
        _ => panic!("expected Done{{42}}, got a non-settled continue verdict"),
    }
}

#[test]
fn continue_can_arm_a_receive_timeout() {
    // A continue returning `{noreply, State, Timeout}` asks the drive loop to arm
    // a receive-timeout after the chain settles.
    match dispatch_continue::<WarmUp>(7, atom("poll")) {
        ContinueApply::Timeout { state, after_ms } => {
            assert_eq!(state, 7);
            assert_eq!(after_ms, 250);
        }
        _ => panic!("expected a receive-timeout continue verdict"),
    }
}

#[test]
fn continue_can_hibernate_before_returning_to_the_mailbox() {
    match dispatch_continue::<WarmUp>(7, atom("sleep")) {
        ContinueApply::Hibernate { state } => assert_eq!(state, 7),
        _ => panic!("expected a hibernate continue verdict"),
    }
}

#[test]
fn continue_can_stop_the_server() {
    // A continue deciding the warm-up failed stops the server with its reason;
    // the drive loop runs terminate with `warmup_failed`.
    match dispatch_continue::<WarmUp>(9, atom("abort")) {
        ContinueApply::Stop { reason, state } => {
            assert_eq!(reason, atom("warmup_failed"));
            assert_eq!(state, 9);
        }
        _ => panic!("expected a stop continue verdict"),
    }
}

/// A server that never continues keeps the default `handle_continue`. It should
/// never be dispatched a continue in practice; if it is (a misbehaving port),
/// the default stops loud with `{bad_continue, Msg}` rather than dropping work.
struct NeverContinues;

impl GenServer for NeverContinues {
    type State = ();

    fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: atom("ok"),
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

#[test]
fn default_handle_continue_stops_loud() {
    // The additive change leaves servers that never continue untouched: they get
    // the default handle_continue (init_continue is None), and a stray continue
    // fails loud with `{bad_continue, Msg}` instead of silently no-op'ing.
    assert_eq!(
        NeverContinues::init_continue(&()),
        None,
        "a server with no init_continue override never asks to continue"
    );
    match dispatch_continue::<NeverContinues>((), atom("surprise")) {
        ContinueApply::Stop { reason, .. } => assert_eq!(
            reason,
            Term::Tuple(vec![atom("bad_continue"), atom("surprise")]),
            "the default handle_continue stops with {{bad_continue, Msg}}"
        ),
        _ => panic!("expected a stop continue verdict"),
    }
}
