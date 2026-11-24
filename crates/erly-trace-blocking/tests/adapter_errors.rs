//! Adapter-error path tests.
//!
//! Exercises the `TraceClientError::Adapter` variant surfaced when the
//! underlying `Adapter::send` implementation returns an error. Uses
//! `MockAdapter::failing()` from `erly-otp-harness`.

use erly_dist::blocking::rpc::DEFAULT_RPC_TIMEOUT;
use erly_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_trace_blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    TraceClient, TraceClientError,
};

fn build_failing_live() -> TraceClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

#[test]
fn probe_uses_configured_rpc_timeout() {
    let (adapter, sent) = MockAdapter::new(Vec::new());
    let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    assert_eq!(live.rpc_timeout(), DEFAULT_RPC_TIMEOUT);

    live.set_rpc_timeout(std::time::Duration::ZERO);
    assert_eq!(live.rpc_timeout(), std::time::Duration::ZERO);

    let error = live.probe().unwrap_err();
    assert!(matches!(
        error,
        TraceClientError::RpcTimeout {
            call: "erlang:node"
        }
    ));
    assert_eq!(sent.lock().expect("sent lock").len(), 1);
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

#[test]
fn trace_rejects_invalid_mfa_arity_before_sending() {
    let (adapter, sent) = MockAdapter::new(Vec::new());
    let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: erly_symbols::Atom::known("lists"),
            function: erly_symbols::Atom::known("seq"),
            arity: 256,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };

    let error = live.trace(&recipe).err().expect("expected error");
    assert!(matches!(
        error,
        TraceClientError::InvalidRecipe(
            "Pattern::Mfa arity must be 0..=255 (OTP function arity cap)"
        )
    ));
    assert!(sent.lock().expect("sent lock").is_empty());
}
