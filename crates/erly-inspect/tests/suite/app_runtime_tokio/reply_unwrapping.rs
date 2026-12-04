use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::charlist;
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_symbols::Atom;

use erly_inspect::app_runtime::tokio::{AppRuntimeClient, AppRuntimeClientError, ClosedReason};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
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
    let (live, _sent) = build_live_with_sent(replies);
    live
}

fn build_live_with_sent(
    replies: Vec<Term>,
) -> (
    AppRuntimeClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Extract the sent `(module, function, args)` from a RegSend envelope.
fn sent_call(msg: &DistMessage) -> (String, String, Term) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 4);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (
        m.as_str().to_string(),
        f.as_str().to_string(),
        request[3].clone(),
    )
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
        charlist("My Applicatiön"),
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
    assert_eq!(result[0].description, "My Applicatiön");
    assert_eq!(result[0].version, "0.1.0");
}

/// `get_all_key` with `undefined` returns `None`.
#[tokio::test]
async fn get_all_key_undefined_returns_none() {
    let live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_all_key(Atom::known("no_such_app"))
        .await
        .expect("get_all_key");
    assert!(result.is_none());
}

/// `get_all_key` with `{ok, Keys}` returns `Some(AppKeys)`.
///
/// The explicit empty `env` entry must decode to `Some(vec![])`: presence of
/// the key is distinct from absence (`None`), even when the proplist is empty.
#[tokio::test]
async fn get_all_key_ok_returns_some_app_keys() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("vsn"), charlist("1.0.0")]),
        Term::Tuple(vec![atom_term("env"), Term::Nil]),
    ]);
    let reply = ok_reply(kv_list);
    let live = build_live(vec![reply]);
    let result = live
        .get_all_key(Atom::known("myapp"))
        .await
        .expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("1.0.0"));
    assert_eq!(
        keys.env,
        Some(Vec::new()),
        "explicit empty env stays present"
    );
}

/// `get_key` with `undefined` returns `None`.
#[tokio::test]
async fn get_key_undefined_returns_none() {
    use erly_inspect::app_runtime::tokio::ApplicationKey;
    let live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_key(Atom::known("no_such_app"), ApplicationKey::Vsn)
        .await
        .expect("get_key");
    assert!(result.is_none());
}

/// `get_key` with `{ok, Value}` returns `Some(value)` decoded per key.
#[tokio::test]
async fn get_key_ok_returns_some_value() {
    use erly_inspect::app_runtime::tokio::{ApplicationKey, ApplicationKeyValue};
    let reply = ok_reply(charlist("1.0.0"));
    let live = build_live(vec![reply]);
    let result = live
        .get_key(Atom::known("kernel"), ApplicationKey::Vsn)
        .await
        .expect("get_key");
    let value = result.expect("should be Some");
    match value {
        ApplicationKeyValue::String(s) => assert_eq!(s, "1.0.0"),
        other => panic!("expected ApplicationKeyValue::String, got {other:?}"),
    }
}

/// `get_key` `{badrpc, Reason}` surfaces as `BadRpc`.
#[tokio::test]
async fn get_key_badrpc_surfaces_bad_rpc() {
    use erly_inspect::app_runtime::tokio::ApplicationKey;
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live
        .get_key(Atom::known("kernel"), ApplicationKey::Vsn)
        .await
        .unwrap_err();
    match err {
        AppRuntimeClientError::BadRpc { call, reason } => {
            assert_eq!(call, "application:get_key");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// `get_application` with `undefined` returns `None`.
#[tokio::test]
async fn get_application_undefined_returns_none() {
    use erly_inspect::app_runtime::tokio::PidOrModule;
    let live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_application(PidOrModule::Module(Atom::known("no_such_module")))
        .await
        .expect("get_application");
    assert!(result.is_none());
}

/// `get_application` with `{ok, Name}` returns `Some(name)`.
#[tokio::test]
async fn get_application_ok_returns_some_name() {
    use erly_inspect::app_runtime::tokio::PidOrModule;
    let reply = ok_reply(atom_term("kernel"));
    let live = build_live(vec![reply]);
    let result = live
        .get_application(PidOrModule::Module(Atom::known("net_kernel")))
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

/// `which_applications_with_timeout(Millis)` reply flows through the
/// async drive loop and the finite timeout is emitted as the call's
/// integer argument.
#[tokio::test]
async fn which_applications_with_timeout_millis_entry_list_returns_typed() {
    use erly_inspect::app_runtime::tokio::AppTimeout;
    let entry = Term::Tuple(vec![
        atom_term("kernel"),
        charlist("ERTS  CXC 138 10"),
        charlist("9.0"),
    ]);
    let reply = proper_list(vec![entry]);
    let (live, sent) = build_live_with_sent(vec![reply]);
    let result = live
        .which_applications_with_timeout(AppTimeout::Millis(5000))
        .await
        .expect("which_applications_with_timeout(Millis)");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "kernel");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("application", "which_applications")
    );
    assert_eq!(args, proper_list(vec![Term::Integer(5000)]));
}

/// `which_applications_with_timeout(Infinity)` reply flows through the
/// async drive loop and the infinite timeout is emitted as the call's
/// `infinity` atom argument.
#[tokio::test]
async fn which_applications_with_timeout_infinity_empty_reply_returns_empty_vec() {
    use erly_inspect::app_runtime::tokio::AppTimeout;
    let (live, sent) = build_live_with_sent(vec![Term::Nil]);
    let result = live
        .which_applications_with_timeout(AppTimeout::Infinity)
        .await
        .expect("which_applications_with_timeout(Infinity)");
    assert!(result.is_empty());
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!(
        (m.as_str(), f.as_str()),
        ("application", "which_applications")
    );
    assert_eq!(args, proper_list(vec![atom_term("infinity")]));
}

/// `get_all_env` reply flows through the async drive loop and returns a
/// proper list of `{Key, Value}` pairs as `Vec<(Atom, Term)>`.
#[tokio::test]
async fn get_all_env_entry_list_returns_pairs() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("included_applications"), Term::Nil]),
        Term::Tuple(vec![atom_term("error_logger"), atom_term("tty")]),
    ]);
    let live = build_live(vec![kv_list]);
    let result = live
        .get_all_env(Atom::known("kernel"))
        .await
        .expect("get_all_env");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].0.as_str(), "included_applications");
    assert!(matches!(result[0].1, Term::Nil));
    assert_eq!(result[1].0.as_str(), "error_logger");
    assert_eq!(result[1].1, atom_term("tty"));
}

