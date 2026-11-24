use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom, atom_term, mock_rpc, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::sys::tokio::{SysTokioClient, SysTokioClientError};
use erly_inspect::sys::{LogFlag, StatisticsFlag};
use erly_symbols::Pid;

fn build_live(
    replies: Vec<Term>,
) -> (
    SysTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        SysTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

fn status_reply() -> Term {
    let pid = Pid::new(atom("nonode@nohost"), 0, 0, 1);
    let parent = Pid::new(atom("nonode@nohost"), 1, 0, 1);
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        Term::Pid(parent),
        Term::Nil,
        atom_term("misc"),
    ]);
    Term::Tuple(vec![
        atom_term("status"),
        Term::Pid(pid),
        Term::Tuple(vec![atom_term("module"), atom_term("code_server")]),
        items,
    ])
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
    let (live, sent) = build_live(vec![
        status_reply(),
        atom_term("state"),
        atom_term("ok"),
        atom_term("ok"),
    ]);
    let name = atom_term("code_server");

    live.get_status(name.clone()).await.expect("get_status");
    live.get_state(name.clone()).await.expect("get_state");
    live.log(name.clone(), LogFlag::Get).await.expect("log");
    live.statistics(name, StatisticsFlag::Get)
        .await
        .expect("statistics");

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets,
        [
            ("sys", "get_status"),
            ("sys", "get_state"),
            ("sys", "log"),
            ("sys", "statistics"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let (live, sent) = build_live(vec![atom_term("invalid_status"), atom_term("state")]);
    let name = atom_term("code_server");

    let first = live.get_status(name.clone()).await;
    assert!(matches!(
        first,
        Err(SysTokioClientError::UnexpectedReply { .. })
    ));
    assert_eq!(
        live.get_state(name).await.expect("second call"),
        atom_term("state")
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
