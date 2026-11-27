use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::{BigInt, Sign, Term};
use erly_inspect::cprof::blocking::{CprofClient, CprofClientError, CprofError, CprofScope};
use erly_symbols::Atom;

fn build_live(replies: Vec<Term>) -> (CprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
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
    let result = live.start(&CprofScope::Module(Atom::known("lists")));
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

#[test]
fn restart_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.restart().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:restart/0",
                ..
            }
        ),
        "expected UnexpectedReply for restart, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// scoped stop/* and restart/* reply paths -- same integer-count shape
// ---------------------------------------------------------------------------

#[test]
fn stop_scoped_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(7)]);
    let result = live.stop_scoped(&CprofScope::Module(Atom::known("lists")));
    assert!(matches!(result, Ok(7)), "expected Ok(7), got {result:?}");
}

#[test]
fn stop_scoped_module_scope_label_is_stop_arity_1() {
    // A Module-scoped stop maps to cprof:stop/1; All maps to cprof:stop/0.
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live
        .stop_scoped(&CprofScope::Module(Atom::known("lists")))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:stop/1",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:stop/1, got {err:?}"
    );
}

#[test]
fn stop_scoped_all_label_is_stop_arity_0() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.stop_scoped(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:stop/0, got {err:?}"
    );
}

#[test]
fn stop_scoped_badrpc_surfaces_typed_error() {
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live
        .stop_scoped(&CprofScope::Function(
            Atom::known("lists"),
            Atom::known("sort"),
        ))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:stop/2",
                ..
            }
        ),
        "expected BadRpc for cprof:stop/2, got {err:?}"
    );
}

#[test]
fn restart_scoped_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(5)]);
    let result = live.restart_scoped(&CprofScope::Module(Atom::known("lists")));
    assert!(matches!(result, Ok(5)), "expected Ok(5), got {result:?}");
}

#[test]
fn restart_scoped_module_scope_label_is_restart_arity_1() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live
        .restart_scoped(&CprofScope::Module(Atom::known("lists")))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:restart/1",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:restart/1, got {err:?}"
    );
}

#[test]
fn restart_scoped_mfa_badrpc_surfaces_typed_error() {
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live
        .restart_scoped(&CprofScope::Mfa(
            Atom::known("lists"),
            Atom::known("sort"),
            2,
        ))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:restart/3",
                ..
            }
        ),
        "expected BadRpc for cprof:restart/3, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// pause/* reply paths -- same integer-count shape as start/*
// ---------------------------------------------------------------------------

#[test]
fn pause_small_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(42)]);
    let result = live.pause(&CprofScope::All);
    assert!(matches!(result, Ok(42)), "expected Ok(42), got {result:?}");
}

#[test]
fn pause_integer_reply_returns_count() {
    let (mut live, _sent) = build_live(vec![Term::Integer(1000)]);
    let result = live.pause(&CprofScope::Module(Atom::known("lists")));
    assert!(
        matches!(result, Ok(1000)),
        "expected Ok(1000), got {result:?}"
    );
}

#[test]
fn pause_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.pause(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:pause/0",
                ..
            }
        ),
        "expected UnexpectedReply for pause, got {err:?}"
    );
}

#[test]
fn pause_module_scope_label_is_pause_arity_1() {
    // A Module-scoped pause maps to cprof:pause/1; the error label must
    // carry that arity so callers can distinguish which call failed.
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live
        .pause(&CprofScope::Module(Atom::known("lists")))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:pause/1",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:pause/1, got {err:?}"
    );
}

#[test]
fn pause_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to cprof:pause/0 must
    // surface as BadRpc, not UnexpectedReply -- pause shares start's
    // is_badrpc detection via extract_count.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.pause(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:pause/0",
                ..
            }
        ),
        "expected BadRpc for cprof:pause/0, got {err:?}"
    );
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
fn analyse_mod_form_reply_is_unexpected() {
    // The global analyse() requests the aggregate family: a single-module
    // 3-tuple reply is not the report it asked for and must surface as
    // UnexpectedReply rather than being lifted to a one-module analysis.
    // (The offline erly-trace parser still accepts both shapes for
    // recorded input.)
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_mod()]);
    let err = live.analyse().unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected UnexpectedReply for mod-form reply to analyse/0, got {err:?}"
    );
}

#[test]
fn analyse_module_aggregate_reply_is_unexpected() {
    // analyse_module(Mod, Limit) requests the single-module family for
    // exactly Mod: an aggregate 2-tuple reply is not that report.
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_all()]);
    let m = Atom::known("lists");
    let err = live.analyse_module(&m, 1).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected UnexpectedReply for aggregate reply to analyse/2, got {err:?}"
    );
}

#[test]
fn analyse_module_foreign_module_report_is_unexpected() {
    // A well-formed single-module report naming a different module must
    // not pass for the requested one.
    let (mut live, _sent) = build_live(vec![valid_analyse_reply_mod()]);
    let m = Atom::known("ets");
    let err = live.analyse_module(&m, 1).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected UnexpectedReply for foreign-module report, got {err:?}"
    );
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
    let m = Atom::known("lists");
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
        matches!(
            first,
            Err(CprofClientError::Decode {
                call: "cprof:analyse/0",
                source: CprofError::InvalidShape { .. },
            })
        ),
        "first call should fail with Decode/InvalidShape for cprof:analyse/0, got {first:?}"
    );

    let second = live.start(&CprofScope::All);
    assert_eq!(
        second.expect("second call on same CprofClient should succeed"),
        0,
        "recovered start must return the scripted count"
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
fn analyse_limit_badrpc_surfaces_typed_error() {
    // {badrpc, {'EXIT', {undef, _}}} injected as the reply to
    // cprof:analyse/1. Must surface as BadRpc, not Decode/UnexpectedReply.
    let reason = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Tuple(vec![atom_term("undef"), Term::Nil]),
    ]);
    let reply = badrpc(reason);
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.analyse_limit(1).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:analyse/1",
                ..
            }
        ),
        "expected BadRpc for cprof:analyse/1, got {err:?}"
    );
}

