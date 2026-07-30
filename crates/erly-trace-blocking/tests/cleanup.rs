//! Drop-cleanup tests using a recording mock adapter.
//!
//! Per the scope doc DoD: "`Drop` path issues the cleanup RPC:
//! assertion via a fake control-plane Adapter (the erly-cluster
//! pattern -- mock adapter that records sent envelopes)."

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use erly_trace_blocking::{Limits, TraceClient};

fn build_test_trace_live() -> (TraceClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(Vec::new());
    let trace_live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (trace_live, sent)
}

fn extract_call_args(msg: &DistMessage) -> (String, String, Term) {
    // RegSend { to_name: "rex",
    //           message: {'$gen_call', From, {call, M, F, A, GLeader}} }
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple, got {message:?}");
    };
    assert_eq!(envelope.len(), 3, "envelope is a 3-tuple");
    let Term::Atom(tag) = &envelope[0] else {
        panic!("envelope tag is an atom");
    };
    assert_eq!(tag.as_str(), "$gen_call");
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert_eq!(request.len(), 5, "request is `{{call, M, F, A, GL}}`");
    let Term::Atom(call_tag) = &request[0] else {
        panic!("call tag is atom");
    };
    assert_eq!(call_tag.as_str(), "call");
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

#[test]
fn drop_session_sends_stop_envelope() {
    let (mut trace_live, sent) = build_test_trace_live();
    {
        let session = trace_live._test_session(Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        });
        // No reads: just drop.
        drop(session);
    }
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "Drop should send exactly one envelope, got {}",
        messages.len()
    );
    let (m, f, args) = extract_call_args(&messages[0]);
    assert_eq!(m, "dbg");
    assert_eq!(f, "stop");
    assert_eq!(args, Term::Nil);
}

#[test]
fn dropping_after_stop_does_not_resend() {
    // Real `stop()` would drive the round-trip; here we cannot reply
    // through the mock, so the call returns RpcTimeout. After `stop()`
    // the cleanup_done flag should still be set so Drop does not fire
    // a second send.
    //
    // We exercise this by manually constructing a session, calling
    // `stop()` (which fails the round-trip due to no replies), and
    // observing exactly one envelope was sent (from `stop`, not Drop).
    let (mut trace_live, sent) = build_test_trace_live();
    trace_live.set_rpc_timeout(Duration::ZERO);
    let session = trace_live._test_session(Limits {
        max_events: None,
        max_duration: Some(Duration::from_millis(10)),
        read_timeout: Some(Duration::from_millis(10)),
    });
    let _ = session.stop();
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "stop() sends one envelope; Drop must not send a second",
    );
    let (m, f, _) = extract_call_args(&messages[0]);
    assert_eq!(m, "dbg");
    assert_eq!(f, "stop");
}

#[test]
fn drop_swallows_send_errors() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut trace_live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    // Drop must not panic even when the adapter refuses every send.
    let session = trace_live._test_session(Limits::default());
    drop(session);
    // Reaching here without panicking is the assertion.
}
