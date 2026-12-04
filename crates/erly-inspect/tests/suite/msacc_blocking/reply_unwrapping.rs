use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::msacc::blocking::{MsaccClient, MsaccClientError};

fn build_live(replies: Vec<Term>) -> (MsaccClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = MsaccClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Build a minimal valid msacc_data list with one scheduler thread.
///
/// Shape: `[#{'$type' => msacc_data, type => scheduler, id => 1,
///            counters => #{sleep => 0}}]`
fn valid_msacc_data_list() -> Term {
    let thread_map = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_data")),
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), Term::SmallInteger(1)),
        (
            atom_term("counters"),
            Term::Map(vec![(atom_term("sleep"), Term::SmallInteger(0))]),
        ),
    ]);
    Term::List {
        elements: vec![thread_map],
        tail: Box::new(Term::Nil),
    }
}

/// Build a finite ETF float term for Stats-family percentage rows.
fn stats_float(v: f64) -> Term {
    Term::Float(erly_etf::EtfFloat::try_from(v).expect("finite"))
}

// ---------------------------------------------------------------------------
// available() tests
// ---------------------------------------------------------------------------

#[test]
fn available_true_atom_returns_ok_true() {
    let (mut live, _sent) = build_live(vec![atom_term("true")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(true)),
        "expected Ok(true), got {result:?}"
    );
}

#[test]
fn available_false_atom_returns_ok_false() {
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(false)),
        "expected Ok(false), got {result:?}"
    );
}

#[test]
fn available_integer_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(1)]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn available_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("nope")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() -- start reply checks
// ---------------------------------------------------------------------------

#[test]
fn sample_start_not_true_yields_unexpected_reply() {
    // start/1 returns false -> UnexpectedReply (spec says -> true always)
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start, got {err:?}"
    );
}

#[test]
fn sample_start_integer_reply_yields_unexpected_reply() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(0)]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start integer reply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stats() / sample() -- stats reply decoding
// ---------------------------------------------------------------------------

#[test]
fn stats_valid_list_decodes_to_msacc_data() {
    let (mut live, _sent) = build_live(vec![valid_msacc_data_list()]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    let data = result.unwrap();
    assert_eq!(data.threads().len(), 1);
}

#[test]
fn stats_empty_list_decodes_to_zero_thread_msacc_data() {
    let (mut live, _sent) = build_live(vec![Term::Nil]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData) for empty list");
    assert_eq!(result.unwrap().threads().len(), 0);
}

#[test]
fn stats_malformed_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn stats_tuple_reply_is_unexpected() {
    // instrument-live style {ok, _} does NOT apply to msacc:stats/0
    let bad = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for tuple reply, got {err:?}"
    );
}

#[test]
fn stats_improper_list_reply_is_unexpected() {
    // An improper list (tail != Nil) is not a valid reply shape.
    // BG 6: "Anything that is not a proper list (or Nil for an empty result)
    // is UnexpectedReply." The wrapper must catch this before parse_term.
    let improper = Term::List {
        elements: vec![atom_term("scheduler")],
        tail: Box::new(atom_term("not_nil")),
    };
    let (mut live, _sent) = build_live(vec![improper]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for improper list, got {err:?}"
    );
}

#[test]
fn stats_list_with_malformed_thread_map_yields_decode() {
    // A list, but containing something that is not a valid thread map.
    let bad_thread = Term::SmallInteger(42);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![bad_list]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::Decode {
                call: "msacc:stats",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

/// OTP's msacc:stats/0 emits one row per thread with an `id`
/// (msacc.erl strips ids only for type-merged stats/2 output); the
/// offline parser admits id-less rows, but the live boundary must
/// reject one rather than publish a row of unknown thread identity.
#[test]
fn stats_row_without_id_yields_decode() {
    let thread = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_data")),
        (atom_term("type"), atom_term("scheduler")),
        (
            atom_term("counters"),
            Term::Map(vec![(atom_term("sleep"), Term::SmallInteger(0))]),
        ),
    ]);
    let list = Term::List {
        elements: vec![thread],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![list]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::Decode {
                call: "msacc:stats",
                ..
            }
        ),
        "expected Decode for an id-less row, got {err:?}"
    );
}

/// The shared offline parser admits the wider msacc result domain
/// (including `msacc_stats` percentage rows with a `system` field).
/// The live `msacc:stats/0` contract promises the Data family, so a
/// fully well-formed Stats-family list must surface as `Decode` rather
/// than be returned as an `MsaccData` of the wrong kind.
#[test]
fn stats_family_list_yields_decode_not_data() {
    let stats_thread = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_stats")),
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), Term::SmallInteger(1)),
        (atom_term("system"), stats_float(0.5)),
        (
            atom_term("counters"),
            Term::Map(vec![(
                atom_term("sleep"),
                Term::Map(vec![
                    (atom_term("thread"), stats_float(1.5)),
                    (atom_term("system"), stats_float(0.5)),
                ]),
            )]),
        ),
    ]);
    let list = Term::List {
        elements: vec![stats_thread],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![list]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::Decode {
                call: "msacc:stats",
                ..
            }
        ),
        "expected Decode for msacc_stats rows, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() success path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_msacc_data() {
    // Two replies queued: true (from start/1), then the data list (from stats/0).
    let (mut live, _sent) = build_live(vec![atom_term("true"), valid_msacc_data_list()]);
    let result = live.sample(Duration::from_millis(1));
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    assert_eq!(result.unwrap().threads().len(), 1);
}

