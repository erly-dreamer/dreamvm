//! Adapter-error path tests.
//!
//! Exercises the `TraceClientError::Adapter` variant surfaced when the
//! underlying `Adapter::send` implementation returns an error. Uses
//! `MockAdapter::failing()` from `erly-otp-harness`.

use erly_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_trace_blocking::{
    Limits, ProcessFlags, ProcessSelector, Recipe, TraceClient, TraceClientError,
};

fn build_failing_live() -> TraceClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// `probe` surfaces `TraceClientError::Adapter` when the adapter `send`
/// fails. Exercises the lightest entry into the live drive loop.
#[test]
fn probe_surfaces_adapter_error_on_send_failure() {
    let mut live = build_failing_live();
    let err = live.probe().unwrap_err();
    assert!(
        matches!(err, TraceClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

/// `trace` surfaces `TraceClientError::Adapter` when the adapter `send` fails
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
        matches!(err, TraceClientError::Adapter(_)),
        "expected Adapter error on send failure, got {err:?}"
    );
}

#[test]
fn trace_rejects_empty_pid_selector_before_sending() {
    let (adapter, sent) = MockAdapter::new(Vec::new());
    let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::Pids(Vec::new()),
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };

    let error = live.trace(&recipe).err().expect("expected error");
    assert!(matches!(
        error,
        TraceClientError::InvalidRecipe("ProcessSelector::Pids must not be empty")
    ));
    assert!(sent.lock().expect("sent lock").is_empty());
}
