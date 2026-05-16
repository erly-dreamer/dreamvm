//! Reply-unwrapping tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end
//! for the three reply shapes. Per-decoder edge cases live in
//! `rizer-net-kernel`'s `tests/decoding.rs`; drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What
//! stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - The four live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, `NodeDown`, and `RpcEncode`.
//! - One malformed-reply path per BIF (UnexpectedReply round-trip).

use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::NodeName;

use rizer_net_kernel_live::{
    DistState, NetKernelLive, NetKernelLiveError, NetTicktime, StartedKind,
};

fn build_live(replies: Vec<Term>) -> NetKernelLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    NetKernelLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> NetKernelLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    NetKernelLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `nodename` returns the bare atom node name.
#[test]
fn nodename_returns_atom() {
    let reply = atom_term("peer@127.0.0.1");
    let mut live = build_live(vec![reply]);
    let name = live.nodename().expect("nodename");
    assert_eq!(name.as_str(), "peer@127.0.0.1");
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
        matches!(err, NetKernelLiveError::UnexpectedReply { .. }),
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
        matches!(err, NetKernelLiveError::UnexpectedReply { .. }),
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
        matches!(err, NetKernelLiveError::UnexpectedReply { .. }),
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
        matches!(err, NetKernelLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: slow test -- skip by default; only run when --ignored.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    let err = live.nodename().unwrap_err();
    assert!(
        matches!(err, NetKernelLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = NetKernelLiveError::NodeDown {
        call: "net_kernel:nodename",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("net_kernel:nodename"),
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
    let wrapped: NetKernelLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, NetKernelLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}
