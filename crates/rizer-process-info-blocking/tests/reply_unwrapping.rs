//! Lifecycle-shape sanity test and live-only failure-path coverage.
//!
//! Per-item decoder edge cases live in `rizer-process-info`'s
//! `tests/decoding.rs`; the drive-loop reentrancy and decode-error-recovery
//! guarantees live in `tests/lifecycle.rs`. What stays here:
//!
//! - One happy-path "envelope through drive loop" sanity test
//!   (`undefined_reply_returns_ok_none`).
//! - The three live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.

use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, mock_peer_info, mock_rpc};
use rizer_process_info_blocking::{ProcessInfoClient, ProcessInfoClientError};
use rizer_symbols::Pid;

fn build_live(replies: Vec<Term>) -> ProcessInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> ProcessInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    ProcessInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
        matches!(err, ProcessInfoClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued; poll always returns empty.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = ProcessInfoClientError::NodeDown {
        call: "erlang:process_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:process_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// A `{badrpc, Reason}` reply surfaces as `ProcessInfoClientError::BadRpc`.
#[test]
fn from_process_info_error_lifts_bad_rpc() {
    use rizer_otp_harness::mock::atom_term;
    use rizer_process_info::ProcessInfoError;
    let reason = Box::new(atom_term("nodedown"));
    let codec_err = ProcessInfoError::BadRpc {
        call: "erlang:process_info",
        reason: reason.clone(),
    };
    let live_err: ProcessInfoClientError = codec_err.into();
    assert!(
        matches!(
            live_err,
            ProcessInfoClientError::BadRpc {
                call: "erlang:process_info",
                ..
            }
        ),
        "expected BadRpc, got {live_err:?}"
    );
}

/// A non-badrpc codec error does not surface as `BadRpc`.
#[test]
fn from_process_info_error_non_badrpc_goes_to_unexpected_reply() {
    use rizer_otp_harness::mock::atom_term;
    use rizer_process_info::ProcessInfoError;
    let codec_err = ProcessInfoError::UnexpectedReply {
        call: "erlang:process_info",
        term: Box::new(atom_term("weird")),
    };
    let live_err: ProcessInfoClientError = codec_err.into();
    assert!(
        matches!(live_err, ProcessInfoClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {live_err:?}"
    );
}
