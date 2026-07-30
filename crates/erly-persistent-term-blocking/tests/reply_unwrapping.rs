//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end for
//! the six BIF reply shapes. Per-decoder edge cases live in
//! `erly-persistent-term`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What stays
//! here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The `get/1` absent case: `{badrpc, {'EXIT', {badarg, _}}}` -> `Ok(None)`.
//! - The three live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.

use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list};

use erly_persistent_term_blocking::{
    PersistentTermClient, PersistentTermClientError, PersistentTermInfo,
};

fn build_live(replies: Vec<Term>) -> PersistentTermClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    PersistentTermClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> PersistentTermClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    PersistentTermClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
#[test]
fn get_all_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let result = live.get_all().expect("get_all");
    assert!(result.is_empty());
}

/// `get_all` with a single entry decodes correctly.
#[test]
fn get_all_single_entry_decodes() {
    let key = atom_term("my_key");
    let value = Term::SmallInteger(42);
    let entry = Term::Tuple(vec![key.clone(), value.clone()]);
    let reply = proper_list(vec![entry]);
    let mut live = build_live(vec![reply]);
    let result = live.get_all().expect("get_all");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].0, key);
    assert_eq!(result[0].1, value);
}

/// `info` returns the correct `PersistentTermInfo`.
#[test]
fn info_returns_info_struct() {
    let reply = Term::Map(vec![
        (atom_term("count"), Term::SmallInteger(5)),
        (atom_term("memory"), Term::SmallInteger(128)),
    ]);
    let mut live = build_live(vec![reply]);
    let info = live.info().expect("info");
    assert_eq!(
        info,
        PersistentTermInfo {
            count: 5,
            memory: 128
        }
    );
}

/// `get/1` present: value term returned as `Some`.
#[test]
fn get_present_returns_some() {
    let value = atom_term("stored_value");
    let mut live = build_live(vec![value.clone()]);
    let result = live.get(atom_term("my_key")).expect("get");
    assert_eq!(result, Some(value));
}

/// `get/1` absent: badarg EXIT shape -> `Ok(None)`.
#[test]
fn get_absent_badarg_exit_returns_none() {
    let mut live = build_live(vec![badarg_exit_reply()]);
    let result = live.get(atom_term("no_such_key")).expect("get (absent)");
    assert_eq!(result, None, "badarg EXIT shape should decode to None");
}

/// `get_with_default` returns the term unconditionally.
#[test]
fn get_with_default_returns_term() {
    let value = atom_term("returned_value");
    let mut live = build_live(vec![value.clone()]);
    let result = live
        .get_with_default(atom_term("k"), atom_term("fallback"))
        .expect("get_with_default");
    assert_eq!(result, value);
}

/// `put` decodes the `ok` reply to `Ok(())`.
#[test]
fn put_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.put(atom_term("k"), Term::SmallInteger(1))
        .expect("put");
}

/// `put_new` decodes the `ok` reply to `Ok(())`.
#[test]
fn put_new_ok_reply_returns_unit() {
    let mut live = build_live(vec![atom_term("ok")]);
    live.put_new(atom_term("k"), Term::SmallInteger(1))
        .expect("put_new");
}

/// `put_new` preserves existing-key `badarg` as `BadRpc`.
#[test]
fn put_new_badarg_reply_is_bad_rpc() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let mut live = build_live(vec![reply]);
    let err = live
        .put_new(atom_term("k"), Term::SmallInteger(2))
        .unwrap_err();
    assert!(matches!(
        err,
        PersistentTermClientError::BadRpc {
            call: "persistent_term:put_new/2",
            reason: got,
        } if *got == reason
    ));
}

/// `put_new` rejects a malformed non-`ok` reply.
#[test]
fn put_new_malformed_reply_is_unexpected_reply() {
    let mut live = build_live(vec![atom_term("error")]);
    let err = live
        .put_new(atom_term("k"), Term::SmallInteger(1))
        .unwrap_err();
    assert!(matches!(
        err,
        PersistentTermClientError::UnexpectedReply {
            call: "persistent_term:put_new/2",
            ..
        }
    ));
}

/// `erase` of a present key decodes `true` to `Ok(true)`.
#[test]
fn erase_present_returns_true() {
    let mut live = build_live(vec![atom_term("true")]);
    let removed = live.erase(atom_term("k")).expect("erase");
    assert!(removed);
}

/// `erase` of an absent key decodes `false` to `Ok(false)`.
#[test]
fn erase_absent_returns_false() {
    let mut live = build_live(vec![atom_term("false")]);
    let removed = live.erase(atom_term("no_such_key")).expect("erase");
    assert!(!removed);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `get_all` with a non-list, non-badrpc reply surfaces as `UnexpectedReply`.
#[test]
fn get_all_non_list_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("some_tag"), atom_term("value")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_all().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_all` with a `{badrpc, nodedown}` reply surfaces as `BadRpc`.
#[test]
fn get_all_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_all().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// `info` with a non-map reply surfaces as `UnexpectedReply`.
#[test]
fn info_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.info().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `info` missing `count` key surfaces as `MissingInfoKey`.
#[test]
fn info_missing_count_key_is_missing_info_key() {
    let reply = Term::Map(vec![(atom_term("memory"), Term::SmallInteger(64))]);
    let mut live = build_live(vec![reply]);
    let err = live.info().unwrap_err();
    assert!(
        matches!(
            err,
            PersistentTermClientError::MissingInfoKey { key: "count", .. }
        ),
        "expected MissingInfoKey(count), got {err:?}"
    );
}

/// `get/1` with a `{badrpc, nodedown}` shape surfaces as `BadRpc`.
///
/// Previously this passed through as `Some({badrpc, nodedown})` (silent
/// fabrication). Now the codec surfaces it as a typed `BadRpc` error so
/// callers can distinguish remote crashes from legitimate values.
#[test]
fn get_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.get(atom_term("k")).unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.get_all().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.get_all().unwrap_err();
    assert!(
        matches!(err, PersistentTermClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = PersistentTermClientError::NodeDown {
        call: "persistent_term:get/0",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("persistent_term:get/0"),
        "NodeDown should display the call name: {msg}"
    );
}
