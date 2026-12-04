use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_etf::Term;
use erly_inspect::msacc::tokio::{MsaccTokioClient, MsaccTokioClientError};

fn atom_term(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}

fn build_live(replies: Vec<Term>) -> MsaccTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    MsaccTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> MsaccTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    MsaccTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Build a minimal valid msacc_data list with one scheduler thread.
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

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// Build a finite ETF float term for Stats-family percentage rows.
fn stats_float(v: f64) -> Term {
    Term::Float(erly_etf::EtfFloat::try_from(v).expect("finite"))
}

fn exit_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("EXIT"), reason])
}

// ---------------------------------------------------------------------------
// available() tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn available_true_atom_returns_ok_true() {
    let live = build_live(vec![atom_term("true")]);
    let result = live.available().await;
    assert!(
        matches!(result, Ok(true)),
        "expected Ok(true), got {result:?}"
    );
}

#[tokio::test]
async fn available_false_atom_returns_ok_false() {
    let live = build_live(vec![atom_term("false")]);
    let result = live.available().await;
    assert!(
        matches!(result, Ok(false)),
        "expected Ok(false), got {result:?}"
    );
}

#[tokio::test]
async fn available_integer_reply_is_unexpected() {
    let live = build_live(vec![Term::SmallInteger(1)]);
    let err = live.available().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn available_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("nope")]);
    let live = build_live(vec![bad]);
    let err = live.available().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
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

#[tokio::test]
async fn sample_start_not_true_yields_unexpected_reply() {
    let live = build_live(vec![atom_term("false")]);
    let err = live.sample(Duration::from_millis(1)).await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start, got {err:?}"
    );
}

#[tokio::test]
async fn sample_start_integer_reply_yields_unexpected_reply() {
    let live = build_live(vec![Term::SmallInteger(0)]);
    let err = live.sample(Duration::from_millis(1)).await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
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

#[tokio::test]
async fn stats_valid_list_decodes_to_msacc_data() {
    let live = build_live(vec![valid_msacc_data_list()]);
    let result = live.stats().await;
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    let data = result.unwrap();
    assert_eq!(data.threads().len(), 1);
}

#[tokio::test]
async fn stats_empty_list_decodes_to_zero_thread_msacc_data() {
    let live = build_live(vec![Term::Nil]);
    let result = live.stats().await;
    assert!(result.is_ok(), "expected Ok(MsaccData) for empty list");
    assert_eq!(result.unwrap().threads().len(), 0);
}

#[tokio::test]
async fn stats_malformed_atom_reply_is_unexpected() {
    let live = build_live(vec![atom_term("garbage")]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn stats_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let live = build_live(vec![bad]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for tuple reply, got {err:?}"
    );
}

#[tokio::test]
async fn stats_improper_list_reply_is_unexpected() {
    let improper = Term::List {
        elements: vec![atom_term("scheduler")],
        tail: Box::new(atom_term("not_nil")),
    };
    let live = build_live(vec![improper]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for improper list, got {err:?}"
    );
}

#[tokio::test]
async fn stats_list_with_malformed_thread_map_yields_decode() {
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(42)],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![bad_list]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::Decode {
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
#[tokio::test]
async fn stats_row_without_id_yields_decode() {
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
    let live = build_live(vec![list]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::Decode {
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
#[tokio::test]
async fn stats_family_list_yields_decode_not_data() {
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
    let live = build_live(vec![list]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::Decode {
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

#[tokio::test]
async fn sample_valid_flow_returns_msacc_data() {
    let live = build_live(vec![atom_term("true"), valid_msacc_data_list()]);
    let result = live.sample(Duration::from_millis(1)).await;
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    assert_eq!(result.unwrap().threads().len(), 1);
}

// ---------------------------------------------------------------------------
// BadRpc detection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn available_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let live = build_live(vec![reply]);
    let err = live.available().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::BadRpc {
                call: "msacc:available",
                ..
            }
        ),
        "expected BadRpc for available/nodedown, got {err:?}"
    );
}

#[tokio::test]
async fn available_badrpc_exit_system_limit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let reply = badrpc(reason.clone());
    let live = build_live(vec![reply]);
    let err = live.available().await.unwrap_err();
    let MsaccTokioClientError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(*got, reason);
}

#[tokio::test]
async fn sample_start_badrpc_timeout_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("timeout"));
    let live = build_live(vec![reply]);
    let err = live.sample(Duration::from_millis(1)).await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::BadRpc {
                call: "msacc:start",
                ..
            }
        ),
        "expected BadRpc for sample/start/timeout, got {err:?}"
    );
}

#[tokio::test]
async fn stats_badrpc_exit_badarg_surfaces_bad_rpc() {
    let stack = Term::Nil;
    let badarg = Term::Tuple(vec![atom_term("badarg"), stack]);
    let reason = exit_tuple(badarg);
    let reply = badrpc(reason.clone());
    let live = build_live(vec![reply]);
    let err = live.stats().await.unwrap_err();
    assert!(
        matches!(
            err,
            MsaccTokioClientError::BadRpc {
                call: "msacc:stats",
                ..
            }
        ),
        "expected BadRpc for stats/badrpc/badarg, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Adapter send error surfaces as NodeDown in the async tier
// ---------------------------------------------------------------------------

/// When `send` fails, the driver drains wakers with `Status::Unknown`,
/// which the client receives as `NodeDown`. Different from the blocking
/// path where the typed adapter error returns directly.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.available().await.unwrap_err();
    assert!(
        matches!(err, MsaccTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate the connection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decode_error_does_not_prevent_subsequent_call() {
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(99)],
        tail: Box::new(Term::Nil),
    };
    let good = valid_msacc_data_list();
    let live = build_live(vec![bad_list, good]);

    let first = live.stats().await;
    assert!(
        matches!(first, Err(MsaccTokioClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.stats().await;
    assert!(
        second.is_ok(),
        "second call on same MsaccTokioClient should succeed; got {second:?}"
    );
}

/// The tokio `sample_start_timeout` saturates instead of panicking on a
/// window whose addition to the fixed base overflows `Duration`
/// (mirrors the blocking sibling in `msacc_blocking/window_timeout.rs`).
#[test]
fn sample_start_timeout_saturates_on_overflow() {
    use std::time::Duration;

    use erly_inspect::msacc::tokio::_internals::sample_start_timeout;

    assert_eq!(sample_start_timeout(Duration::MAX), Duration::MAX);
}
