use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom_term, mock_rpc};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::system_info::tokio::{
    StatisticsKey, SystemFlag, SystemInfoKey, SystemInfoTokioClient, SystemInfoTokioClientError,
};

fn build_live(
    replies: Vec<Term>,
) -> (
    SystemInfoTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        SystemInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

fn call_target(message: &DistMessage) -> (&str, &str) {
    let DistMessage::RegSend { message, .. } = message else {
        panic!("expected RegSend");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected RPC envelope");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("expected RPC request");
    };
    let (Term::Atom(module), Term::Atom(function)) = (&request[1], &request[2]) else {
        panic!("expected module and function atoms");
    };
    (module.as_str(), function.as_str())
}

#[tokio::test]
async fn sequential_calls_share_one_driver_and_preserve_order() {
    let replies = vec![
        Term::Integer(4),
        Term::Integer(1),
        Term::Nil,
        Term::Nil,
        atom_term("false"),
    ];
    let (live, sent) = build_live(replies);

    live.system_info(SystemInfoKey::SchedulersOnline)
        .await
        .expect("system_info");
    live.statistics(StatisticsKey::RunQueue)
        .await
        .expect("statistics");
    live.memory().await.expect("memory");
    live.nodes().await.expect("nodes");
    live.system_flag(SystemFlag::SchedulerWallTime(true))
        .await
        .expect("system_flag");

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets,
        [
            ("erlang", "system_info"),
            ("erlang", "statistics"),
            ("erlang", "memory"),
            ("erlang", "nodes"),
            ("erlang", "system_flag"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let (live, sent) = build_live(vec![Term::Integer(99), Term::Integer(7)]);

    let first = live.system_info(SystemInfoKey::OtpRelease).await;
    assert!(matches!(
        first,
        Err(SystemInfoTokioClientError::DecodeKey { .. })
    ));
    let second = live
        .system_info(SystemInfoKey::ProcessCount)
        .await
        .expect("second call");
    assert!(matches!(
        second,
        erly_inspect::system_info::tokio::SystemInfoValue::UnsignedInteger(7)
    ));
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn close_stops_driver_without_sending_an_rpc() {
    let (live, sent) = build_live(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}

/// `system_info_many` honors repeated keys: each reply is applied in turn,
/// including when both replies are equal values.
#[tokio::test]
async fn system_info_many_accepts_repeated_keys() {
    let (live, sent) = build_live(vec![Term::Integer(4), Term::Integer(4)]);

    let keys = &[SystemInfoKey::ProcessCount, SystemInfoKey::ProcessCount];
    let info = live
        .system_info_many(keys)
        .await
        .expect("repeated keys accepted");
    assert_eq!(info.process_count, Some(4));
    assert_eq!(sent.lock().unwrap().len(), 2);
}

/// `system_info_many` rejects a key with no aggregate projection instead of
/// silently discarding its decoded value: opaque-term keys (here
/// `cpu_topology`) and the parameterized wordsize variants must be fetched
/// per-key with `system_info(key)`.
#[tokio::test]
async fn system_info_many_rejects_keys_without_aggregate_projection() {
    // First reply: valid integer (ProcessCount). Second reply: opaque term
    // for cpu_topology, a valid decode with no aggregate field.
    let (live, sent) = build_live(vec![Term::Integer(4), atom_term("some_topology_shape")]);

    let keys = &[SystemInfoKey::ProcessCount, SystemInfoKey::CpuTopology];
    let result = live.system_info_many(keys).await;
    assert!(
        matches!(
            &result,
            Err(SystemInfoTokioClientError::NoAggregateProjection { key })
                if matches!(key, SystemInfoKey::CpuTopology)
        ),
        "system_info_many must reject an unprojected key, got {result:?}"
    );

    // Both envelopes were sent: the projection check runs after the second
    // reply decodes.
    assert_eq!(sent.lock().unwrap().len(), 2);
}
