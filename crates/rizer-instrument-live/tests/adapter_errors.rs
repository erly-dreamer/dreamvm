//! Adapter-error path tests.
//!
//! Exercises the `InstrumentLiveError::Adapter` variant surfaced when the
//! underlying `Adapter::send` implementation returns an error. Uses
//! `MockAdapter::failing()` from `rizer-otp-harness`, which is the unlock
//! condition that blocked this coverage in prior audit rounds.
//!
//! The `poll_events` error path (`Adapter::poll` returning `Err`) requires a
//! separate `MockAdapter::failing_on_poll()` constructor that does not yet
//! exist in the harness; that path is deferred and tracked separately.

use rizer_instrument_live::{
    AllocationsOptions, CarriersOptions, InstrumentLive, InstrumentLiveError,
};
use rizer_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

fn build_failing_live() -> InstrumentLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    InstrumentLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// send_msg error path: Adapter::send returns Err
// ---------------------------------------------------------------------------

/// `allocations` surfaces `InstrumentLiveError::Adapter` when the adapter
/// `send` fails. This exercises the `send_msg` error path in `client.rs`.
#[test]
fn allocations_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(err, InstrumentLiveError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `carriers` surfaces `InstrumentLiveError::Adapter` when the adapter
/// `send` fails. Mirrors the `allocations` path above.
#[test]
fn carriers_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(err, InstrumentLiveError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}
