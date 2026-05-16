//! Lifecycle-shape sanity test and live-only failure-path coverage.
//!
//! Per-item decoder edge cases live in `rizer-process-info`'s
//! `tests/decoding.rs`; the drive-loop reentrancy and decode-error-recovery
//! guarantees live in `tests/lifecycle.rs`. What stays here:
//!
//! - One happy-path "envelope through drive loop" sanity test
//!   (`undefined_reply_returns_ok_none`).
//! - The four live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, `NodeDown`, and `RpcEncode` (which surface
//!   adapter failures and the `From<RpcEncodeError>` conversion).

use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, mock_peer_info, mock_rpc};
use rizer_process_info_live::{ProcessInfoLive, ProcessInfoLiveError};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{NodeName, Pid};

fn build_live(replies: Vec<Term>) -> ProcessInfoLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    ProcessInfoLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> ProcessInfoLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    ProcessInfoLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 42, 0, 1)
}

// ---------------------------------------------------------------------------
// Lifecycle sanity: `undefined` envelope flows end-to-end
// ---------------------------------------------------------------------------

#[test]
fn undefined_reply_returns_ok_none() {
    let mut live = build_live(vec![Term::Atom(atom("undefined"))]);
    let pid = synthetic_pid();
    let result = live.info(&pid);
    assert!(
        matches!(result, Ok(None)),
        "undefined BIF reply should produce Ok(None), got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: the adapter never returns events so the poll loop times out.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued; poll always returns empty.
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = ProcessInfoLiveError::NodeDown {
        call: "erlang:process_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:process_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcEncode`: `LocalCaller { creation: 0 }` makes `Rpc::new` return
/// `RpcEncodeError::InvalidLocalCreation`. The `From` impl wraps it.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller, false);
    let rpc_err = result.unwrap_err();
    let wrapped: ProcessInfoLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, ProcessInfoLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}
