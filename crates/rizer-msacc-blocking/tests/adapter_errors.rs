//! Adapter-error path tests.
//!
//! Exercises the `MsaccClientError::Adapter` variant surfaced when the
//! underlying `Adapter::send` implementation returns an error. Uses
//! `MockAdapter::failing()` from `rizer-otp-harness`, which is the unlock
//! condition that blocked this coverage in prior audit rounds.

use std::time::Duration;

use rizer_msacc_blocking::{MsaccClient, MsaccClientError};
use rizer_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

fn build_failing_live() -> MsaccClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    MsaccClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// `available` surfaces `MsaccClientError::Adapter` when the adapter `send`
/// fails. Exercises the `send_msg` error path.
#[test]
fn available_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.available().unwrap_err();
    assert!(
        matches!(err, MsaccClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `stats` surfaces `MsaccClientError::Adapter` when the adapter `send` fails.
#[test]
fn stats_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.stats().unwrap_err();
    assert!(
        matches!(err, MsaccClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `sample` surfaces `MsaccClientError::Adapter` when the adapter `send` fails.
#[test]
fn sample_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.sample(Duration::from_millis(10)).unwrap_err();
    assert!(
        matches!(err, MsaccClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}
