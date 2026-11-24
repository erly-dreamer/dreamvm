use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_inspect::msacc::blocking::{MsaccClient, MsaccClientError};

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
