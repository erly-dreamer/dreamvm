//! Reply-unwrapping tests for the async global client.
//!
//! Mirrors `erly-global-blocking/tests/reply_unwrapping.rs` with async shapes.
//! Each test drives the encode -> AsyncClient -> decode path end-to-end using
//! `MockAsyncAdapter`. Per-decoder edge cases live in `erly-global`'s
//! `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - The `undefined`-atom `whereis_name` case (`Ok(None)`).
//! - Malformed reply paths.
//! - The live-only error variants: adapter send error (surfaces as NodeDown
//!   in the async tier), NodeDown display.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{NodeName, Pid};

use erly_global_tokio::{ClosedReason, GlobalClient, GlobalClientError, LockId, LockRetries};

fn atom(s: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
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

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn build_live(replies: Vec<Term>) -> GlobalClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    GlobalClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> GlobalClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    GlobalClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `registered_names` with an empty reply returns an empty Vec.
#[tokio::test]
async fn registered_names_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let names = live.registered_names().await.expect("registered_names");
    assert!(names.is_empty());
}

/// `registered_names` with a non-empty name list returns all names.
#[tokio::test]
async fn registered_names_non_empty_reply_returns_names() {
    let reply = proper_list(vec![atom_term("my_server"), atom_term("other_server")]);
    let live = build_live(vec![reply]);
    let names = live.registered_names().await.expect("registered_names");
    assert_eq!(names.len(), 2);
    assert_eq!(names[0], atom_term("my_server"));
    assert_eq!(names[1], atom_term("other_server"));
}

/// `registered_names` with a tuple name returns it verbatim.
#[tokio::test]
async fn registered_names_tuple_name_returned_verbatim() {
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let reply = proper_list(vec![tuple_name.clone()]);
    let live = build_live(vec![reply]);
    let names = live.registered_names().await.expect("registered_names");
    assert_eq!(names.len(), 1);
    assert_eq!(names[0], tuple_name);
}

/// `whereis_name` with a pid reply returns `Some(pid)`.
#[tokio::test]
async fn whereis_name_pid_reply_returns_some_pid() {
    let pid = make_pid();
    let reply = Term::Pid(pid.clone());
    let live = build_live(vec![reply]);
    let result = live
        .whereis_name(atom_term("my_server"))
        .await
        .expect("whereis_name");
    assert_eq!(result, Some(pid));
}

/// `whereis_name` with `undefined` atom reply returns `None`.
#[tokio::test]
async fn whereis_name_undefined_reply_returns_none() {
    let reply = atom_term("undefined");
    let live = build_live(vec![reply]);
    let result = live
        .whereis_name(atom_term("no_such_name"))
        .await
        .expect("whereis_name");
    assert!(result.is_none());
}

/// `whereis_name` with a tuple name argument encodes correctly.
#[tokio::test]
async fn whereis_name_with_tuple_name_argument() {
    let reply = atom_term("undefined");
    let live = build_live(vec![reply]);
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let result = live.whereis_name(tuple_name).await.expect("whereis_name");
    assert!(result.is_none());
}

/// `register_name` with `yes` decodes to `Ok(true)`.
#[tokio::test]
async fn register_name_yes_reply_returns_true() {
    let live = build_live(vec![atom_term("yes")]);
    let result = live
        .register_name(atom_term("my_name"), make_pid())
        .await
        .expect("register_name");
    assert!(result);
}

/// `register_name` with `no` decodes to `Ok(false)`.
#[tokio::test]
async fn register_name_no_reply_returns_false() {
    let live = build_live(vec![atom_term("no")]);
    let result = live
        .register_name(atom_term("my_name"), make_pid())
        .await
        .expect("register_name");
    assert!(!result);
}

/// `unregister_name` with `ok` decodes to `Ok(())`.
#[tokio::test]
async fn unregister_name_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    live.unregister_name(atom_term("my_name"))
        .await
        .expect("unregister_name");
}

/// `re_register_name` with `yes` decodes to `Ok(())`.
#[tokio::test]
async fn re_register_name_yes_reply_returns_unit() {
    let live = build_live(vec![atom_term("yes")]);
    live.re_register_name(atom_term("my_name"), make_pid())
        .await
        .expect("re_register_name");
}

