//! Reply-unwrapping tests for the async pg client.
//!
//! Mirrors `erly-pg-blocking/tests/reply_unwrapping.rs` with async shapes.
//! Each test drives the encode -> AsyncClient -> decode path end-to-end using
//! `MockAsyncAdapter`. Per-decoder edge cases live in `erly-pg`'s
//! `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - Malformed reply paths.
//! - The live-only error variants: adapter send error (surfaces as NodeDown
//!   in the async tier; see note in the test), NodeDown display, RpcTimeout.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Pid;
use std::time::Duration;

use erly_pg_tokio::{ClosedReason, LeaveOutcome, PgClient, PgClientError};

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

fn build_live(replies: Vec<Term>) -> PgClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> PgClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `which_groups` with an empty reply returns an empty Vec.
#[tokio::test]
async fn which_groups_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let groups = live.which_groups(atom("pg")).await.expect("which_groups");
    assert!(groups.is_empty());
}

/// `which_groups` with a non-empty group list returns all groups.
#[tokio::test]
async fn which_groups_non_empty_reply_returns_groups() {
    let reply = proper_list(vec![atom_term("workers"), atom_term("managers")]);
    let live = build_live(vec![reply]);
    let groups = live.which_groups(atom("pg")).await.expect("which_groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], atom_term("workers"));
    assert_eq!(groups[1], atom_term("managers"));
}

/// `get_members` with an empty reply returns an empty Vec.
#[tokio::test]
async fn get_members_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let pids = live
        .get_members(atom("pg"), atom_term("g"))
        .await
        .expect("get_members");
    assert!(pids.is_empty());
}

/// `get_members` with a pid-list reply returns the pids.
#[tokio::test]
async fn get_members_pid_list_reply_returns_pids() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let pids = live
        .get_members(atom("pg"), atom_term("workers"))
        .await
        .expect("get_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `get_local_members` with an empty reply returns an empty Vec.
#[tokio::test]
async fn get_local_members_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let pids = live
        .get_local_members(atom("pg"), atom_term("g"))
        .await
        .expect("get_local_members");
    assert!(pids.is_empty());
}

/// `get_local_members` with a pid-list reply returns the pids.
#[tokio::test]
async fn get_local_members_pid_list_reply_returns_pids() {
    let pid = make_pid();
    let reply = proper_list(vec![Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let pids = live
        .get_local_members(atom("pg"), atom_term("workers"))
        .await
        .expect("get_local_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `join` decodes the `ok` reply to `Ok(())`.
#[tokio::test]
async fn join_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    live.join(
        atom("pg"),
        atom_term("workers"),
        std::iter::once(make_pid()),
    )
    .await
    .expect("join");
}

/// `leave` of a member decodes `ok` to `LeaveOutcome::Left`.
#[tokio::test]
async fn leave_ok_reply_returns_left() {
    let live = build_live(vec![atom_term("ok")]);
    let outcome = live
        .leave(atom("pg"), atom_term("workers"), [make_pid()])
        .await
        .expect("leave");
    assert_eq!(outcome, LeaveOutcome::Left);
}

/// `leave` of a non-member decodes `not_joined` to `LeaveOutcome::NotJoined`.
#[tokio::test]
async fn leave_not_joined_reply_returns_not_joined() {
    let live = build_live(vec![atom_term("not_joined")]);
    let outcome = live
        .leave(
            atom("pg"),
            atom_term("workers"),
            std::iter::once(make_pid()),
        )
        .await
        .expect("leave");
    assert_eq!(outcome, LeaveOutcome::NotJoined);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `which_groups` with a non-list, non-badrpc reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn which_groups_non_list_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let live = build_live(vec![reply]);
    let err = live.which_groups(atom("pg")).await.unwrap_err();
    assert!(
        matches!(err, PgClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_members` with a non-pid element surfaces as `DecodeMember`.
#[tokio::test]
async fn get_members_non_pid_element_is_decode_member() {
    let reply = proper_list(vec![atom_term("not_a_pid")]);
    let live = build_live(vec![reply]);
    let err = live
        .get_members(atom("pg"), atom_term("g"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, PgClientError::DecodeMember { .. }),
        "expected DecodeMember, got {err:?}"
    );
}

/// `get_local_members` with a non-pid element surfaces as `DecodeMember`.
#[tokio::test]
async fn get_local_members_non_pid_element_is_decode_member() {
    let reply = proper_list(vec![Term::SmallInteger(42)]);
    let live = build_live(vec![reply]);
    let err = live
        .get_local_members(atom("pg"), atom_term("g"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, PgClientError::DecodeMember { .. }),
        "expected DecodeMember, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver calls `drain_wakers_closed` which fires
/// `Status::Unknown` on all pending wakers before returning
/// `StepResult::AdapterError`. The client receives `Status::Unknown` on the
/// reply oneshot, which maps to `NodeDown`. Unlike the blocking path (where
/// `run_rpc` calls `send` directly and gets the typed adapter error back),
/// the async path funnels adapter send failures through the node-down waker
/// drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.which_groups(atom("pg")).await.unwrap_err();
    assert!(
        matches!(err, PgClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers with Unknown), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = PgClientError::NodeDown {
        call: "pg:which_groups",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("pg:which_groups"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn which_groups_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.which_groups(atom("pg")).await.unwrap_err();
    assert!(
        matches!(err, PgClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// A call with no reply queued times out through the async drive loop.
#[tokio::test]
async fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]);
    live.set_rpc_timeout(Duration::from_millis(50));

    let err = live.which_groups(atom("pg")).await.unwrap_err();
    assert!(
        matches!(err, PgClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}
