use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{atom_term, mock_rpc, proper_list};
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::code::tokio::{CodeMode, CodeTokioClient, CodeTokioClientError, ModuleStatus};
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

/// Extract the call target `(M, F)` and raw args from a RegSend envelope,
/// asserting the complete `{'$gen_call', From, {call, M, F, Args, Gleader}}`
/// request framing: both tuple tags, the `rex` target, and the group-leader
/// slot (unset override means the synthesised originator pid itself).
fn call_target(message: &DistMessage) -> (&str, &str, Term) {
    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = message
    else {
        panic!("expected RegSend");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected RPC envelope");
    };
    assert_eq!(envelope.len(), 3, "expected the $gen_call envelope tuple");
    assert!(
        matches!(&envelope[0], Term::Atom(a) if a.as_str() == "$gen_call"),
        "envelope tag must be $gen_call, got {:?}",
        envelope[0]
    );
    let Term::Tuple(request) = &envelope[2] else {
        panic!("expected RPC request");
    };
    assert_eq!(request.len(), 5, "expected {{call, M, F, Args, Gleader}}");
    assert!(
        matches!(&request[0], Term::Atom(a) if a.as_str() == "call"),
        "request tag must be `call`, got {:?}",
        request[0]
    );
    assert_eq!(
        &request[4],
        &Term::Pid(from.clone()),
        "group leader slot must carry the synthesised originator pid"
    );
    let (Term::Atom(module), Term::Atom(function)) = (&request[1], &request[2]) else {
        panic!("expected module and function atoms");
    };
    (module.as_str(), function.as_str(), request[3].clone())
}

/// Awaits four calls serially and checks the one ordered sent log: each
/// envelope leaves in submission order with the selected arguments. The
/// fixture observes ordering, not driver-task identity (a concurrent-reuse
/// test would need its own interleaving evidence).
#[tokio::test]
async fn sequential_calls_preserve_envelope_order() {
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
    let status = live
        .module_status(&Atom::known("kernel"))
        .await
        .expect("module_status");
    assert_eq!(status, ModuleStatus::Loaded, "module_status reply value");
    live.clear_cache().await.expect("clear_cache");

    let messages = sent.lock().unwrap();
    let targets: Vec<_> = messages.iter().map(call_target).collect();
    assert_eq!(
        targets.iter().map(|(m, f, _)| (*m, *f)).collect::<Vec<_>>(),
        [
            ("code", "all_loaded"),
            ("code", "which"),
            ("code", "module_status"),
            ("code", "clear_cache"),
        ]
    );
    // `which` selects the requested module atom; the zero-argument calls
    // send no arguments.
    let module_arg = proper_list(vec![atom_term("kernel")]);
    let expected: [(&str, Term); 4] = [
        ("all_loaded", Term::Nil),
        ("which", proper_list(vec![atom_term("missing")])),
        ("module_status", module_arg.clone()),
        ("clear_cache", Term::Nil),
    ];
    for ((_, f, args), (expected_fn, expected_args)) in targets.iter().zip(expected.iter()) {
        assert_eq!(*f, *expected_fn, "envelope function mismatch");
        assert_eq!(args, expected_args, "envelope ({expected_fn}) arg mismatch");
    }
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

/// Closing an idle client joins the driver task cleanly and sends no RPC:
/// the shutdown result is `clean` and the sent log stays empty. Pending-work
/// shutdown is a separate concern not covered by this idle fixture.
#[tokio::test]
async fn idle_close_joins_cleanly_without_sending_an_rpc() {
    let (live, sent) = build_live(vec![]);
    let shutdown = live.close().await;
    assert!(shutdown.clean);
    assert!(sent.lock().unwrap().is_empty());
}
