//! Reply-shape unwrapping tests for the async cprof client.
//!
//! Mirrors `erly-cprof-blocking/tests/reply_unwrapping.rs` and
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
//! - `analyse_limit` and `analyse_module` preserve error labels.
//! - `sample` happy flow: start(count) + sleep(ok) + analyse + stop(count).
//! - `sample` with zero duration -> `InvalidWindow` (no RPC sent).
//! - `sample` sleep returns `{badrpc, _}` -> `BadRpc`.
//! - `NodeDown` (adapter send error drains wakers with Status::Unknown).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_cprof_tokio::{CprofScope, CprofTokioClient, CprofTokioClientError};
use erly_erldist::DistMessage;
use erly_etf::{BigInt, Sign, Term};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn build_live(replies: Vec<Term>) -> CprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_live_with_sent(
    replies: Vec<Term>,
) -> (
    CprofTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let client = CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (client, sent)
}

fn build_failing_live() -> CprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Extract the `(module, function)` pair from a RegSend RPC envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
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
    let result = live.start(&CprofScope::Module(Atom::known("lists"))).await;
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
// scoped stop/* and restart/* -- same integer-count shape as start/*
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_scoped_integer_reply_returns_count() {
    let live = build_live(vec![Term::SmallInteger(7)]);
    let result = live
        .stop_scoped(&CprofScope::Module(Atom::known("lists")))
        .await;
    assert!(matches!(result, Ok(7)), "expected Ok(7), got {result:?}");
}

#[tokio::test]
async fn stop_scoped_module_scope_label_is_stop_arity_1() {
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .stop_scoped(&CprofScope::Module(Atom::known("lists")))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:stop/1",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:stop/1, got {err:?}"
    );
}

#[tokio::test]
async fn stop_scoped_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nonode@nohost"))]);
    let err = live
        .stop_scoped(&CprofScope::Function(
            Atom::known("lists"),
            Atom::known("sort"),
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:stop/2",
                ..
            }
        ),
        "expected BadRpc for cprof:stop/2, got {err:?}"
    );
}

#[tokio::test]
async fn restart_scoped_integer_reply_returns_count() {
    let live = build_live(vec![Term::SmallInteger(5)]);
    let result = live
        .restart_scoped(&CprofScope::Module(Atom::known("lists")))
        .await;
    assert!(matches!(result, Ok(5)), "expected Ok(5), got {result:?}");
}

#[tokio::test]
async fn restart_scoped_mfa_scope_label_is_restart_arity_3() {
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .restart_scoped(&CprofScope::Mfa(
            Atom::known("lists"),
            Atom::known("sort"),
            2,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:restart/3",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:restart/3, got {err:?}"
    );
}

/// Scoped stop/restart envelopes target the correct BIF on the wire.
#[tokio::test]
async fn scoped_stop_restart_target_cprof_on_the_wire() {
    let (live, sent) = build_live_with_sent(vec![Term::SmallInteger(0), Term::SmallInteger(0)]);
    live.stop_scoped(&CprofScope::Module(Atom::known("lists")))
        .await
        .expect("stop_scoped");
    live.restart_scoped(&CprofScope::Module(Atom::known("lists")))
        .await
        .expect("restart_scoped");
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 2, "two envelopes should be sent");
    assert_eq!(
        extract_call_target(&msgs[0]),
        ("cprof".into(), "stop".into())
    );
    assert_eq!(
        extract_call_target(&msgs[1]),
        ("cprof".into(), "restart".into())
    );
}

// ---------------------------------------------------------------------------
// pause/* -- same integer-count shape as start/*
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pause_small_integer_reply_returns_count() {
    let live = build_live(vec![Term::SmallInteger(42)]);
    let result = live.pause(&CprofScope::All).await;
    assert!(matches!(result, Ok(42)), "expected Ok(42), got {result:?}");
}

#[tokio::test]
async fn pause_atom_reply_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live.pause(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:pause/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn pause_module_scope_label_is_pause_arity_1() {
    // A Module-scoped pause maps to cprof:pause/1; the error label must
    // carry that arity.
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .pause(&CprofScope::Module(Atom::known("lists")))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:pause/1",
                ..
            }
        ),
        "expected UnexpectedReply for cprof:pause/1, got {err:?}"
    );
}

