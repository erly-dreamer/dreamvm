use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use erly_inspect::global::tokio::{
    ClosedReason, GlobalClient, GlobalClientError, LockId, LockRetries,
};

/// Extract the single argument from a recorded `global:*` RegSend call
/// (`{'$gen_call', From, {call, M, F, Args, Gleader}}`).
fn extract_single_arg(msg: &DistMessage) -> Term {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    match &request[3] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil), "args must be proper");
            assert!(elements.len() == 1, "expected a single argument");
            elements[0].clone()
        }
        other => panic!("expected args list, got {other:?}"),
    }
}

/// Extract the argument list from a recorded `global:*` RegSend call
/// (`{'$gen_call', From, {call, M, F, Args, Gleader}}`).
fn extract_args(msg: &DistMessage) -> Vec<Term> {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected tuple envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request element should be a tuple");
    };
    match &request[3] {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil), "args must be proper");
            elements.clone()
        }
        Term::Nil => vec![],
        other => panic!("expected args list, got {other:?}"),
    }
}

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
///
/// The facade must forward the caller's tuple term to the request
/// builder verbatim: assert the recorded outgoing argument, not just
/// the canned-reply mapping.
#[tokio::test]
async fn whereis_name_with_tuple_name_argument() {
    let reply = atom_term("undefined");
    let (adapter, sent) = MockAsyncAdapter::new(vec![reply]);
    let live = GlobalClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let tuple_name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let result = live
        .whereis_name(tuple_name.clone())
        .await
        .expect("whereis_name");
    assert!(result.is_none());
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1, "whereis_name issues exactly one call");
    assert_eq!(
        extract_single_arg(&msgs[0]),
        tuple_name,
        "the outgoing whereis_name request must carry the caller's tuple name"
    );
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

/// `set_lock_nodes` decodes a canned `false` reply to `Ok(false)`.
///
/// Local decoder check: the `false` wire atom is synthetic. OTP's
/// `set_lock/2` with an empty explicit node list returns `true`
/// immediately without contacting any peer, so a real peer never pairs
/// these operands with `false`; this test only pins the arity-2 client
/// path's `false` projection.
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

/// `set_lock_retries` with `LockRetries::Finite(0)` decodes a canned
/// `false` reply to `Ok(false)`.
///
/// Local decoder check: the `false` wire atom is synthetic for these
/// operands. OTP's `set_lock/3` with an empty node list returns `true`
/// immediately without attempting a lock, so a real peer never pairs an
/// empty node vector with `false`; this test only pins the arity-3
/// client path's `false` projection. Contention is owned by the
/// recorded oracle row and the archived generator's confirmed holder.
#[tokio::test]
async fn set_lock_retries_zero_false_reply_returns_false() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![atom_term("false")]);
    let live = GlobalClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live
        .set_lock_retries(id.clone(), vec![], LockRetries::Finite(0))
        .await
        .expect("set_lock_retries");
    assert!(!result);
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        extract_args(&msgs[0]),
        vec![
            Term::Tuple(vec![atom_term("my_resource"), atom_term("me")]),
            Term::Nil,
            Term::Integer(0),
        ],
        "the outgoing set_lock/3 request must carry the id tuple, empty node list, and 0"
    );
}

/// `set_lock_retries` accepts the explicit infinite policy.
///
/// Local decoder check: with an empty node vector OTP returns `true`
/// without invoking a lock attempt for either admitted retry policy, so
/// this pins the arity-3 client path's mapping of the `infinity` retry
/// term to a `true` reply -- not an actual acquisition, which the
/// archived contention controls own.
#[tokio::test]
async fn set_lock_retries_infinity_true_reply_returns_true() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![atom_term("true")]);
    let live = GlobalClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let id = LockId::new(atom_term("my_resource"), atom_term("me"));
    let result = live
        .set_lock_retries(id.clone(), vec![], LockRetries::Infinity)
        .await
        .expect("set_lock_retries");
    assert!(result);
    let msgs = sent.lock().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        extract_args(&msgs[0]),
        vec![
            Term::Tuple(vec![atom_term("my_resource"), atom_term("me")]),
            Term::Nil,
            atom_term("infinity"),
        ],
        "the outgoing set_lock/3 request must carry the infinity retry term"
    );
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
/// The fatal `enqueue` fails the driver's `issue_call`; the drive loop
/// resolves the connection as node-down (`Rpc::on_disconnect`) and drains
/// the pending waker with `CallOutcome::Closed` carrying the default
/// connection-closed reason (no prior `Closed` event set one). The client
/// maps that outcome to `NodeDown`; a literal `Status::Unknown` reply has
/// a separate client arm with the same variant.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.registered_names().await.unwrap_err();
    assert!(
        matches!(err, GlobalClientError::NodeDown { .. }),
        "expected NodeDown (async: failed send closes the call with the default connection-closed reason), got {err:?}"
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
