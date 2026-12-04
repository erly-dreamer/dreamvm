use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockError, atom, atom_term, charlist, mock_peer_info, mock_rpc, ok_reply,
    proper_list,
};
use erly_etf::Term;
use erly_inspect::app_runtime::blocking::{AppRuntimeClient, AppRuntimeClientError};

fn build_live(replies: Vec<Term>) -> AppRuntimeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> AppRuntimeClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Extract the sent `(module, function, args)` from a RegSend envelope.
fn sent_call(msg: &erly_dist::DistMessage) -> (String, String, Term) {
    let erly_dist::DistMessage::RegSend {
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
///
/// The explicit empty `env` entry must decode to `Some(vec![])`: presence of
/// the key is distinct from absence (`None`), even when the proplist is empty.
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
    assert_eq!(
        keys.env,
        Some(Vec::new()),
        "explicit empty env stays present"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err, retained as the
/// variant's boxed source.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.which_applications().unwrap_err();
    match err {
        AppRuntimeClientError::Adapter(source) => {
            let mock_err = source
                .downcast_ref::<MockError>()
                .expect("the retained source must be the mock adapter's error");
            assert_eq!(mock_err.0, "send failure");
        }
        other => panic!("expected Adapter error, got {other:?}"),
    }
}

/// `RpcTimeout`: the adapter never returns events so the poll loop times out.
///
/// The configured 50 ms deadline, not the five second default, must end the
/// wait: the elapsed time is bounded well below the default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let (adapter, _sent) = MockAdapter::new(vec![]); // never replies
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
        .with_rpc_timeout(Duration::from_millis(50));
    let started = Instant::now();
    let err = live.which_applications().unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        matches!(
            err,
            AppRuntimeClientError::RpcTimeout {
                call: "application:which_applications"
            }
        ),
        "expected RpcTimeout for which_applications, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "configured 50 ms timeout must apply, waited {elapsed:?}"
    );
}

/// `NodeDown`'s `Display` carries the call name. The variant is
/// constructed directly because this test pins formatting only; the
/// close-path selection of the label is asserted by
/// `channel_close_after_send_surfaces_as_nodedown` in lifecycle.rs.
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

// ---------------------------------------------------------------------------
// Mutations (application module functions): envelope-through-drive-loop
// sanity + typed error surfacing
// ---------------------------------------------------------------------------

/// `load` with an `ok` reply flows through the drive loop and sends
/// `application:load([kernel])`.
#[test]
fn load_ok_flows_through_drive_loop() {
    let replies = vec![atom_term("ok")];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.load(atom("kernel")).expect("load");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "load"));
    assert_eq!(args, proper_list(vec![atom_term("kernel")]));
}

/// `{error, Reason}` reply surfaces as `MutationFailed` with the reason
/// preserved.
#[test]
fn start_error_reply_surfaces_mutation_failed() {
    let reason = Term::Tuple(vec![atom_term("not_started"), atom_term("stdlib")]);
    let reply = Term::Tuple(vec![atom_term("error"), reason.clone()]);
    let mut live = build_live(vec![reply]);
    let err = live.start(atom("kernel")).unwrap_err();
    match err {
        AppRuntimeClientError::MutationFailed { call, reason: got } => {
            assert_eq!(call, "application:start");
            assert_eq!(*got, reason);
        }
        other => panic!("expected MutationFailed, got {other:?}"),
    }
}

/// `{ok, Started}` reply flows through the drive loop for
/// `ensure_all_started`.
#[test]
fn ensure_all_started_ok_returns_started_list() {
    use erly_inspect::app_runtime::blocking::AppsArg;
    let list = proper_list(vec![atom_term("crypto"), atom_term("asn1")]);
    let reply = ok_reply(list);
    let mut live = build_live(vec![reply]);
    let started = live
        .ensure_all_started(AppsArg::One(atom("crypto")))
        .expect("ensure_all_started");
    assert_eq!(started, vec![atom("crypto"), atom("asn1")]);
}

/// `{error, {AppName, Reason}}` reply surfaces as `EnsureAllStartedFailed`.
#[test]
fn ensure_all_started_error_surfaces_typed_error() {
    use erly_inspect::app_runtime::blocking::AppsArg;
    let inner = Term::Tuple(vec![atom_term("crypto"), atom_term("bad_application")]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let mut live = build_live(vec![reply]);
    let err = live
        .ensure_all_started(AppsArg::One(atom("crypto")))
        .unwrap_err();
    match err {
        AppRuntimeClientError::EnsureAllStartedFailed { call, app, reason } => {
            assert_eq!(call, "application:ensure_all_started");
            assert_eq!(app, atom("crypto"));
            assert_eq!(*reason, atom_term("bad_application"));
        }
        other => panic!("expected EnsureAllStartedFailed, got {other:?}"),
    }
}

/// A bare `ok` reply flows through the drive loop for `set_env`, which
/// sends `application:set_env([Config])` with the caller's config list.
#[test]
fn set_env_ok_flows_through_drive_loop() {
    let replies = vec![atom_term("ok")];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_env(vec![]).expect("set_env");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "set_env"));
    assert_eq!(args, proper_list(vec![Term::Nil]));
}

/// A bare `ok` reply flows through the drive loop for `permit`, which
/// sends `application:permit(App, Bool)`.
#[test]
fn permit_ok_flows_through_drive_loop() {
    let replies = vec![atom_term("ok")];
    let (adapter, sent) = MockAdapter::new(replies);
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.permit(atom("kernel"), true).expect("permit");
    let messages = sent.lock().unwrap();
    let (m, f, args) = sent_call(&messages[0]);
    assert_eq!((m.as_str(), f.as_str()), ("application", "permit"));
    assert_eq!(
        args,
        proper_list(vec![
            atom_term("kernel"),
            Term::Atom(erly_symbols::Atom::known("true"))
        ])
    );
}