// ---------------------------------------------------------------------------
// BadRpc detection -- every reply handler must surface MsaccClientError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323 and rpcify_exception/1 lines
// 540-563). Without first-check detection, a {badrpc, nodedown} tuple would
// decode as UnexpectedReply -- discarding the typed reason.
// ---------------------------------------------------------------------------

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn exit_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("EXIT"), reason])
}

#[test]
fn available_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::BadRpc {
                call: "msacc:available",
                ..
            }
        ),
        "expected BadRpc for available/nodedown, got {err:?}"
    );
}

#[test]
fn available_badrpc_exit_system_limit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let reply = badrpc(reason.clone());
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.available().unwrap_err();
    let MsaccClientError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(*got, reason);
}

#[test]
fn sample_start_badrpc_timeout_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("timeout"));
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::BadRpc {
                call: "msacc:start",
                ..
            }
        ),
        "expected BadRpc for sample/start/timeout, got {err:?}"
    );
}

#[test]
fn sample_stats_badrpc_surfaces_bad_rpc() {
    // start/1 succeeds (returns true), then stats/0 returns a badrpc envelope.
    // Verifies that the badrpc check on the stats leg of sample() fires before
    // attempting shape-level decoding of the list reply.
    let start_reply = atom_term("true");
    let stats_reply = badrpc(atom_term("nodedown"));
    let (mut live, _sent) = build_live(vec![start_reply, stats_reply]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::BadRpc {
                call: "msacc:stats",
                ..
            }
        ),
        "expected BadRpc on stats leg of sample, got {err:?}"
    );
}

#[test]
fn stats_badrpc_exit_badarg_surfaces_bad_rpc() {
    // msacc:stats/0 crashes with {badarg, [...]} when microstate accounting
    // was disabled at boot (msacc.erl:314-318); rpc:call/4 wraps the EXIT
    // as {badrpc, {'EXIT', {badarg, [...]}}}.
    let stack = Term::Nil; // abbreviated stack trace
    let badarg = Term::Tuple(vec![atom_term("badarg"), stack]);
    let reason = exit_tuple(badarg);
    let reply = badrpc(reason.clone());
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::BadRpc {
                call: "msacc:stats",
                ..
            }
        ),
        "expected BadRpc for stats/badrpc/badarg, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate the connection (BG 5)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    // First stats() call gets a malformed list -> Decode.
    // Second stats() call gets a valid list -> Ok.
    let bad_thread = Term::SmallInteger(99);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let good = valid_msacc_data_list();
    let (mut live, _sent) = build_live(vec![bad_list, good]);

    let first = live.stats();
    assert!(
        matches!(first, Err(MsaccClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.stats();
    assert!(
        second.is_ok(),
        "second call on same MsaccClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// RpcTimeout path coverage
// ---------------------------------------------------------------------------
//
// Each query method (`available`, `stats`, `sample`) reaches `RpcTimeout`
// through `BlockingClient::run_rpc` / `run_rpc_with_timeout` when the
// adapter receives the send but no matching reply arrives before the
// deadline. The mock adapter built from an empty replies queue produces
// exactly that shape: `send` succeeds, `recv` blocks until the per-call
// timeout fires. Pair with `set_rpc_timeout(1ms)` so each test costs only
// the deadline.

#[test]
fn available_short_deadline_times_out() {
    let (mut live, _sent) = build_live(vec![]); // No reply queued.
    live.set_rpc_timeout(Duration::from_millis(1));
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::RpcTimeout {
                call: "msacc:available"
            }
        ),
        "expected RpcTimeout for available, got {err:?}"
    );
}

#[test]
fn stats_short_deadline_times_out() {
    let (mut live, _sent) = build_live(vec![]); // No reply queued.
    live.set_rpc_timeout(Duration::from_millis(1));
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccClientError::RpcTimeout {
                call: "msacc:stats"
            }
        ),
        "expected RpcTimeout for stats, got {err:?}"
    );
}

// `sample` is not exercised here: it uses `run_rpc_with_timeout` with the
// computed `sample_start_timeout(window)` deadline that ignores
// `set_rpc_timeout`, so any RpcTimeout test on the sample path would
// wait the full `DEFAULT_RPC_TIMEOUT + window`. The RpcTimeout shape is
// covered by `available` / `stats` above; the sample arithmetic itself
// is verified in `window_timeout.rs` without real-time elapsing.