/// `get_all_env` with empty proplist returns empty pairs vec.
#[tokio::test]
async fn get_all_env_empty_reply_returns_empty_pairs() {
    let live = build_live(vec![Term::Nil]);
    let result = live
        .get_all_env(Atom::known("no_such_app"))
        .await
        .expect("get_all_env");
    assert!(result.is_empty());
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver calls `close_and_drain_wakers`, which
/// resolves the dist close reason and wakes every pending caller with a
/// typed `CallOutcome::Closed(reason)` before returning
/// `StepResult::AdapterError`. The client maps that outcome to
/// `NodeDown { call, reason }`. Unlike the blocking path (where `run_rpc`
/// calls `send` directly and gets the typed adapter error back), the
/// async path funnels adapter send failures through the node-down waker
/// drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live.which_applications().await.unwrap_err();
    match err {
        AppRuntimeClientError::NodeDown { call, reason } => {
            assert_eq!(call, "application:which_applications");
            assert!(
                matches!(reason, ClosedReason::ConnectionClosed),
                "a failing adapter resolves to ConnectionClosed, got {reason:?}"
            );
        }
        other => panic!(
            "expected NodeDown (async: adapter send error drains wakers with Closed), got {other:?}"
        ),
    }
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = AppRuntimeClientError::NodeDown {
        call: "application:which_applications",
        reason: ClosedReason::ConnectionClosed,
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

// ---------------------------------------------------------------------------
// Mutations (application module functions)
// ---------------------------------------------------------------------------

/// `load` with `ok` reply flows through the async drive loop and sends
/// `application:load([kernel])`.
#[tokio::test]
async fn load_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.load(Atom::known("kernel")).await.expect("load");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "load"));
    assert_eq!(args, proper_list(vec![atom_term("kernel")]));
}

/// `unload` with `ok` reply flows through the async drive loop and sends
/// `application:unload([kernel])`.
#[tokio::test]
async fn unload_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.unload(Atom::known("kernel")).await.expect("unload");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "unload"));
    assert_eq!(args, proper_list(vec![atom_term("kernel")]));
}

/// `start` with `ok` reply flows through the async drive loop and sends
/// `application:start([kernel])`.
#[tokio::test]
async fn start_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.start(Atom::known("kernel")).await.expect("start");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "start"));
    assert_eq!(args, proper_list(vec![atom_term("kernel")]));
}

/// `start` with `{error, Reason}` surfaces as `MutationFailed`, reason
/// preserved verbatim.
#[tokio::test]
async fn start_error_reply_surfaces_mutation_failed() {
    let reason = Term::Tuple(vec![atom_term("not_started"), atom_term("stdlib")]);
    let reply = Term::Tuple(vec![atom_term("error"), reason.clone()]);
    let live = build_live(vec![reply]);
    let err = live.start(Atom::known("kernel")).await.unwrap_err();
    match err {
        AppRuntimeClientError::MutationFailed { call, reason: got } => {
            assert_eq!(call, "application:start");
            assert_eq!(*got, reason);
        }
        other => panic!("expected MutationFailed, got {other:?}"),
    }
}

/// `start_with_type` with `ok` reply flows through the async drive loop.
#[tokio::test]
async fn start_with_type_ok_flows_through_drive_loop() {
    use erly_inspect::app_runtime::tokio::RestartType;
    let live = build_live(vec![atom_term("ok")]);
    live.start_with_type(Atom::known("kernel"), RestartType::Permanent)
        .await
        .expect("start_with_type");
}

/// `stop` with `ok` reply flows through the async drive loop.
#[tokio::test]
async fn stop_ok_flows_through_drive_loop() {
    let live = build_live(vec![atom_term("ok")]);
    live.stop(Atom::known("kernel")).await.expect("stop");
}

