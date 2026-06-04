//! Reply-shape unwrapping tests.
//!
//! Exercises all reply paths without going through the network. Uses a
//! `MockAdapter` that injects canned reply terms so the `Rpc` state
//! machine can match them.
//!
//! Per the scope doc DoD:
//! - `start` returns integer -> `Ok(count)`.
//! - `start` returns non-integer -> `UnexpectedReply`.
//! - `start` returns `{badrpc, _}` -> `BadRpc`.
//! - `stop` returns integer -> `Ok(count)`.
//! - `restart` returns integer -> `Ok(count)`.
//! - `analyse` returns valid `{AllCallCount, ModList}` -> `CprofAnalysis`.
//! - `analyse` returns valid `{Mod, ModCallCount, FuncList}` -> `CprofAnalysis`.
//! - `analyse` returns non-tuple -> `UnexpectedReply`.
//! - `analyse` returns malformed tuple -> `Decode(CprofError)`.
//! - `analyse` returns `{badrpc, _}` -> `BadRpc`.
//! - `analyse_limit` and `analyse_module` happy paths.
//! - `sample` happy flow: start(count) + sleep(ok) + analyse + stop(count).
//! - `sample` with zero duration -> `InvalidWindow` (no RPC sent).
//! - `sample` sleep returns `{badrpc, _}` -> `BadRpc`.
//! - Decode error does not invalidate the connection.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_cprof_blocking::{CprofClient, CprofClientError, CprofScope};
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_symbols::Atom;

fn build_live(replies: Vec<Term>) -> (CprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Build a minimal valid `{AllCallCount, ModList}` analyse reply.
fn valid_analyse_reply_all() -> Term {
    let mfa = Term::Tuple(vec![
        atom_term("lists"),
        atom_term("sort"),
        Term::SmallInteger(1),
    ]);
    let func_entry = Term::Tuple(vec![mfa, Term::SmallInteger(3)]);
    let func_list = Term::List {
        elements: vec![func_entry],
        tail: Box::new(Term::Nil),
    };
    let mod_entry = Term::Tuple(vec![atom_term("lists"), Term::SmallInteger(3), func_list]);
    let mod_list = Term::List {
        elements: vec![mod_entry],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![Term::SmallInteger(3), mod_list])
}

/// Build a minimal valid `{Mod, ModCallCount, FuncList}` analyse reply.
fn valid_analyse_reply_mod() -> Term {
    let mfa = Term::Tuple(vec![
        atom_term("lists"),
        atom_term("seq"),
        Term::SmallInteger(2),
    ]);
    let func_entry = Term::Tuple(vec![mfa, Term::SmallInteger(1)]);
    let func_list = Term::List {
        elements: vec![func_entry],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![atom_term("lists"), Term::SmallInteger(1), func_list])
}

// ---------------------------------------------------------------------------
// start/* reply paths
// ---------------------------------------------------------------------------

#[test]
fn start_small_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(42)]);
    let result = live.start(&CprofScope::All);
    assert!(matches!(result, Ok(42)), "expected Ok(42), got {result:?}");
}

#[test]
fn start_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::Integer(1000)]);
    let result = live.start(&CprofScope::Module(atom("lists")));
    assert!(
        matches!(result, Ok(1000)),
        "expected Ok(1000), got {result:?}"
    );
}

#[test]
fn start_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.start(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn start_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("error"), atom_term("noproc")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.start(&CprofScope::All).unwrap_err();
    assert!(
        matches!(err, CprofClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stop/0 and restart/0 reply paths
// ---------------------------------------------------------------------------

#[test]
fn stop_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(7)]);
    let result = live.stop();
    assert!(matches!(result, Ok(7)), "expected Ok(7), got {result:?}");
}

#[test]
fn stop_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.stop().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply for stop, got {err:?}"
    );
}

#[test]
fn restart_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(5)]);
    let result = live.restart();
    assert!(matches!(result, Ok(5)), "expected Ok(5), got {result:?}");
}

// ---------------------------------------------------------------------------
// analyse/* reply paths
// ---------------------------------------------------------------------------

#[test]
fn analyse_valid_all_form_returns_analysis() {
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_all()]);
    let result = live.analyse();
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
    let analysis = result.unwrap();
    assert_eq!(analysis.total_call_count(), 3);
    assert_eq!(analysis.modules().len(), 1);
}