#[tokio::test]
async fn pause_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nonode@nohost"))]);
    let err = live.pause(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:pause/0",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

/// A pause envelope targets the `cprof:pause` BIF on the wire.
#[tokio::test]
async fn pause_targets_cprof_pause_on_the_wire() {
    let (live, sent) = build_live_with_sent(vec![Term::SmallInteger(0)]);
    live.pause(&CprofScope::All).await.expect("pause");
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1, "one envelope should be sent");
    let (m, f) = extract_call_target(&msgs[0]);
    assert_eq!((m.as_str(), f.as_str()), ("cprof", "pause"));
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
async fn analyse_limit_list_reply_is_unexpected() {
    let bad = Term::List {
        elements: vec![atom_term("foo")],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![bad]);
    let err = live.analyse_limit(1).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:analyse/1",
                ..
            }
        ),
        "expected UnexpectedReply for analyse_limit, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_limit_malformed_tuple_yields_decode_error() {
    let bad = Term::Tuple(vec![Term::SmallInteger(1), atom_term("notalist")]);
    let live = build_live(vec![bad]);
    let err = live.analyse_limit(1).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::Decode {
                call: "cprof:analyse/1",
                ..
            }
        ),
        "expected Decode for analyse_limit, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_limit_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live.analyse_limit(1).await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:analyse/1",
                ..
            }
        ),
        "expected BadRpc for analyse_limit, got {err:?}"
    );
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
    let result = live.analyse_module(&Atom::known("lists"), 1).await;
    assert!(result.is_ok(), "expected Ok(CprofAnalysis), got {result:?}");
}

#[tokio::test]
async fn analyse_module_list_reply_is_unexpected() {
    let bad = Term::List {
        elements: vec![atom_term("foo")],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![bad]);
    let err = live
        .analyse_module(&Atom::known("lists"), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected UnexpectedReply for analyse_module, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_module_malformed_tuple_yields_decode_error() {
    let bad = Term::Tuple(vec![Term::SmallInteger(1), atom_term("notalist")]);
    let live = build_live(vec![bad]);
    let err = live
        .analyse_module(&Atom::known("lists"), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::Decode {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected Decode for analyse_module, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_module_badrpc_surfaces_as_badrpc() {
    let live = build_live(vec![badrpc(atom_term("timeout"))]);
    let err = live
        .analyse_module(&Atom::known("lists"), 1)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::BadRpc {
                call: "cprof:analyse/2",
                ..
            }
        ),
        "expected BadRpc for analyse_module, got {err:?}"
    );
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
    let (live, sent) = build_live_with_sent(replies);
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
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 sends (start + sleep + cleanup stop), got {}",
        messages.len()
    );
    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(
        (m2.as_str(), f2.as_str()),
        ("cprof", "stop"),
        "third send must be cleanup cprof:stop"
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

// ---------------------------------------------------------------------------
// Additional reply-shape tests (blocking-sibling parity)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("error"), atom_term("noproc")]);
    let live = build_live(vec![bad]);
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for tuple start reply, got {err:?}"
    );
}

#[tokio::test]
async fn stop_atom_reply_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live.stop().await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::UnexpectedReply {
                call: "cprof:stop/0",
                ..
            }
        ),
        "expected UnexpectedReply for atom stop reply, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_list_reply_is_unexpected() {
    // analyse/* returns tuples, not lists.
    let bad = Term::List {
        elements: vec![atom_term("foo")],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![bad]);
    let err = live.analyse().await.unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for list analyse reply, got {err:?}"
    );
}

#[tokio::test]
async fn analyse_malformed_tuple_yields_decode_error() {
    // A 2-tuple whose second element is not a list: parse_term will reject it.
    let bad = Term::Tuple(vec![Term::SmallInteger(1), atom_term("notalist")]);
    let live = build_live(vec![bad]);
    let err = live.analyse().await.unwrap_err();
    assert!(
        matches!(
            err,
            CprofTokioClientError::Decode {
                call: "cprof:analyse/0",
                ..
            }
        ),
        "expected Decode error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BigInt extract_count paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_positive_bigint_reply_returns_count() {
    // BigInt with 2 digits: 0x01 0x02 in little-endian = 0x0201 = 513.
    let bi = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x01, 0x02],
    });
    let live = build_live(vec![bi]);
    let result = live.start(&CprofScope::All).await;
    assert!(
        matches!(result, Ok(513)),
        "expected Ok(513) from 2-digit BigInt, got {result:?}"
    );
}

#[tokio::test]
async fn start_negative_bigint_reply_is_unexpected() {
    let bi = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0x01],
    });
    let live = build_live(vec![bi]);
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for negative BigInt, got {err:?}"
    );
}

