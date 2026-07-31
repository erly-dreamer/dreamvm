//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end
//! for each reply shape. Per-decoder edge cases live in
//! `erly-net-kernel`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What
//! stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The three live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.
//! - One malformed-reply path per BIF (UnexpectedReply round-trip).

use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

use erly_net_kernel_blocking::{
    AllowOutcome, AllowedNodes, DistState, InetOpt, NetKernelClient, NetKernelClientError,
    NetKernelNodeName, NetTicktime, NetTicktimeChange, Pid, SetoptsOutcome, StartedKind,
};
use erly_symbols::Atom;

fn build_live(replies: Vec<Term>) -> NetKernelClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> NetKernelClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_pid() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `nodename` returns the bare atom node name as `NetKernelNodeName::Named`.
#[test]
fn nodename_returns_named() {
    let reply = atom_term("peer@127.0.0.1");
    let mut live = build_live(vec![reply]);
    let name = live.nodename().expect("nodename");
    match name {
        NetKernelNodeName::Named(a) => assert_eq!(a.as_str(), "peer@127.0.0.1"),
        NetKernelNodeName::Ignored => panic!("expected Named, got Ignored"),
    }
}

/// `nodename` with the `ignored` sentinel returns `NetKernelNodeName::Ignored`.
#[test]
fn nodename_ignored_sentinel_returns_ignored() {
    let reply = atom_term("ignored");
    let mut live = build_live(vec![reply]);
    let name = live.nodename().expect("nodename ignored");
    assert!(
        matches!(name, NetKernelNodeName::Ignored),
        "expected NetKernelNodeName::Ignored, got {name:?}"
    );
}

/// `get_state` with a full static reply returns a `DistState`.
#[test]
fn get_state_returns_dist_state() {
    let reply = Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ]);
    let mut live = build_live(vec![reply]);
    let state: DistState = live.get_state().expect("get_state");
    assert_eq!(state.started, StartedKind::Static);
}

/// `get_state` with `#{started => no}` returns a `No` state.
#[test]
fn get_state_no_distribution_returns_no_state() {
    let reply = Term::Map(vec![(atom_term("started"), atom_term("no"))]);
    let mut live = build_live(vec![reply]);
    let state: DistState = live.get_state().expect("get_state");
    assert_eq!(state.started, StartedKind::No);
    assert!(state.name.is_none());
    assert!(state.name_type.is_none());
    assert!(state.name_domain.is_none());
}

/// `get_net_ticktime` with a bare integer returns `Seconds`.
#[test]
fn get_net_ticktime_returns_seconds() {
    let reply = Term::SmallInteger(60_u8);
    let mut live = build_live(vec![reply]);
    let ticktime: NetTicktime = live.get_net_ticktime().expect("get_net_ticktime");
    assert_eq!(ticktime, NetTicktime::Seconds(60));
}

/// `get_net_ticktime` with `{ongoing_change_to, 120}` returns `ChangingTo`.
#[test]
fn get_net_ticktime_changing_to_returns_changing_to() {
    let reply = Term::Tuple(vec![
        atom_term("ongoing_change_to"),
        Term::SmallInteger(120),
    ]);
    let mut live = build_live(vec![reply]);
    let ticktime: NetTicktime = live.get_net_ticktime().expect("get_net_ticktime");
    assert_eq!(ticktime, NetTicktime::ChangingTo(120));
}

