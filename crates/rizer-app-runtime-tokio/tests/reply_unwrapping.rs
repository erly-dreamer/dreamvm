//! Reply-unwrapping tests for the async app-runtime client.
//!
//! Mirrors `rizer-app-runtime-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `rizer-app-runtime`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests.
//! - The live-only error variants: adapter send error (surfaces as NodeDown
//!   in the async tier; see note in the test), NodeDown display.

use rizer_etf::Term;
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use rizer_symbols::Atom;

use rizer_app_runtime_tokio::{AppRuntimeClient, AppRuntimeClientError};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn ok_reply(val: Term) -> Term {
    Term::Tuple(vec![atom_term("ok"), val])
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn build_live(replies: Vec<Term>) -> AppRuntimeClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> AppRuntimeClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: reply envelopes flow end-to-end
// ---------------------------------------------------------------------------

/// `loaded_applications` reply flows through the async drive loop.
#[tokio::test]
async fn loaded_applications_entry_flows_through_drive_loop() {
    let entry = Term::Tuple(vec![
        atom_term("myapp"),
        charlist("My Application"),
        charlist("0.1.0"),
    ]);
    let reply = proper_list(vec![entry]);
    let live = build_live(vec![reply]);
    let result = live
        .loaded_applications()
        .await
        .expect("loaded_applications");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "myapp");
    assert_eq!(result[0].description, "My Application");
    assert_eq!(result[0].version, "0.1.0");
}

/// `get_all_key` with `undefined` returns `None`.
#[tokio::test]
async fn get_all_key_undefined_returns_none() {
    let live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_all_key(atom("no_such_app"))
        .await
        .expect("get_all_key");
    assert!(result.is_none());
}

/// `get_all_key` with `{ok, Keys}` returns `Some(AppKeys)`.
#[tokio::test]
async fn get_all_key_ok_returns_some_app_keys() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("vsn"), charlist("1.0.0")]),
        Term::Tuple(vec![atom_term("env"), Term::Nil]),
    ]);
    let reply = ok_reply(kv_list);
    let live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).await.expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("1.0.0"));
}

/// `get_application` with `undefined` returns `None`.
#[tokio::test]
async fn get_application_undefined_returns_none() {
    use rizer_app_runtime_tokio::PidOrModule;
    let live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_application(PidOrModule::Module(atom("no_such_module")))
        .await
        .expect("get_application");
    assert!(result.is_none());
}

/// `get_application` with `{ok, Name}` returns `Some(name)`.
#[tokio::test]
async fn get_application_ok_returns_some_name() {
    use rizer_app_runtime_tokio::PidOrModule;
    let reply = ok_reply(atom_term("kernel"));
    let live = build_live(vec![reply]);
    let result = live
        .get_application(PidOrModule::Module(atom("net_kernel")))
        .await
        .expect("get_application");
    let name = result.expect("should be Some");
    assert_eq!(name.as_str(), "kernel");
}

/// `which_applications` with empty list returns empty vec.
#[tokio::test]
async fn which_applications_empty_reply_returns_empty_vec() {
    let live = build_live(vec![Term::Nil]);
    let result = live.which_applications().await.expect("which_applications");
    assert!(result.is_empty());
}

/// `which_applications` with entries returns typed ApplicationEntry list.
#[tokio::test]
async fn which_applications_entry_list_returns_typed() {
    let entry = Term::Tuple(vec![
        atom_term("kernel"),
        charlist("ERTS  CXC 138 10"),
        charlist("9.0"),
    ]);
    let reply = proper_list(vec![entry]);
    let live = build_live(vec![reply]);
    let result = live.which_applications().await.expect("which_applications");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "kernel");
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver calls `drain_wakers_closed` which fires
/// `Status::Unknown` on all pending wakers before returning
/// `StepResult::AdapterError`. The client receives `Status::Unknown` on the
/// reply oneshot, which maps to `NodeDown`. Unlike the blocking path (where
/// `run_rpc` calls `send` directly and gets the typed adapter error back),
/// the async path funnels adapter send failures through the node-down waker
/// drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.which_applications().await.unwrap_err();
    assert!(
        matches!(err, AppRuntimeClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers with Unknown), got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = AppRuntimeClientError::NodeDown {
        call: "application:which_applications",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("application:which_applications"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn which_applications_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.which_applications().await.unwrap_err();
    assert!(
        matches!(err, AppRuntimeClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}
