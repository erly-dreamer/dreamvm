//! Shared-driver ordering, recovery, cancellation, and shutdown.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term, mock_rpc, proper_list};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_port_info_tokio::{Item, PortInfoTokioClient, PortInfoTokioClientError};
use erly_symbols::Port;

fn port() -> Port {
    Port::new(atom("peer@localhost"), 7, 1)
}

fn client(
    replies: Vec<Term>,
) -> (
    PortInfoTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        PortInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

fn target(message: &DistMessage) -> (&str, &str) {
    let DistMessage::RegSend { message, .. } = message else {
        panic!("expected RegSend");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected rex envelope");
    };
    let Term::Tuple(call) = &envelope[2] else {
        panic!("expected rpc call tuple");
    };
    let (Term::Atom(module), Term::Atom(function)) = (&call[1], &call[2]) else {
        panic!("expected module and function atoms");
    };
    (module.as_str(), function.as_str())
}

#[tokio::test]
async fn sequential_calls_share_driver_and_preserve_order() {
    let port = port();
    let (live, sent) = client(vec![
        proper_list(vec![Term::Port(port.clone())]),
        proper_list(vec![Term::Tuple(vec![atom_term("id"), Term::Integer(7)])]),
        Term::Tuple(vec![atom_term("id"), Term::Integer(7)]),
    ]);

    live.ports().await.unwrap();
    live.info(port.clone()).await.unwrap();
    live.info_item(port, Item::Id).await.unwrap();

    let messages = sent.lock().unwrap();
    let calls: Vec<_> = messages.iter().map(target).collect();
    assert_eq!(
        calls,
        [
            ("erlang", "ports"),
            ("erlang", "port_info"),
            ("erlang", "port_info"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let port = port();
    let (live, sent) = client(vec![
        atom_term("garbage"),
        Term::Tuple(vec![atom_term("id"), Term::Integer(7)]),
    ]);

    assert!(matches!(
        live.ports().await,
        Err(PortInfoTokioClientError::Codec(_))
    ));
    assert!(live.info_item(port, Item::Id).await.unwrap().is_some());
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn pending_query_futures_can_be_cancelled_cleanly() {
    let (live, sent) = client(vec![]);
    assert!(
        tokio::time::timeout(Duration::from_millis(10), live.ports())
            .await
            .is_err()
    );
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(live.close().await.clean);

    let (live, _) = client(vec![]);
    assert!(
        tokio::time::timeout(Duration::from_millis(10), live.info(port()))
            .await
            .is_err()
    );
    assert!(live.close().await.clean);

    let (live, _) = client(vec![]);
    assert!(
        tokio::time::timeout(Duration::from_millis(10), live.info_item(port(), Item::Id))
            .await
            .is_err()
    );
    assert!(live.close().await.clean);
}

#[tokio::test]
async fn close_without_queries_sends_no_rpc() {
    let (live, sent) = client(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}
