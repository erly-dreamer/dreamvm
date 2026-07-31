//! Reply-unwrapping tests for the async net_kernel client.
//!
//! Mirrors `erly-net-kernel-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `erly-net-kernel`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - Malformed reply paths.
//! - The live-only error variants: adapter send error (surfaces as NodeDown
//!   in the async tier; see note in the test), NodeDown display, BadRpc.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};

use erly_net_kernel_tokio::{
    AllowOutcome, AllowedNodes, ClosedReason, DistState, InetOpt, NetKernelClient,
    NetKernelClientError, NetKernelNodeName, NetTicktime, NetTicktimeChange, Pid, SetoptsOutcome,
    StartedKind,
};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    use erly_symbols::Atom;
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap"))
}

fn build_live(replies: Vec<Term>) -> NetKernelClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> NetKernelClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `nodename` returns the bare atom node name as `NetKernelNodeName::Named`.
#[tokio::test]
async fn nodename_returns_named() {
    let reply = atom_term("peer@127.0.0.1");
    let live = build_live(vec![reply]);
    let name = live.nodename().await.expect("nodename");
    match name {
        NetKernelNodeName::Named(a) => assert_eq!(a.as_str(), "peer@127.0.0.1"),
        NetKernelNodeName::Ignored => panic!("expected Named, got Ignored"),
    }
}

/// `nodename` with the `ignored` sentinel returns `NetKernelNodeName::Ignored`.
#[tokio::test]
async fn nodename_ignored_sentinel_returns_ignored() {
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let name = live.nodename().await.expect("nodename ignored");
    assert!(
        matches!(name, NetKernelNodeName::Ignored),
        "expected NetKernelNodeName::Ignored, got {name:?}"
    );
}

/// `get_state` with a full static reply returns a `DistState`.
#[tokio::test]
async fn get_state_returns_dist_state() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let live = build_live(vec![reply]);
    let state: DistState = live.get_state().await.expect("get_state");
    assert_eq!(state.started, StartedKind::Static);
}

/// `get_state` with `#{started => no}` returns a `No` state.
#[tokio::test]
async fn get_state_no_distribution_returns_no_state() {
    let reply = Term::Map(vec![(atom_term("started"), atom_term("no"))]);
    let live = build_live(vec![reply]);
    let state: DistState = live.get_state().await.expect("get_state no");
    assert_eq!(state.started, StartedKind::No);
}

/// `get_net_ticktime` with an integer returns `Seconds(n)`.
#[tokio::test]
async fn get_net_ticktime_returns_seconds() {
    let reply = Term::SmallInteger(60);
    let live = build_live(vec![reply]);
    let ticktime: NetTicktime = live.get_net_ticktime().await.expect("get_net_ticktime");
    assert_eq!(ticktime, NetTicktime::Seconds(60));
}

/// `get_net_ticktime` with `{ongoing_change_to, N}` returns `ChangingTo(N)`.
#[tokio::test]
async fn get_net_ticktime_changing_to_returns_changing() {
    let reply = Term::Tuple(vec![
        atom_term("ongoing_change_to"),
        Term::SmallInteger(120),
    ]);
    let live = build_live(vec![reply]);
    let ticktime: NetTicktime = live
        .get_net_ticktime()
        .await
        .expect("get_net_ticktime changing");
    assert_eq!(ticktime, NetTicktime::ChangingTo(120));
}

/// `get_net_ticktime` with `ignored` returns `Ignored`.
#[tokio::test]
async fn get_net_ticktime_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let ticktime: NetTicktime = live
        .get_net_ticktime()
        .await
        .expect("get_net_ticktime ignored");
    assert_eq!(ticktime, NetTicktime::Ignored);
}

/// `allowed` with `{ok, []}` returns `Open`.
#[tokio::test]
async fn allowed_open_returns_open() {
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().await.expect("allowed open");
    assert!(
        matches!(result, AllowedNodes::Open),
        "expected Open, got {result:?}"
    );
}

/// `allowed` with `{ok, [node()]}` returns `Restricted`.
#[tokio::test]
async fn allowed_restricted_returns_restricted() {
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::List {
            elements: vec![atom_term("peer@host")],
            tail: Box::new(Term::Nil),
        },
    ]);
    let live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().await.expect("allowed restricted");
    match result {
        AllowedNodes::Restricted(nodes) => {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].as_str(), "peer@host");
        }
        other => panic!("expected Restricted, got {other:?}"),
    }
}

/// `allowed` with bare `ignored` returns `Ignored`.
#[tokio::test]
async fn allowed_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().await.expect("allowed ignored");
    assert!(
        matches!(result, AllowedNodes::Ignored),
        "expected Ignored, got {result:?}"
    );
}