/// `ensure_started` with `ok` reply flows through the async drive loop.
#[tokio::test]
async fn ensure_started_ok_flows_through_drive_loop() {
    let live = build_live(vec![atom_term("ok")]);
    live.ensure_started(Atom::known("kernel"))
        .await
        .expect("ensure_started");
}

/// `ensure_all_started` with `{ok, Started}` reply decodes the started list.
#[tokio::test]
async fn ensure_all_started_ok_returns_started_list() {
    use erly_inspect::app_runtime::tokio::AppsArg;
    let list = proper_list(vec![atom_term("crypto"), atom_term("asn1")]);
    let reply = ok_reply(list);
    let live = build_live(vec![reply]);
    let started = live
        .ensure_all_started(AppsArg::One(Atom::known("crypto")))
        .await
        .expect("ensure_all_started");
    assert_eq!(started, vec![Atom::known("crypto"), Atom::known("asn1")]);
}

/// `ensure_all_started` with `{error, {AppName, Reason}}` surfaces as
/// `EnsureAllStartedFailed`.
#[tokio::test]
async fn ensure_all_started_error_surfaces_typed_error() {
    use erly_inspect::app_runtime::tokio::AppsArg;
    let inner = Term::Tuple(vec![atom_term("crypto"), atom_term("bad_application")]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let live = build_live(vec![reply]);
    let err = live
        .ensure_all_started(AppsArg::One(Atom::known("crypto")))
        .await
        .unwrap_err();
    match err {
        AppRuntimeClientError::EnsureAllStartedFailed { call, app, reason } => {
            assert_eq!(call, "application:ensure_all_started");
            assert_eq!(app, Atom::known("crypto"));
            assert_eq!(*reason, atom_term("bad_application"));
        }
        other => panic!("expected EnsureAllStartedFailed, got {other:?}"),
    }
}

/// `ensure_all_started_with_mode` with `{ok, Started}` reply flows through.
#[tokio::test]
async fn ensure_all_started_with_mode_ok_flows_through_drive_loop() {
    use erly_inspect::app_runtime::tokio::{AppsArg, RestartType, StartMode};
    let reply = ok_reply(Term::Nil);
    let live = build_live(vec![reply]);
    let started = live
        .ensure_all_started_with_mode(
            AppsArg::One(Atom::known("kernel")),
            RestartType::Temporary,
            StartMode::Concurrent,
        )
        .await
        .expect("ensure_all_started_with_mode");
    assert!(started.is_empty());
}

/// `permit` with `ok` reply flows through the async drive loop and sends
/// `application:permit(App, Bool)`.
#[tokio::test]
async fn permit_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.permit(Atom::known("kernel"), true)
        .await
        .expect("permit");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "permit"));
    assert_eq!(
        args,
        proper_list(vec![atom_term("kernel"), atom_term("true")])
    );
}

/// `set_env` with a bare `ok` reply flows through the async drive loop and
/// sends `application:set_env([Config])` with the caller's config list.
#[tokio::test]
async fn set_env_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.set_env(vec![]).await.expect("set_env");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "set_env"));
    // `set_env(vec![])` sends `[[]]`: the config list is empty, wrapped as
    // the single arity-1 argument.
    assert_eq!(args, proper_list(vec![Term::Nil]));
}

/// `set_env_kv` with a bare `ok` reply flows through the async drive loop and
/// sends `application:set_env(App, Key, Val)`.
#[tokio::test]
async fn set_env_kv_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.set_env_kv(Atom::known("kernel"), Atom::known("k"), Term::Integer(1))
        .await
        .expect("set_env_kv");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "set_env"));
    assert_eq!(
        args,
        proper_list(vec![atom_term("kernel"), atom_term("k"), Term::Integer(1)])
    );
}

/// `unset_env` with a bare `ok` reply flows through the async drive loop and
/// sends `application:unset_env(App, Key)`.
#[tokio::test]
async fn unset_env_ok_flows_through_drive_loop() {
    let (live, sent) = build_live_with_sent(vec![atom_term("ok")]);
    live.unset_env(Atom::known("kernel"), Atom::known("k"))
        .await
        .expect("unset_env");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "unset_env"));
    assert_eq!(args, proper_list(vec![atom_term("kernel"), atom_term("k")]));
}

/// `set_env` with a non-`ok` reply surfaces `UnexpectedReply` -- the spec's
/// return type is bare `ok`, so a value reply that is not `ok` (and not a
/// badrpc envelope) has no documented shape. The error retains the call
/// label and the original reply term.
#[tokio::test]
async fn set_env_unexpected_reply_is_unexpected_reply() {
    let (live, _sent) = build_live_with_sent(vec![atom_term("not_ok")]);
    let err = live.set_env(vec![]).await.unwrap_err();
    let AppRuntimeClientError::UnexpectedReply { call, term } = err else {
        panic!("expected UnexpectedReply, got {err:?}");
    };
    assert_eq!(call, "application:set_env");
    assert_eq!(
        *term,
        atom_term("not_ok"),
        "original reply term is retained"
    );
}
