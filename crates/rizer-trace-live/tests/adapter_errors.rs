//! Adapter-error path tests.
//!
//! Exercises the `TraceLiveError::Adapter` variant surfaced when the
//! underlying `Adapter::send` implementation returns an error. Uses
//! `MockAdapter::failing()` from `rizer-otp-harness`.

use rizer_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use rizer_trace_live::{Limits, ProcessFlags, ProcessSelector, Recipe, TraceLive, TraceLiveError};

fn build_failing_live() -> TraceLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    TraceLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// `probe` surfaces `TraceLiveError::Adapter` when the adapter `send`
/// fails. Exercises the lightest entry into the live drive loop.
#[test]
fn probe_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.probe().unwrap_err();
    assert!(
        matches!(err, TraceLiveError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `trace` surfaces `TraceLiveError::Adapter` when the adapter `send` fails
/// during the recipe-install RPCs.
#[test]
fn trace_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };
    let err = live.trace(&recipe).err().expect("expected error");
    assert!(
        matches!(err, TraceLiveError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}