/// `dflag_unicode_io` with `true` returns `true`.
#[tokio::test]
async fn dflag_unicode_io_true_returns_true() {
    let reply = atom_term("true");
    let live = build_live(vec![reply]);
    let result = live
        .dflag_unicode_io(make_pid())
        .await
        .expect("dflag_unicode_io");
    assert!(result, "true atom must round-trip to bool true");
}

/// `dflag_unicode_io` with `false` returns `false`.
#[tokio::test]
async fn dflag_unicode_io_false_returns_false() {
    let reply = atom_term("false");
    let live = build_live(vec![reply]);
    let result = live
        .dflag_unicode_io(make_pid())
        .await
        .expect("dflag_unicode_io");
    assert!(!result, "false atom must round-trip to bool false");
}

/// `set_net_ticktime` with `unchanged` returns `Unchanged`.
#[tokio::test]
async fn set_net_ticktime_unchanged_returns_unchanged() {
    let reply = atom_term("unchanged");
    let live = build_live(vec![reply]);
    let result = live
        .set_net_ticktime(60, 60)
        .await
        .expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::Unchanged);
}

/// `set_net_ticktime` with `change_initiated` returns `ChangeInitiated`.
#[tokio::test]
async fn set_net_ticktime_change_initiated_returns_change_initiated() {
    let reply = atom_term("change_initiated");
    let live = build_live(vec![reply]);
    let result = live
        .set_net_ticktime(65, 5)
        .await
        .expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::ChangeInitiated);
}

/// `set_net_ticktime` with `{ongoing_change_to, 65}` returns `OngoingChangeTo(65)`.
#[tokio::test]
async fn set_net_ticktime_ongoing_change_returns_ongoing_change_to() {
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), Term::SmallInteger(65)]);
    let live = build_live(vec![reply]);
    let result = live
        .set_net_ticktime(70, 5)
        .await
        .expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::OngoingChangeTo(65));
}

/// `allow` with `ok` returns `Allowed`.
#[tokio::test]
async fn allow_ok_returns_allowed() {
    let reply = atom_term("ok");
    let live = build_live(vec![reply]);
    let result = live.allow(vec![]).await.expect("allow");
    assert_eq!(result, AllowOutcome::Allowed);
}

/// `allow` with `error` returns `Rejected`.
#[tokio::test]
async fn allow_error_returns_rejected() {
    let reply = atom_term("error");
    let live = build_live(vec![reply]);
    let result = live
        .allow(vec![Atom::known("a@host")])
        .await
        .expect("allow");
    assert_eq!(result, AllowOutcome::Rejected);
}

/// `allow` with `ignored` returns `Ignored`.
#[tokio::test]
async fn allow_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let result = live.allow(vec![]).await.expect("allow");
    assert_eq!(result, AllowOutcome::Ignored);
}

/// `setopts` with `ok` returns `Ok`.
#[tokio::test]
async fn setopts_ok_returns_ok() {
    let reply = atom_term("ok");
    let live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("new"), &[InetOpt::NoDelay(true)])
        .await
        .expect("setopts");
    assert_eq!(result, SetoptsOutcome::Ok);
}

/// `setopts` with `{error, noconnection}` returns `Error(noconnection)`.
#[tokio::test]
async fn setopts_error_returns_error() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("noconnection")]);
    let live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("peer@host"), &[InetOpt::KeepAlive(true)])
        .await
        .expect("setopts");
    assert_eq!(result, SetoptsOutcome::Error(Atom::known("noconnection")));
}

/// `setopts` with `ignored` returns `Ignored`.
#[tokio::test]
async fn setopts_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("new"), &[])
        .await
        .expect("setopts ignored");
    assert_eq!(result, SetoptsOutcome::Ignored);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `nodename` with a non-atom reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn nodename_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let live = build_live(vec![reply]);
    let err = live.nodename().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_state` with a non-map reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn get_state_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let live = build_live(vec![reply]);
    let err = live.get_state().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_net_ticktime` with a bad reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn get_net_ticktime_bad_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("bad"), atom_term("stuff")]);
    let live = build_live(vec![reply]);
    let err = live.get_net_ticktime().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `allowed` with malformed reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn allowed_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let live = build_live(vec![reply]);
    let err = live.allowed().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `dflag_unicode_io` with a malformed reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn dflag_unicode_io_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let live = build_live(vec![reply]);
    let err = live.dflag_unicode_io(make_pid()).await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `set_net_ticktime` with a malformed reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn set_net_ticktime_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let live = build_live(vec![reply]);
    let err = live.set_net_ticktime(60, 60).await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `allow` with a malformed reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn allow_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let live = build_live(vec![reply]);
    let err = live.allow(vec![]).await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `setopts` with a malformed reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn setopts_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let live = build_live(vec![reply]);
    let err = live.setopts(Atom::known("new"), &[]).await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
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
    let err = live.nodename().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers with Unknown), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = NetKernelClientError::NodeDown {
        call: "net_kernel:nodename",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("net_kernel:nodename"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn nodename_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.nodename().await.unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
