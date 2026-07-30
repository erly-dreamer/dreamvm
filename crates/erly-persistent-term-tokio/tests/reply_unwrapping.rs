//! Reply-unwrapping tests for the async persistent_term client.
//!
//! Mirrors `erly-persistent-term-blocking/tests/reply_unwrapping.rs` with
//! async shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `erly-persistent-term`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests for each BIF.
//! - The `get/1` absent case: `{badrpc, {'EXIT', {badarg, _}}}` -> `Ok(None)`.
//! - The live-only error variants: `NodeDown` (adapter send error in the
//!   async tier drains wakers), `BadRpc`, `UnexpectedReply`.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Atom;

use erly_persistent_term_tokio::{
    ClosedReason, PersistentTermInfo, PersistentTermTokioClient, PersistentTermTokioClientError,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn build_live(replies: Vec<Term>) -> PersistentTermTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    PersistentTermTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> PersistentTermTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    PersistentTermTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Build the `{badrpc, {'EXIT', {badarg, []}}}` shape.
fn badarg_exit_reply() -> Term {
    Term::Tuple(vec![
        atom_term("badrpc"),
        Term::Tuple(vec![
            atom_term("EXIT"),
            Term::Tuple(vec![atom_term("badarg"), Term::Nil]),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `get_all` with an empty reply returns an empty Vec.
#[tokio::test]
async fn get_all_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let result = live.get_all().await.expect("get_all");
    assert!(result.is_empty());
}

/// `get_all` with a single entry decodes correctly.
#[tokio::test]
async fn get_all_single_entry_decodes() {
    let key = atom_term("my_key");
    let value = Term::SmallInteger(42);
    let entry = Term::Tuple(vec![key.clone(), value.clone()]);
    let reply = proper_list(vec![entry]);
    let live = build_live(vec![reply]);
    let result = live.get_all().await.expect("get_all");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].0, key);
    assert_eq!(result[0].1, value);
}

/// `info` returns the correct `PersistentTermInfo`.
#[tokio::test]
async fn info_returns_info_struct() {
    let reply = Term::Map(vec![
        (atom_term("count"), Term::SmallInteger(5)),
        (atom_term("memory"), Term::SmallInteger(128)),
    ]);
    let live = build_live(vec![reply]);
    let info = live.info().await.expect("info");
    assert_eq!(
        info,
        PersistentTermInfo {
            count: 5,
            memory: 128
        }
    );
}

/// `get/1` present: value term returned as `Some`.
#[tokio::test]
async fn get_present_returns_some() {
    let value = atom_term("stored_value");
    let live = build_live(vec![value.clone()]);
    let result = live.get(atom_term("my_key")).await.expect("get");
    assert_eq!(result, Some(value));
}

/// `get/1` absent: badarg EXIT shape -> `Ok(None)`.
#[tokio::test]
async fn get_absent_badarg_exit_returns_none() {
    let live = build_live(vec![badarg_exit_reply()]);
    let result = live
        .get(atom_term("no_such_key"))
        .await
        .expect("get (absent)");
    assert_eq!(result, None, "badarg EXIT shape should decode to None");
}

/// `get_with_default` returns the term unconditionally.
#[tokio::test]
async fn get_with_default_returns_term() {
    let value = atom_term("returned_value");
    let live = build_live(vec![value.clone()]);
    let result = live
        .get_with_default(atom_term("k"), atom_term("fallback"))
        .await
        .expect("get_with_default");
    assert_eq!(result, value);
}

/// `put` decodes the `ok` reply to `Ok(())`.
#[tokio::test]
async fn put_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    live.put(atom_term("k"), Term::SmallInteger(1))
        .await
        .expect("put");
}

/// `put_new` decodes the `ok` reply to `Ok(())`.
#[tokio::test]
async fn put_new_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    live.put_new(atom_term("k"), Term::SmallInteger(1))
        .await
        .expect("put_new");
}

/// `put_new` preserves existing-key `badarg` as `BadRpc`.
#[tokio::test]
async fn put_new_badarg_reply_is_bad_rpc() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let live = build_live(vec![reply]);
    let err = live
        .put_new(atom_term("k"), Term::SmallInteger(2))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        PersistentTermTokioClientError::BadRpc {
            call: "persistent_term:put_new/2",
            reason: got,
        } if *got == reason
    ));
}

/// `put_new` rejects a malformed non-`ok` reply.
#[tokio::test]
async fn put_new_malformed_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .put_new(atom_term("k"), Term::SmallInteger(1))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        PersistentTermTokioClientError::UnexpectedReply {
            call: "persistent_term:put_new/2",
            ..
        }
    ));
}

/// `erase` of a present key decodes `true` to `Ok(true)`.
#[tokio::test]
async fn erase_present_returns_true() {
    let live = build_live(vec![atom_term("true")]);
    let removed = live.erase(atom_term("k")).await.expect("erase");
    assert!(removed);
}

/// `erase` of an absent key decodes `false` to `Ok(false)`.
#[tokio::test]
async fn erase_absent_returns_false() {
    let live = build_live(vec![atom_term("false")]);
    let removed = live.erase(atom_term("no_such_key")).await.expect("erase");
    assert!(!removed);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `get_all` with a non-list, non-badrpc reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn get_all_non_list_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let live = build_live(vec![reply]);
    let err = live.get_all().await.unwrap_err();
    assert!(
        matches!(err, PersistentTermTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_all` with a `{badrpc, nodedown}` reply surfaces as `BadRpc`.
#[tokio::test]
async fn get_all_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.get_all().await.unwrap_err();
    assert!(
        matches!(err, PersistentTermTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// `info` with a non-map reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn info_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let live = build_live(vec![reply]);
    let err = live.info().await.unwrap_err();
    assert!(
        matches!(err, PersistentTermTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `info` missing `count` key surfaces as `MissingInfoKey`.
#[tokio::test]
async fn info_missing_count_key_is_missing_info_key() {
    let reply = Term::Map(vec![(atom_term("memory"), Term::SmallInteger(64))]);
    let live = build_live(vec![reply]);
    let err = live.info().await.unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermTokioClientError::MissingInfoKey { key: "count", .. }
        ),
        "expected MissingInfoKey(count), got {err:?}"
    );
}

/// `get/1` with a `{badrpc, nodedown}` shape surfaces as `BadRpc`.
#[tokio::test]
async fn get_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.get(atom_term("k")).await.unwrap_err();
    assert!(
        matches!(err, PersistentTermTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver drains wakers with `Status::Unknown`, which
/// the client receives as `NodeDown`. Unlike the blocking path (where the typed
/// adapter error is returned directly), the async path funnels adapter send
/// failures through the node-down waker drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.get_all().await.unwrap_err();
    assert!(
        matches!(err, PersistentTermTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = PersistentTermTokioClientError::NodeDown {
        call: "persistent_term:get/0",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("persistent_term:get/0"),
        "NodeDown should display the call name: {msg}"
    );
}
