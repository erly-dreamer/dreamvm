//! Async mock-adapter lifecycle tests.

use std::sync::{Arc, Mutex};

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term, mock_rpc};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_process_info_tokio::{
    Item, ProcessInfoTokioClient, ProcessInfoTokioClientError, ProcessStatus,
};
use erly_symbols::Pid;

fn pid() -> Pid {
    Pid::new(atom("peer@host"), 1, 0, 1)
}

fn proper_list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn build_live(
    replies: Vec<Term>,
) -> (
    ProcessInfoTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        ProcessInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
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
    let target = pid();
    let info_reply = proper_list(vec![Term::Tuple(vec![
        atom_term("status"),
        atom_term("waiting"),
    ])]);
    let (live, sent) = build_live(vec![
        proper_list(vec![Term::Pid(target.clone())]),
        info_reply,
        Term::SmallInteger(0),
    ]);

    assert_eq!(
        live.list_processes().await.expect("list_processes"),
        vec![target.clone()]
    );
    let info = live
        .info_items(target.clone(), &[Item::Status])
        .await
        .expect("info_items")
        .expect("live process");
    assert_eq!(info.status, Some(ProcessStatus::Waiting));
    assert_eq!(
        live.process_flag_save_calls(&target, 5)
            .await
            .expect("process_flag"),
        0
    );

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets,
        [
            ("erlang", "processes"),
            ("erlang", "process_info"),
            ("erlang", "process_flag"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let bad = proper_list(vec![Term::Tuple(vec![
        atom_term("status"),
        Term::Integer(99),
    ])]);
    let (live, sent) = build_live(vec![bad, atom_term("undefined")]);
    let target = pid();

    let first = live.info_items(target.clone(), &[Item::Status]).await;
    assert!(matches!(
        first,
        Err(ProcessInfoTokioClientError::DecodeItem { .. })
    ));
    assert!(live.info(target).await.expect("second call").is_none());
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn close_stops_driver_without_sending_an_rpc() {
    let (live, sent) = build_live(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}
