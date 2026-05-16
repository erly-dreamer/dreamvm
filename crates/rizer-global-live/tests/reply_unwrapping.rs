//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end for
//! the two reply shapes: name list and pid-or-undefined. Per-decoder
//! edge cases live in `rizer-global`'s `tests/decoding.rs`; the drive-loop
//! reentrancy and decode-error-recovery guarantees live in
//! `tests/lifecycle.rs`. What stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The `undefined`-atom `whereis_name` case (Ok(None)).
//! - The four live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, `NodeDown`, and `RpcEncode`.

use rizer_etf::Term;
use rizer_otp_harness::mock::{
    MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{NodeName, Pid};

use rizer_global_live::{GlobalLive, GlobalLiveError};

fn build_live(replies: Vec<Term>) -> GlobalLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    GlobalLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> GlobalLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    GlobalLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `registered_names` with an empty reply returns an empty Vec.
#[test]
fn registered_names_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let names = live.registered_names().expect("registered_names");
    assert!(names.is_empty());
}

/// `registered_names` with a non-empty name list returns all names.
#[test]
fn registered_names_non_empty_reply_returns_names() {
    let reply = proper_list(vec![atom_term("my_server"), atom_term("other_server")]);
    let mut live = build_live(vec![reply]);
    let names = live.registered_names().expect("registered_names");
    assert_eq!(names.len(), 2);
    assert_eq!(names[0], atom_term("my_server"));
    assert_eq!(names[1], atom_term("other_server"));
}

/// `registered_names` with a tuple name returns it verbatim.
#[test]
fn registered_names_tuple_name_returned_verbatim() {
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let reply = proper_list(vec![tuple_name.clone()]);
    let mut live = build_live(vec![reply]);
    let names = live.registered_names().expect("registered_names");
    assert_eq!(names.len(), 1);
    assert_eq!(names[0], tuple_name);
}

/// `whereis_name` with a pid reply returns `Some(pid)`.
#[test]
fn whereis_name_pid_reply_returns_some_pid() {
    let pid = make_pid();
    let reply = Term::Pid(pid.clone());
    let mut live = build_live(vec![reply]);
    let result = live
        .whereis_name(atom_term("my_server"))
        .expect("whereis_name");
    assert_eq!(result, Some(pid));
}

/// `whereis_name` with `undefined` atom reply returns `None`.
#[test]
fn whereis_name_undefined_reply_returns_none() {
    let reply = atom_term("undefined");
    let mut live = build_live(vec![reply]);
    let result = live
        .whereis_name(atom_term("no_such_name"))
        .expect("whereis_name");
    assert!(result.is_none());
}

/// `whereis_name` with a tuple name argument encodes correctly.
#[test]
fn whereis_name_with_tuple_name_argument() {
    let reply = atom_term("undefined");
    let mut live = build_live(vec![reply]);
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let result = live.whereis_name(tuple_name).expect("whereis_name");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `registered_names` with a non-list reply surfaces as `UnexpectedReply`.
#[test]
fn registered_names_non_list_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.registered_names().unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `whereis_name` with a non-pid/non-undefined reply surfaces as
/// `UnexpectedReply`.
#[test]
fn whereis_name_bad_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.whereis_name(atom_term("x")).unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `whereis_name` with a non-undefined atom surfaces as `UnexpectedReply`.
#[test]
fn whereis_name_other_atom_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.whereis_name(atom_term("x")).unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.registered_names().unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: slow test -- skip by default; only run when --ignored.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    let err = live.registered_names().unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = GlobalLiveError::NodeDown {
        call: "global:registered_names",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("global:registered_names"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcEncode`: `LocalCaller { creation: 0 }` makes `Rpc::new` fail.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller, false);
    let rpc_err = result.unwrap_err();
    let wrapped: GlobalLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, GlobalLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}
