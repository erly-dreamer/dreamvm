//! Lifecycle-shape sanity tests and live-only failure-path coverage.
//!
//! The live wrapper's encode -> send -> decode chain connects end-to-end for
//! the two reply envelopes the BIFs use -- `undefined` -> `None` and
//! `{ok, Value}` -> `Some(...)`. Per-decoder edge cases live in
//! `rizer-app-runtime`'s `tests/decoding.rs`; the drive-loop reentrancy and
//! decode-error-recovery guarantees live in `tests/lifecycle.rs`. What stays
//! here:
//!
//! - Two happy-path "envelope through drive loop" sanity tests
//!   (`get_all_key_undefined_returns_none`, `get_all_key_ok_returns_some_app_keys`).
//! - The three live-only error variants that the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.

use std::time::Duration;

use rizer_app_runtime_blocking::{AppRuntimeClient, AppRuntimeClientError};
use rizer_etf::Term;
use rizer_otp_harness::mock::{
    MockAdapter, atom, atom_term, charlist, mock_peer_info, mock_rpc, ok_reply, proper_list,
};

fn build_live(replies: Vec<Term>) -> AppRuntimeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> AppRuntimeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Lifecycle sanity: reply envelopes flow end-to-end
// ---------------------------------------------------------------------------

/// `loaded_applications` reply flows through the drive loop and surfaces as
/// a typed `ApplicationEntry` list.
#[test]
fn loaded_applications_entry_flows_through_drive_loop() {
    // Wire shape: [{Name, Description, Vsn}] where Description and Vsn are
    // charlists. Use the same shape as the which_applications decoder.
    let entry = Term::Tuple(vec![
        atom_term("myapp"),
        charlist("My Application"),
        charlist("0.1.0"),
    ]);
    let reply = proper_list(vec![entry]);
    let mut live = build_live(vec![reply]);
    let result = live.loaded_applications().expect("loaded_applications");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "myapp");
    assert_eq!(result[0].description, "My Application");
    assert_eq!(result[0].version, "0.1.0");
}

/// `undefined` envelope flows through the drive loop and surfaces as `None`.
#[test]
fn get_all_key_undefined_returns_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live.get_all_key(atom("no_such_app")).expect("get_all_key");
    assert!(result.is_none());
}

/// `{ok, Value}` envelope flows through the drive loop and surfaces as `Some(_)`.
#[test]
fn get_all_key_ok_returns_some_app_keys() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("vsn"), charlist("1.0.0")]),
        Term::Tuple(vec![atom_term("env"), Term::Nil]),
    ]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("1.0.0"));
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.which_applications().unwrap_err();
    assert!(
        matches!(err, AppRuntimeClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: the adapter never returns events so the poll loop times out.
///
/// The deadline is injected via `with_rpc_timeout(50ms)` so the test
/// completes in wall-clock milliseconds rather than the production 5 seconds.
/// Removing the `with_rpc_timeout` call (or raising it above the test budget)
/// would cause the test to time out at the test-harness level, confirming the
/// deadline is load-bearing.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let (adapter, _sent) = MockAdapter::new(vec![]); // never replies
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
        .with_rpc_timeout(Duration::from_millis(50));
    let err = live.which_applications().unwrap_err();
    assert!(
        matches!(err, AppRuntimeClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = AppRuntimeClientError::NodeDown {
        call: "application:which_applications",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("application:which_applications"),
        "NodeDown should display the call name: {msg}"
    );
}
