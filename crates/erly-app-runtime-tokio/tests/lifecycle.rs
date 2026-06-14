//! Mock-adapter lifecycle tests for `erly-app-runtime-tokio`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_app_runtime_tokio::{
    AppRuntimeClient, AppRuntimeClientError, ApplicationKey, ConnectOptions, DFlags,
    HandshakeIdentity, HandshakeRole, PidOrModule,
};
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{NodeName, Pid};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (
    AppRuntimeClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn which_apps_reply() -> Term {
    Term::Nil
}

fn get_all_env_reply() -> Term {
    Term::Nil
}

fn get_all_key_reply() -> Term {
    atom_term("undefined")
}

fn get_application_reply() -> Term {
    atom_term("undefined")
}

fn get_key_reply() -> Term {
    atom_term("undefined")
}

fn extract_call_target(msg: &DistMessage) -> (String, String) {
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
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

#[tokio::test]
async fn sequential_calls_send_five_envelopes_in_order() {
    let replies = vec![
        which_apps_reply(),
        get_all_env_reply(),
        get_all_key_reply(),
        get_application_reply(),
        get_key_reply(),
    ];
    let (live, sent) = build_live_with_replies(replies);

    live.which_applications().await.expect("which_applications");
    live.get_all_env(atom("kernel")).await.expect("get_all_env");
    live.get_all_key(atom("kernel")).await.expect("get_all_key");
    live.get_application(PidOrModule::Pid(make_pid()))
        .await
        .expect("get_application");
    live.get_key(atom("kernel"), ApplicationKey::Vsn)
        .await
        .expect("get_key");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let expected = [
        "which_applications",
        "get_all_env",
        "get_all_key",
        "get_application",
        "get_key",
    ];
    for (msg, expected_function) in messages.iter().zip(expected) {
        let (module, function) = extract_call_target(msg);
        assert_eq!(module, "application");
        assert_eq!(function, expected_function);
    }
}

#[tokio::test]
async fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    tokio::task::yield_now().await;
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

#[tokio::test]
async fn decode_error_connection_remains_usable() {
    let bad = Term::Integer(999);
    let good = which_apps_reply();
    let (live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.which_applications().await;
    assert!(
        matches!(first, Err(AppRuntimeClientError::DecodeKey { .. })),
        "first call should fail with DecodeKey, got {first:?}"
    );

    let second = live.which_applications().await;
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

#[tokio::test]
async fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAsyncAdapter::dropping_after_send();
    let live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.which_applications().await;
    assert!(
        matches!(result, Err(AppRuntimeClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

#[tokio::test]
async fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
}

#[tokio::test]
async fn rpc_timeout_accessors_drive_call_timeout() {
    let (mut live, _sent) = build_live_with_replies(vec![]);
    assert_eq!(live.rpc_timeout(), Duration::from_secs(5));

    live.set_rpc_timeout(Duration::from_millis(1));
    assert_eq!(live.rpc_timeout(), Duration::from_millis(1));

    let result = live.which_applications().await;
    assert!(
        matches!(result, Err(AppRuntimeClientError::RpcTimeout { .. })),
        "expected RpcTimeout, got {result:?}"
    );
}

#[tokio::test]
async fn close_reports_clean_driver_shutdown() {
    let (live, _sent) = build_live_with_replies(vec![]);
    let result = live.close().await;
    assert!(result.clean, "driver task should shut down cleanly");
}

#[tokio::test]
async fn driver_panic_surfaces_driver_gone_and_unclean_close() {
    let (adapter, _sent) = MockAsyncAdapter::panic_after_n_replies(0, vec![]);
    let live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let result = live.which_applications().await;
    assert!(
        matches!(result, Err(AppRuntimeClientError::DriverGone { .. })),
        "expected DriverGone, got {result:?}"
    );

    let shutdown = live.close().await;
    assert!(
        !shutdown.clean,
        "panicked driver task must report unclean close"
    );
}

#[tokio::test]
async fn connect_rejects_zero_creation_before_network_connect() {
    let local = HandshakeIdentity::new(
        NodeName::parse("local@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("peer@127.0.0.1").unwrap();

    match AppRuntimeClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await {
        Err(AppRuntimeClientError::ZeroCreation(_)) => {}
        Err(other) => panic!("expected ZeroCreation, got {other:?}"),
        Ok(_) => panic!("expected ZeroCreation, got Ok"),
    }
}