/// `set_lock` with `true` decodes to `Ok(true)`.
#[tokio::test]
async fn set_lock_true_reply_returns_true() {
    let live = build_live(vec![atom_term("true")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live.set_lock(id).await.expect("set_lock");
    assert!(result);
}

/// `set_lock_nodes` with `false` decodes to `Ok(false)`.
#[tokio::test]
async fn set_lock_nodes_false_reply_returns_false() {
    let live = build_live(vec![atom_term("false")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live
        .set_lock_nodes(id, vec![])
        .await
        .expect("set_lock_nodes");
    assert!(!result);
}

/// `set_lock_retries` with zero retries can return `Ok(false)`.
#[tokio::test]
async fn set_lock_retries_zero_returns_false_when_contested() {
    let live = build_live(vec![atom_term("false")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live
        .set_lock_retries(id, vec![], LockRetries::Finite(0))
        .await
        .expect("set_lock_retries");
    assert!(!result);
}

/// `set_lock_retries` accepts the explicit infinite policy.
#[tokio::test]
async fn set_lock_retries_infinity_returns_true_when_acquired() {
    let live = build_live(vec![atom_term("true")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live
        .set_lock_retries(id, vec![], LockRetries::Infinity)
        .await
        .expect("set_lock_retries");
    assert!(result);
}

/// `del_lock` with `true` decodes to `Ok(())`.
#[tokio::test]
async fn del_lock_true_reply_returns_unit() {
    let live = build_live(vec![atom_term("true")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    live.del_lock(id).await.expect("del_lock");
}

/// `del_lock_nodes` with `true` decodes to `Ok(())`.
#[tokio::test]
async fn del_lock_nodes_true_reply_returns_unit() {
    let live = build_live(vec![atom_term("true")]);
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    live.del_lock_nodes(id, vec![])
        .await
        .expect("del_lock_nodes");
}

/// `sync` with `ok` decodes to `Ok(())`.
#[tokio::test]
async fn sync_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    live.sync().await.expect("sync");
}

/// `sync_nodes` accepts an explicit node subset.
#[tokio::test]
async fn sync_nodes_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let nodes = vec![NodeName::parse("peer@127.0.0.1").expect("valid node")];
    live.sync_nodes(nodes).await.expect("sync_nodes");
}

/// `disconnect` decodes the node list returned by OTP.
#[tokio::test]
async fn disconnect_reply_returns_nodes() {
    let reply = proper_list(vec![atom_term("peer@127.0.0.1")]);
    let live = build_live(vec![reply]);
    let nodes = live.disconnect().await.expect("disconnect");
    assert_eq!(
        nodes,
        vec![NodeName::parse("peer@127.0.0.1").expect("valid node")]
    );
}

/// `info` preserves OTP's private state record as an opaque term.
#[tokio::test]
async fn info_reply_returns_opaque_term() {
    let reply = Term::Tuple(vec![atom_term("state"), Term::SmallInteger(1)]);
    let live = build_live(vec![reply.clone()]);
    assert_eq!(live.info().await.expect("info"), reply);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `registered_names` with a non-list, non-badrpc reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn registered_names_non_list_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let live = build_live(vec![reply]);
    let err = live.registered_names().await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `whereis_name` with a non-pid/non-undefined reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn whereis_name_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(99);
    let live = build_live(vec![reply]);
    let err = live.whereis_name(atom_term("x")).await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `whereis_name` with a non-undefined atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn whereis_name_other_atom_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let live = build_live(vec![reply]);
    let err = live.whereis_name(atom_term("x")).await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `register_name` with a non-yes/no atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn register_name_bad_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("maybe")]);
    let err = live
        .register_name(atom_term("x"), make_pid())
        .await
        .unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `unregister_name` with a non-`ok` atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn unregister_name_bad_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("yes")]);
    let err = live.unregister_name(atom_term("x")).await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `re_register_name` with a non-`yes` atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn re_register_name_bad_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("no")]);
    let err = live
        .re_register_name(atom_term("x"), make_pid())
        .await
        .unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `set_lock` with a non-boolean atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn set_lock_bad_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("maybe")]);
    let id = LockId::new(atom_term("r"), atom_term("me"));
    let err = live.set_lock(id).await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// The arity-3 method preserves its call label on malformed replies.
#[tokio::test]
async fn set_lock_retries_bad_reply_uses_arity_three_call_label() {
    let live = build_live(vec![atom_term("maybe")]);
    let id = LockId::new(atom_term("r"), atom_term("me"));
    let err = live
        .set_lock_retries(id, vec![], LockRetries::Finite(2))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        GlobalClientError::UnexpectedReply {
            call: "global:set_lock/3",
            ..
        }
    ));
}

/// The arity-3 method lifts `{badrpc, Reason}`.
#[tokio::test]
async fn set_lock_retries_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let id = LockId::new(atom_term("r"), atom_term("me"));
    let err = live
        .set_lock_retries(id, vec![], LockRetries::Finite(0))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        GlobalClientError::BadRpc {
            call: "global:set_lock/3",
            ..
        }
    ));
}

/// `del_lock` with a non-`true` atom surfaces as `UnexpectedReply`.
#[tokio::test]
async fn del_lock_bad_reply_is_unexpected_reply() {
    let live = build_live(vec![atom_term("false")]);
    let id = LockId::new(atom_term("r"), atom_term("me"));
    let err = live.del_lock(id).await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `sync` preserves OTP's `{error, Reason}` as `SyncFailed`.
#[tokio::test]
async fn sync_error_reply_is_sync_failed() {
    let reason = Term::Tuple(vec![atom_term("bad_config"), Term::SmallInteger(1)]);
    let reply = Term::Tuple(vec![atom_term("error"), reason.clone()]);
    let live = build_live(vec![reply]);
    let err = live.sync().await.unwrap_err();
    assert!(matches!(
        err,
        GlobalClientError::SyncFailed {
            call: "global:sync/0",
            reason: got,
        } if *got == reason
    ));
}

/// `disconnect` rejects a list entry that is not a node-name atom.
#[tokio::test]
async fn disconnect_bad_node_reply_is_unexpected_reply() {
    let live = build_live(vec![proper_list(vec![Term::SmallInteger(1)])]);
    let err = live.disconnect().await.unwrap_err();
    assert!(matches!(
        err,
        GlobalClientError::UnexpectedReply {
            call: "global:disconnect/0",
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver calls `drain_wakers_closed` which fires
/// `Status::Unknown` on all pending wakers before returning
/// `StepResult::AdapterError`. The client receives `Status::Unknown` on
/// the reply oneshot, which maps to `NodeDown`.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.registered_names().await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers with Unknown), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = GlobalClientError::NodeDown {
        call: "global:registered_names",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("global:registered_names"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn registered_names_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.registered_names().await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