/// `get_net_ticktime` with `ignored` returns `Ignored`.
#[test]
fn get_net_ticktime_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let mut live = build_live(vec![reply]);
    let ticktime: NetTicktime = live.get_net_ticktime().expect("get_net_ticktime");
    assert_eq!(ticktime, NetTicktime::Ignored);
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `nodename` with a non-atom reply surfaces as `UnexpectedReply`.
#[test]
fn nodename_non_atom_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let mut live = build_live(vec![reply]);
    let err = live.nodename().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_state` with a non-map reply surfaces as `UnexpectedReply`.
#[test]
fn get_state_non_map_reply_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.get_state().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `get_net_ticktime` with a bad reply surfaces as `UnexpectedReply`.
#[test]
fn get_net_ticktime_bad_reply_is_unexpected_reply() {
    let reply = Term::Tuple(vec![atom_term("bad"), atom_term("stuff")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_net_ticktime().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `allowed` with `{ok, []}` returns `Open`.
#[test]
fn allowed_open_returns_open() {
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let mut live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().expect("allowed open");
    assert!(
        matches!(result, AllowedNodes::Open),
        "expected Open, got {result:?}"
    );
}

/// `allowed` with `{ok, [node()]}` returns `Restricted`.
#[test]
fn allowed_restricted_returns_restricted() {
    let reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::List {
            elements: vec![atom_term("peer@host")],
            tail: Box::new(Term::Nil),
        },
    ]);
    let mut live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().expect("allowed restricted");
    match result {
        AllowedNodes::Restricted(nodes) => {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].as_str(), "peer@host");
        }
        other => panic!("expected Restricted, got {other:?}"),
    }
}

/// `allowed` with bare `ignored` returns `Ignored`.
#[test]
fn allowed_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let mut live = build_live(vec![reply]);
    let result: AllowedNodes = live.allowed().expect("allowed ignored");
    assert!(
        matches!(result, AllowedNodes::Ignored),
        "expected Ignored, got {result:?}"
    );
}

/// `allowed` with malformed reply surfaces as `UnexpectedReply`.
#[test]
fn allowed_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(42);
    let mut live = build_live(vec![reply]);
    let err = live.allowed().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `dflag_unicode_io` with `true` returns `true`.
#[test]
fn dflag_unicode_io_true_returns_true() {
    let reply = atom_term("true");
    let mut live = build_live(vec![reply]);
    let result = live.dflag_unicode_io(make_pid()).expect("dflag_unicode_io");
    assert!(result, "true atom must round-trip to bool true");
}

/// `dflag_unicode_io` with `false` returns `false`.
#[test]
fn dflag_unicode_io_false_returns_false() {
    let reply = atom_term("false");
    let mut live = build_live(vec![reply]);
    let result = live.dflag_unicode_io(make_pid()).expect("dflag_unicode_io");
    assert!(!result, "false atom must round-trip to bool false");
}

/// `dflag_unicode_io` with a malformed reply surfaces as `UnexpectedReply`.
#[test]
fn dflag_unicode_io_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let mut live = build_live(vec![reply]);
    let err = live.dflag_unicode_io(make_pid()).unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `set_net_ticktime` with `unchanged` returns `Unchanged`.
#[test]
fn set_net_ticktime_unchanged_returns_unchanged() {
    let reply = atom_term("unchanged");
    let mut live = build_live(vec![reply]);
    let result = live.set_net_ticktime(60, 60).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::Unchanged);
}

/// `set_net_ticktime` with `change_initiated` returns `ChangeInitiated`.
#[test]
fn set_net_ticktime_change_initiated_returns_change_initiated() {
    let reply = atom_term("change_initiated");
    let mut live = build_live(vec![reply]);
    let result = live.set_net_ticktime(65, 5).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::ChangeInitiated);
}

/// `set_net_ticktime` with `{ongoing_change_to, 65}` returns `OngoingChangeTo(65)`.
#[test]
fn set_net_ticktime_ongoing_change_returns_ongoing_change_to() {
    let reply = Term::Tuple(vec![atom_term("ongoing_change_to"), Term::SmallInteger(65)]);
    let mut live = build_live(vec![reply]);
    let result = live.set_net_ticktime(70, 5).expect("set_net_ticktime");
    assert_eq!(result, NetTicktimeChange::OngoingChangeTo(65));
}

/// `allow` with `ok` returns `Allowed`.
#[test]
fn allow_ok_returns_allowed() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    let result = live.allow(vec![]).expect("allow");
    assert_eq!(result, AllowOutcome::Allowed);
}

/// `allow` with `error` returns `Rejected`.
#[test]
fn allow_error_returns_rejected() {
    let reply = atom_term("error");
    let mut live = build_live(vec![reply]);
    let result = live.allow(vec![Atom::known("a@host")]).expect("allow");
    assert_eq!(result, AllowOutcome::Rejected);
}

/// `allow` with `ignored` returns `Ignored`.
#[test]
fn allow_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let mut live = build_live(vec![reply]);
    let result = live.allow(vec![]).expect("allow");
    assert_eq!(result, AllowOutcome::Ignored);
}

/// `set_net_ticktime` with a malformed reply surfaces as `UnexpectedReply`.
#[test]
fn set_net_ticktime_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let mut live = build_live(vec![reply]);
    let err = live.set_net_ticktime(60, 60).unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `allow` with a malformed reply surfaces as `UnexpectedReply`.
#[test]
fn allow_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let mut live = build_live(vec![reply]);
    let err = live.allow(vec![]).unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `setopts` with `ok` returns `Ok`.
#[test]
fn setopts_ok_returns_ok() {
    let reply = atom_term("ok");
    let mut live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("new"), &[InetOpt::NoDelay(true)])
        .expect("setopts");
    assert_eq!(result, SetoptsOutcome::Ok);
}

/// `setopts` with `{error, noconnection}` returns `Error(noconnection)`.
#[test]
fn setopts_error_returns_error() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("noconnection")]);
    let mut live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("peer@host"), &[InetOpt::KeepAlive(true)])
        .expect("setopts");
    assert_eq!(result, SetoptsOutcome::Error(Atom::known("noconnection")));
}

/// `setopts` with `ignored` returns `Ignored`.
#[test]
fn setopts_ignored_returns_ignored() {
    let reply = atom_term("ignored");
    let mut live = build_live(vec![reply]);
    let result = live
        .setopts(Atom::known("new"), &[])
        .expect("setopts ignored");
    assert_eq!(result, SetoptsOutcome::Ignored);
}

/// `setopts` with a malformed reply surfaces as `UnexpectedReply`.
#[test]
fn setopts_bad_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(1);
    let mut live = build_live(vec![reply]);
    let err = live.setopts(Atom::known("new"), &[]).unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::UnexpectedReply { .. }),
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
    let err = live.nodename().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::Adapter(_)),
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
    let err = live.nodename().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = NetKernelClientError::NodeDown {
        call: "net_kernel:nodename",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("net_kernel:nodename"),
        "NodeDown should display the call name: {msg}"
    );
}
