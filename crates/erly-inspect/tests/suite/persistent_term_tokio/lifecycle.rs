use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom_term, mock_rpc, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::persistent_term::tokio::{
    PersistentTermTokioClient, PersistentTermTokioClientError,
};

fn build_live(
    replies: Vec<Term>,
) -> (
    PersistentTermTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        PersistentTermTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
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
    let info = Term::Map(vec![
        (atom_term("count"), Term::Integer(0)),
        (atom_term("memory"), Term::Integer(64)),
    ]);
    let (live, sent) = build_live(vec![Term::Nil, info, atom_term("ok"), atom_term("true")]);
    let key = atom_term("key");

    assert!(live.get_all().await.expect("get_all").is_empty());
    assert_eq!(live.info().await.expect("info").memory, 64);
    live.put(key.clone(), Term::Integer(1)).await.expect("put");
    assert!(live.erase(key).await.expect("erase"));

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets,
        [
            ("persistent_term", "get"),
            ("persistent_term", "info"),
            ("persistent_term", "put"),
            ("persistent_term", "erase"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let expected = atom_term("fallback");
    let (live, sent) = build_live(vec![
        atom_term("not_a_list"),
        proper_list(vec![expected.clone()]), // get/2 framed by lists:zipwith
    ]);

    let first = live.get_all().await;
    assert!(matches!(
        first,
        Err(PersistentTermTokioClientError::UnexpectedReply { .. })
    ));
    assert_eq!(
        live.get_with_default(atom_term("key"), expected.clone())
            .await
            .expect("second call"),
        expected
    );
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn close_stops_driver_without_sending_an_rpc() {
    let (live, sent) = build_live(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}