#[test]
fn analyse_module_badrpc_surfaces_typed_error() {
    // {badrpc, nodedown} injected as the reply to cprof:analyse/2.
    // Must surface as BadRpc with the matching call label.
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let m = Atom::known("lists");
    let err = live.analyse_module(&m, 1).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected BadRpc for cprof:analyse/2, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// extract_count BigInt paths
// ---------------------------------------------------------------------------

/// Build a positive `BigInt` term carrying `value` in little-endian
/// base-256 digits. The minimum width is taken so the wire shape matches
/// what OTP would emit for the same magnitude.
fn bigint_u64_le(value: u64) -> Term {
    let mut digits: Vec<u8> = Vec::new();
    let mut v = value;
    while v != 0 {
        digits.push((v & 0xff) as u8);
        v >>= 8;
    }
    if digits.is_empty() {
        digits.push(0);
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

#[test]
fn extract_count_bigint_within_8_bytes_decodes() {
    // A count above i32::MAX that still fits in 8 bytes. Production-shaped
    // -- OTP would surface this as a BigInt because it overflows the
    // INTEGER_EXT signed-32 range, not because it overflows u64.
    let count: u64 = 5_000_000_000;
    let (mut live, _sent) = build_live(vec![bigint_u64_le(count)]);
    let result = live.start(&CprofScope::All);
    assert!(
        matches!(result, Ok(c) if c == count),
        "expected Ok({count}), got {result:?}"
    );
}

#[test]
fn extract_count_bigint_overflow_returns_unexpected_reply() {
    // 9 bytes of little-endian digits -> magnitude exceeds u64. The
    // bigint_to_u64 helper rejects this and extract_count maps the
    // failure onto UnexpectedReply (the typed source is preserved in
    // the boxed term).
    let too_wide = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
    });
    let (mut live, _sent) = build_live(vec![too_wide]);
    let err = live.start(&CprofScope::All).unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply for over-wide BigInt, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() cleanup paths
// ---------------------------------------------------------------------------

#[test]
fn sample_stop_failure_after_successful_analyse_surfaces() {
    // Happy start+sleep+analyse, then stop returns an unexpected shape.
    // An unacknowledged teardown must surface: returning Ok would claim
    // a completed window whose teardown the peer never confirmed (the
    // counters may or may not still be installed), leaving the caller
    // with no signal to re-check the peer.
    let replies = vec![
        Term::SmallInteger(1),     // start count
        atom_term("ok"),           // timer:sleep
        valid_analyse_reply_all(), // analyse result
        atom_term("nope"),         // stop, bad shape
    ];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "cprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply for the stop leg, got {err:?}"
    );
    // All four RPCs reach the wire: start, sleep, analyse, stop.
    assert_eq!(
        sent.lock().unwrap().len(),
        4,
        "start/sleep/analyse/stop should all have been sent"
    );
}

#[test]
fn sample_sleep_non_ok_reply_is_unexpected() {
    // timer:sleep/1 returns the atom `ok` on completion (OTP timer.erl).
    // Any other delivered reply is not a window acknowledgement: sample
    // must reject it instead of advancing to analyse.
    let replies = vec![
        Term::SmallInteger(1), // start count
        atom_term("done"),     // timer:sleep, not `ok`
        Term::SmallInteger(0), // stop (cleanup)
    ];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::UnexpectedReply {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected UnexpectedReply for timer:sleep/1, got {err:?}"
    );
    // start + sleep + cleanup stop; the analyse leg must be skipped.
    assert_eq!(
        sent.lock().unwrap().len(),
        3,
        "non-ok sleep must skip the analyse leg"
    );
}

#[test]
fn sample_stop_cleanup_after_analyse_failure() {
    // start ok, sleep ok, analyse returns a malformed tuple (Decode error).
    // sample() must still attempt cprof:stop so breakpoints are removed
    // on the remote, then return the analyse Decode error.
    let bad_analyse = Term::Tuple(vec![Term::SmallInteger(0), atom_term("notalist")]);
    let replies = vec![
        Term::SmallInteger(1), // start count
        atom_term("ok"),       // timer:sleep
        bad_analyse,           // analyse -> Decode
        Term::SmallInteger(0), // stop count (cleanup)
    ];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::Decode {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected Decode for analyse leg, got {err:?}"
    );
    // All four RPCs reach the wire: start, sleep, analyse, stop. The stop
    // cleanup is the load-bearing observable -- without it breakpoints
    // would persist on the remote BEAM after sample() returned.
    assert_eq!(
        sent.lock().unwrap().len(),
        4,
        "stop cleanup must be attempted after analyse failure"
    );
}

#[test]
fn sample_start_badrpc_still_attempts_cprof_stop() {
    // cprof:start returns {badrpc, nodedown}. Since the start request
    // reached the remote, sample still issues a cleanup cprof:stop before
    // returning the BadRpc error.
    let replies = vec![
        badrpc(atom_term("nodedown")), // start reply
        Term::SmallInteger(0),         // stop cleanup reply
    ];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofClientError::BadRpc {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected BadRpc for cprof:start/0 in sample, got {err:?}"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "sample must attempt cleanup stop after start badrpc"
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
    let (mut live, sent) = build_live(replies);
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
    assert_eq!(
        sent.lock().unwrap().len(),
        3,
        "sample must attempt cleanup stop after sleep badrpc"
    );
}
