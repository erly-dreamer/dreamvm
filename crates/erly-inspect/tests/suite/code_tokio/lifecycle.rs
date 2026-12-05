use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom_term, mock_rpc};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::code::tokio::{CodeMode, CodeTokioClient, CodeTokioClientError};
use erly_symbols::Atom;

fn build_live(
    replies: Vec<Term>,
) -> (
    CodeTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        CodeTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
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
    let (live, sent) = build_live(vec![
        Term::Nil,
        atom_term("non_existing"),
        atom_term("loaded"),
        atom_term("ok"),
    ]);

    assert!(live.all_loaded().await.expect("all_loaded").is_empty());
    assert_eq!(
        live.which(&Atom::known("missing")).await.expect("which"),
        None
    );
    live.module_status(&Atom::known("kernel"))
        .await
        .expect("module_status");
    live.clear_cache().await.expect("clear_cache");

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets,
        [
            ("code", "all_loaded"),
            ("code", "which"),
            ("code", "module_status"),
            ("code", "clear_cache"),
        ]
    );
}

#[tokio::test]
async fn decode_error_leaves_connection_usable() {
    let (live, sent) = build_live(vec![Term::Integer(7), atom_term("interactive")]);

    let first = live.all_loaded().await;
    assert!(matches!(first, Err(CodeTokioClientError::Codec(_))));
    let mode = live.get_mode().await.expect("second call");
    assert_eq!(mode, CodeMode::Interactive);
    assert_eq!(sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn close_stops_driver_without_sending_an_rpc() {
    let (live, sent) = build_live(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}
