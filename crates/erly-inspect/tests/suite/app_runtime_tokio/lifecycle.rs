use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{atom, atom_term};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::app_runtime::tokio::{
    AppRuntimeClient, AppRuntimeClientError, ApplicationKey, ClosedReason, ConnectOptions, DFlags,
    ErrorKey, HandshakeIdentity, HandshakeRole, PidOrModule, TermDescription,
};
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

/// Extract the call target `(M, F, Args)` from a RegSend envelope and
/// pin the full rex request shape: `{call, M, F, Args, Gleader}`.
fn extract_call_target(msg: &DistMessage) -> (String, String, Term) {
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
    assert_eq!(
        request.len(),
        5,
        "rex call request is {{call, M, F, Args, Gleader}}, got {request:?}"
    );
    assert!(
        matches!(&request[0], Term::Atom(a) if a.as_str() == "call"),
        "request discriminator must be the call atom, got {:?}",
        request[0]
    );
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

#[tokio::test]
async fn sequential_calls_send_five_envelopes_in_order() {
    let replies = vec![
        which_apps_reply(),
        get_all_env_reply(),
        get_all_key_reply(),
        get_application_reply(),
        get_key_reply(),
    ];
    let pid = make_pid();
    let (live, sent) = build_live_with_replies(replies);

    assert!(
        live.which_applications()
            .await
            .expect("which_applications")
            .is_empty(),
        "the empty-list reply decodes to an empty application list"
    );
    assert!(
        live.get_all_env(atom("kernel"))
            .await
            .expect("get_all_env")
            .is_empty(),
        "the empty-list reply decodes to an empty env list"
    );
    assert!(
        live.get_all_key(atom("kernel"))
            .await
            .expect("get_all_key")
            .is_none(),
        "the undefined reply decodes to None"
    );
    assert!(
        live.get_application(PidOrModule::Pid(pid.clone()))
            .await
            .expect("get_application")
            .is_none(),
        "the undefined reply decodes to None"
    );
    assert!(
        live.get_key(atom("kernel"), ApplicationKey::Vsn)
            .await
            .expect("get_key")
            .is_none(),
        "the undefined reply decodes to None"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let expected = [
        ("which_applications", None),
        ("get_all_env", Some(vec![atom_term("kernel")])),
        ("get_all_key", Some(vec![atom_term("kernel")])),
        ("get_application", Some(vec![Term::Pid(pid)])),
        ("get_key", Some(vec![atom_term("kernel"), atom_term("vsn")])),
    ];
    for (msg, (expected_function, expected_args)) in messages.iter().zip(expected) {
        let (module, function, args) = extract_call_target(msg);
        assert_eq!(module, "application");
        assert_eq!(function, expected_function);
        if let Some(expected_args) = expected_args {
            assert_eq!(
                args,
                Term::List {
                    elements: expected_args,
                    tail: Box::new(Term::Nil),
                },
                "{function} must carry the supplied arguments"
            );
        } else {
            assert_eq!(args, Term::Nil, "{function} takes no arguments");
        }
    }
}

#[tokio::test]
async fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    // The mock holds its own reference to the send log, and the driver
    // task owns the mock. Dropping the client closes the command
    // channel, which shuts the driver down and releases the mock's
    // reference; wait (bounded) until this test holds the only remaining
    // one, so the empty-log claim observes a terminated driver.
    drop(live);
    for _ in 0..100 {
        if Arc::strong_count(&sent) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(
        Arc::strong_count(&sent),
        1,
        "the dropped client's driver must release the adapter's send log"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

#[tokio::test]
async fn decode_error_connection_remains_usable() {
    let bad = Term::Integer(999);
    let good = which_apps_reply();
    let (live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.which_applications().await;
    match first {
        Err(AppRuntimeClientError::DecodeKey { call, key, got }) => {
            assert_eq!(call, "application:which_applications");
            assert_eq!(key, ErrorKey::WhichApplications);
            assert_eq!(got, TermDescription::Integer(999));
        }
        other => panic!("first call should fail with DecodeKey, got {other:?}"),
    }

    let second = live
        .which_applications()
        .await
        .expect("second call should succeed");
    assert!(
        second.is_empty(),
        "the recovered value is the decoded empty application list, got {second:?}"
    );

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
    match result {
        Err(AppRuntimeClientError::NodeDown { call, reason }) => {
            assert_eq!(
                call, "application:which_applications",
                "NodeDown must carry the interrupted call's label"
            );
            assert!(
                matches!(reason, ClosedReason::ConnectionClosed),
                "a dropped channel resolves to ConnectionClosed, got {reason:?}"
            );
        }
        other => panic!("expected NodeDown after channel closure, got {other:?}"),
    }
}

#[tokio::test]
async fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
    assert_eq!(
        peer.creation, 7,
        "the mock peer's creation is preserved alongside the name"
    );
}

#[tokio::test]
async fn rpc_timeout_accessors_drive_call_timeout() {
    let (mut live, _sent) = build_live_with_replies(vec![]);
    assert_eq!(live.rpc_timeout(), Duration::from_secs(5));

    live.set_rpc_timeout(Duration::from_millis(50));
    assert_eq!(live.rpc_timeout(), Duration::from_millis(50));

    let started = std::time::Instant::now();
    let result = live.which_applications().await;
    match result {
        Err(AppRuntimeClientError::RpcTimeout { call }) => {
            assert_eq!(call, "application:which_applications");
        }
        other => panic!("expected RpcTimeout, got {other:?}"),
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "the configured 50 ms deadline, not the five second default, must end the wait; waited {elapsed:?}"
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
