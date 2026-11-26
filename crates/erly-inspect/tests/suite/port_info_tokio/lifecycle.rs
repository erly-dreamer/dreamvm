use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{atom, atom_term, mock_rpc, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::port_info::tokio::{Item, PortInfoTokioClient, PortInfoTokioClientError};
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

fn target(message: &DistMessage) -> (&str, &str, &Term) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = message
    else {
        panic!("expected RegSend");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected rex envelope");
    };
    let Term::Tuple(call) = &envelope[2] else {
        panic!("expected rpc call tuple");
    };
    assert!(call.len() >= 4);
    let (Term::Atom(module), Term::Atom(function)) = (&call[1], &call[2]) else {
        panic!("expected module and function atoms");
    };
    (module.as_str(), function.as_str(), &call[3])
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
    live.info_item(port.clone(), Item::Id).await.unwrap();

    let messages = sent.lock().unwrap();
    let calls: Vec<_> = messages.iter().map(target).collect();
    let info1_args = proper_list(vec![Term::Port(port.clone())]);
    let info2_args = proper_list(vec![Term::Port(port), atom_term("id")]);
    assert_eq!(
        calls,
        [
            ("erlang", "ports", &Term::Nil),
            ("erlang", "port_info", &info1_args),
            ("erlang", "port_info", &info2_args),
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
