use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_inspect::instrument::blocking::{
    AllocationsOptions, CarriersOptions, InstrumentClient, InstrumentClientError,
};

fn build_failing_live() -> InstrumentClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    InstrumentClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// send_msg error path: Adapter::send returns Err
// ---------------------------------------------------------------------------

/// `allocations` surfaces `InstrumentClientError::Adapter` when the adapter
/// `send` fails. This exercises the `send_msg` error path in `client.rs`.
#[test]
fn allocations_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(err, InstrumentClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `carriers` surfaces `InstrumentClientError::Adapter` when the adapter
/// `send` fails. Mirrors the `allocations` path above.
#[test]
fn carriers_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(err, InstrumentClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}