#[test]
fn analyse_valid_mod_form_returns_single_module_analysis() {
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_mod()]);
    let result = live.analyse();
    assert!(result.is_ok(), "expected Ok for mod-form, got {result:?}");
    let analysis = result.unwrap();
    assert_eq!(analysis.total_call_count(), 1);
    assert_eq!(analysis.modules().len(), 1);
    assert_eq!(analysis.modules()[0].module.as_str(), "lists");
}

#[test]
fn analyse_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("noproc")]);
    let err = live.analyse().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn analyse_list_reply_is_unexpected() {
    // analyse/* returns tuples, not lists
    let bad = Term::List {
        elements: vec![atom_term("foo")],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.analyse().unwrap_err();
    assert!(
        matches!(err, CprofClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for list reply, got {err:?}"
    );
}

#[test]
fn analyse_malformed_tuple_yields_decode_error() {
    // A 2-tuple whose second element is not a list: parse_term will reject it.
    let bad = Term::Tuple(vec![Term::SmallInteger(1), atom_term("notalist")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.analyse().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::Decode {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected Decode error, got {err:?}"
    );
}

#[test]
fn analyse_limit_happy_path() {
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_all()]);
    let result = live.analyse_limit(1);
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

#[test]
fn analyse_module_happy_path() {
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_mod()]);
    let m = atom("lists");
    let result = live.analyse_module(&m, 1);
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

// ---------------------------------------------------------------------------
// sample() happy path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_analysis() {
    let replies = vec![
        Term::SmallInteger(1), // start count
        atom_term("ok"),       // timer:sleep
        valid_analyse_reply_all(),
        Term::SmallInteger(1), // stop count
    ];
    let (mut live, _sent) = build_live(replies);
    let result = live.sample(&CprofScope::All, Duration::from_millis(1));
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
    let analysis = result.unwrap();
    assert_eq!(analysis.total_call_count(), 3);
}

#[test]
fn sample_zero_duration_is_invalid_window() {
    let (mut live, sent) = build_live(vec![]);
    let err = live.sample(&CprofScope::All, Duration::ZERO).unwrap_err();
    assert!(
        matches!(err, CprofClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no RPC must be sent for zero-duration sample"
    );
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate the connection
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    // First analyse: malformed tuple -> Decode.
    // Second start: -> Ok.
    let bad = Term::Tuple(vec![Term::SmallInteger(0), atom_term("notalist")]);
    let replies = vec![bad, Term::SmallInteger(0)];
    let (mut live, _sent) = build_live(replies);

    let first = live.analyse();
    assert!(
        matches!(first, Err(CprofClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.start(&CprofScope::All);
    assert!(
        second.is_ok(),
        "second call on same CprofClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// {badrpc, _} envelope detection
// ---------------------------------------------------------------------------

/// Build a `{badrpc, Reason}` envelope -- the shape OTP's `rpc:call/4`
/// wraps remote crashes and nodedown failures in
/// (`rpc.erl:306-323`, `rpc.erl:540-563`).
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

#[test]
fn start_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to cprof:start/0.
    // Before this fix the reply would fall through to extract_count and
    // surface as UnexpectedReply; now it must be BadRpc.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.start(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected BadRpc for cprof:start/0, got {err:?}"
    );
}

#[test]
fn analyse_badrpc_surfaces_typed_error() {
    // {badrpc, {'EXIT', {system_limit, _}}} injected as the reply to
    // cprof:analyse/0.  Before this fix the 2-element tuple matched
    // Term::Tuple and was forwarded to parse_term, which would surface
    // Decode or UnexpectedReply rather than BadRpc.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("system_limit"), Term::Nil]),
    ]);
    let reply = badrpc(reason);
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.analyse().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected BadRpc for cprof:analyse/0, got {err:?}"
    );
}

#[test]
fn sample_sleep_badrpc_surfaces_typed_error() {
    // sample() sequence: start -> Ok(1), timer:sleep -> {badrpc, nodedown}.
    // Before this fix the Ok(_) arm swallowed the badrpc reply and
    // proceeded to the analyse step with a stale connection; now it must
    // short-circuit as BadRpc.
    let replies = vec![
        Term::SmallInteger(1),         // start count
        badrpc(atom_term("nodedown")), // timer:sleep badrpc
        Term::SmallInteger(1),         // stop count (cleanup still attempted)
    ];
    let (mut live, _sent) = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected BadRpc for timer:sleep/1, got {err:?}"
    );
}
