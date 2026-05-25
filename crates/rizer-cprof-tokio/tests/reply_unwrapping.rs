//! Reply-shape unwrapping tests for the async cprof client.
//!
//! Mirrors `rizer-cprof-blocking/tests/reply_unwrapping.rs` and
//! `tests/lifecycle.rs` with async shapes. Uses `MockAsyncAdapter` to
//! exercise the encode -> AsyncClient -> decode path end-to-end.
//!
//! What stays here:
//! - `start` returns integer -> `Ok(count)`.
//! - `start` returns non-integer -> `UnexpectedReply`.
//! - `start` returns `{badrpc, _}` -> `BadRpc`.
//! - `stop` returns integer -> `Ok(count)`.
//! - `restart` returns integer -> `Ok(count)`.
//! - `analyse` returns valid `{AllCallCount, ModList}` -> `CprofAnalysis`.
//! - `analyse` returns non-tuple -> `UnexpectedReply`.
//! - `analyse` returns `{badrpc, _}` -> `BadRpc`.
//! - `sample` happy flow: start(count) + sleep(ok) + analyse + stop(count).
//! - `sample` with zero duration -> `InvalidWindow` (no RPC sent).
//! - `sample` sleep returns `{badrpc, _}` -> `BadRpc`.
//! - `NodeDown` (adapter send error drains wakers with Status::Unknown).

use std::time::Duration;

use rizer_cprof_tokio::{CprofScope, CprofTokioClient, CprofTokioClientError};
use rizer_etf::Term;
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn build_live(replies: Vec<Term>) -> CprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> CprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Build a minimal valid `{AllCallCount, ModList}` analyse reply.
fn valid_analyse_reply() -> Term {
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

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

// ---------------------------------------------------------------------------
// start/* reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_small_integer_reply_returns_count() {
    let live = build_live(vec![Term::SmallInteger(42)]);
    let result = live.start(&CprofScope::All).await;
    assert!(matches!(result, Ok(42)), "expected Ok(42), got {result:?}");
}

#[tokio::test]
async fn start_integer_reply_returns_count() {
    let live = build_live(vec![Term::Integer(1000)]);
    let result = live.start(&CprofScope::Module(atom("lists"))).await;
    assert!(
        matches!(result, Ok(1000)),
        "expected Ok(1000), got {result:?}"
    );
}

#[tokio::test]
async fn start_atom_reply_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn start_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nonode@nohost"))]);
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:start/0",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stop/0 and restart/0
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_returns_count() {
    let live = build_live(vec![Term::SmallInteger(7)]);
    let result = live.stop().await;
    assert!(matches!(result, Ok(7)), "expected Ok(7), got {result:?}");
}

#[tokio::test]
async fn restart_returns_count() {
    let live = build_live(vec![Term::SmallInteger(5)]);
    let result = live.restart().await;
    assert!(matches!(result, Ok(5)), "expected Ok(5), got {result:?}");
}

// ---------------------------------------------------------------------------
// analyse/* reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn analyse_valid_all_call_count_reply_returns_analysis() {
    let live = build_live(vec![valid_analyse_reply()]);
    let result = live.analyse().await;
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
}

#[tokio::test]
async fn analyse_atom_reply_is_unexpected() {
    let live = build_live(vec![atom_term("nope")]);
    let err = live.analyse().await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.analyse().await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_limit_valid_reply_returns_analysis() {
    let live = build_live(vec![valid_analyse_reply()]);
    let result = live.analyse_limit(1).await;
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
}

#[tokio::test]
async fn analyse_module_valid_reply_returns_analysis() {
    // Single-module reply: {Mod, ModCallCount, FuncList}
    let mfa = Term::Tuple(vec![
        atom_term("lists"),
        atom_term("sort"),
        Term::SmallInteger(1),
    ]);
    let func_entry = Term::Tuple(vec![mfa, Term::SmallInteger(1)]);
    let func_list = Term::List {
        elements: vec![func_entry],
        tail: Box::new(Term::Nil),
    };
    let mod_reply = Term::Tuple(vec![atom_term("lists"), Term::SmallInteger(1), func_list]);
    let live = build_live(vec![mod_reply]);
    let result = live.analyse_module(&atom("lists"), 1).await;
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
}

// ---------------------------------------------------------------------------
// sample sugar
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_zero_duration_returns_invalid_window() {
    let live = build_live(vec![]);
    let err = live
        .sample(&CprofScope::All, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
}

#[tokio::test]
async fn sample_happy_path_returns_analysis() {
    // start(1) + sleep(ok) + analyse + stop(1)
    let replies = vec![
        Term::SmallInteger(1), // start
        atom_term("ok"),       // timer:sleep
        valid_analyse_reply(), // analyse
        Term::SmallInteger(1), // stop
    ];
    let live = build_live(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
}

#[tokio::test]
async fn sample_sleep_badrpc_surfaces_as_badrpc() {
    // start(1) + sleep({badrpc,_}) + stop(0)
    let replies = vec![
        Term::SmallInteger(1),        // start
        badrpc(atom_term("timeout")), // timer:sleep -> badrpc
        Term::SmallInteger(0),        // stop (cleanup)
    ];
    let live = build_live(replies);
    let err = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected BadRpc for sleep, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown path (async adapter send error drains wakers)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failing_adapter_surfaces_as_node_down() {
    // In the async tier, adapter errors drain all pending wakers with
    // Status::Unknown, so they surface as NodeDown (not Adapter).
    let live = build_failing_live();
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::NodeDown { .. }),
        "expected NodeDown from failing adapter, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// peer() accessor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn peer_roundtrip() {
    let live = build_live(vec![]);
    let _ = live.peer(); // must not panic
}