#[tokio::test]
async fn start_bigint_overflow_reply_is_unexpected() {
    // 9 digits exceeds the u64 capacity (8 bytes).
    let bi = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09],
    });
    let live = build_live(vec![bi]);
    let err = live.start(&CprofScope::All).await.unwrap_err();
    assert!(
        matches!(err, CprofTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for overflowing BigInt, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Connection-usable after decode error
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decode_error_does_not_invalidate_connection() {
    // First analyse: malformed tuple -> Decode.
    // Second start: -> Ok.
    let bad = Term::Tuple(vec![Term::SmallInteger(0), atom_term("notalist")]);
    let replies = vec![bad, Term::SmallInteger(0)];
    let live = build_live(replies);

    let first = live.analyse().await;
    assert!(
        matches!(first, Err(CprofTokioClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.start(&CprofScope::All).await;
    assert!(
        second.is_ok(),
        "second call on same CprofTokioClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() cleanup: stop attempted on various post-start failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_start_atom_reply_attempts_cleanup_stop() {
    // Start returns a non-integer atom -> extract_count rejects -> cleanup stop sent.
    let replies = vec![
        atom_term("bad_start"), // start reply -> UnexpectedReply
        Term::SmallInteger(0),  // cprof:stop cleanup
    ];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 sends (start + cleanup stop), got {}",
        messages.len()
    );
    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(
        (m1.as_str(), f1.as_str()),
        ("cprof", "stop"),
        "second send must be the cleanup cprof:stop attempt"
    );
}

#[tokio::test]
async fn sample_start_tuple_reply_attempts_cleanup_stop() {
    // Start returns a non-integer tuple -> extract_count rejects -> cleanup stop sent.
    let bad = Term::Tuple(vec![atom_term("error"), atom_term("noproc")]);
    let replies = vec![bad, Term::SmallInteger(0)];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 sends (start + cleanup stop), got {}",
        messages.len()
    );
    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(
        (m1.as_str(), f1.as_str()),
        ("cprof", "stop"),
        "second send must be cleanup cprof:stop"
    );
}

#[tokio::test]
async fn sample_start_badrpc_reply_attempts_cleanup_stop() {
    // Start returns {badrpc, _} -> BadRpc from extract_count -> cleanup stop sent.
    let replies = vec![
        badrpc(atom_term("nodedown")), // start -> BadRpc
        Term::SmallInteger(0),         // cleanup stop
    ];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(
            result,
            Err(CprofTokioClientError::BadRpc {
                call: "cprof:start/0",
                ..
            })
        ),
        "expected BadRpc for cprof:start/0, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 sends (start + cleanup stop), got {}",
        messages.len()
    );
    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(
        (m1.as_str(), f1.as_str()),
        ("cprof", "stop"),
        "second send must be cleanup cprof:stop"
    );
}

#[tokio::test]
async fn sample_analyse_decode_error_still_attempts_stop() {
    // Start ok, sleep ok, analyse returns malformed tuple -> Decode.
    // stop is still attempted after sample_after_start returns.
    let bad_analyse = Term::Tuple(vec![Term::SmallInteger(0), atom_term("notalist")]);
    let replies = vec![
        Term::SmallInteger(1), // start
        atom_term("ok"),       // timer:sleep
        bad_analyse,           // analyse -> Decode
        Term::SmallInteger(1), // stop (always attempted)
    ];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::Decode { .. })),
        "expected Decode error, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 sends (start + sleep + analyse + stop), got {}",
        messages.len()
    );
    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(
        (m3.as_str(), f3.as_str()),
        ("cprof", "stop"),
        "fourth send must be cleanup cprof:stop"
    );
}

#[tokio::test]
async fn sample_analyse_unexpected_reply_still_attempts_stop() {
    // Start ok, sleep ok, analyse returns a non-tuple atom -> UnexpectedReply.
    // stop is still attempted.
    let replies = vec![
        Term::SmallInteger(1), // start
        atom_term("ok"),       // timer:sleep
        atom_term("bad"),      // analyse -> UnexpectedReply
        Term::SmallInteger(1), // stop (always attempted)
    ];
    let (live, sent) = build_live_with_sent(replies);
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 sends (start + sleep + analyse + stop), got {}",
        messages.len()
    );
    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(
        (m3.as_str(), f3.as_str()),
        ("cprof", "stop"),
        "fourth send must be cleanup cprof:stop"
    );
}

// ---------------------------------------------------------------------------
// sample() cleanup: NodeDown from start triggers cleanup stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_rpc_timeout_on_start_attempts_cleanup_stop() {
    // A timeout means the start request was sent and the driver is still
    // alive, so the cleanup stop attempt is observable as a second send.
    let (live, sent) = build_live_with_sent(vec![]);
    let mut live = live;
    live.set_rpc_timeout(Duration::ZERO);

    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::RpcTimeout { .. })),
        "expected RpcTimeout from start, got {result:?}"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 sends (start + cleanup stop), got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("cprof", "start"));

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(
        (m1.as_str(), f1.as_str()),
        ("cprof", "stop"),
        "second send must be cleanup cprof:stop"
    );
}

#[tokio::test]
async fn sample_node_down_on_start_surfaces_closed_start() {
    // In the async tier, a NodeDown from start means the message was sent.
    // The driver exits when it observes Closed, so a cleanup stop attempt
    // cannot cross the closed driver. The observable contract is that start
    // was sent and NodeDown is returned.
    let (adapter, sent) = MockAsyncAdapter::dropping_after_send();
    let mut live = CprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::from_millis(100));
    let result = live
        .sample(&CprofScope::All, Duration::from_millis(1))
        .await;
    assert!(
        matches!(result, Err(CprofTokioClientError::NodeDown { .. })),
        "expected NodeDown from start, got {result:?}"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "only the start send can cross before the driver closes"
    );
    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(
        (m0.as_str(), f0.as_str()),
        ("cprof", "start"),
        "first send must be cprof:start"
    );
}
