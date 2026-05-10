//! Drop-cleanup tests using a recording mock adapter.
//!
//! Per the scope doc DoD: "`Drop` path issues the cleanup RPC:
//! assertion via a fake control-plane Adapter (the rizer-cluster
//! pattern -- mock adapter that records sent envelopes)."

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName};
use rizer_trace_live::{Adapter, Limits, TraceLive};

#[derive(Debug)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock adapter error: {}", self.0)
    }
}

impl std::error::Error for MockError {}

#[derive(Default, Clone)]
struct MockAdapter {
    sent: Rc<RefCell<Vec<DistMessage>>>,
    fail_send: bool,
}

impl Adapter for MockAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        if self.fail_send {
            return Err(MockError("send failed"));
        }
        self.sent.borrow_mut().push(msg);
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        Ok(Vec::new())
    }
}

fn build_test_trace_live() -> (TraceLive<MockAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
    let local_node = NodeName::parse("rizer@127.0.0.1").expect("valid node name");
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let rpc = Rpc::new(local_caller).expect("Rpc::new");
    let peer_info = PeerInfo {
        name: NodeName::parse("target@127.0.0.1").expect("valid node name"),
        creation: 7,
    };
    let adapter = MockAdapter::default();
    let sent = adapter.sent.clone();
    let trace_live = TraceLive::with_adapter(adapter, rpc, peer_info);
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
fn drop_session_sends_stop_clear_envelope() {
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
    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        1,
        "Drop should send exactly one envelope, got {}",
        messages.len()
    );
    let (m, f, args) = extract_call_args(&messages[0]);
    assert_eq!(m, "dbg");
    assert_eq!(f, "stop_clear");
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
    let session = trace_live._test_session(Limits {
        max_events: None,
        max_duration: Some(Duration::from_millis(10)),
        read_timeout: Some(Duration::from_millis(10)),
    });
    let _ = session.stop();
    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        1,
        "stop() sends one envelope; Drop must not send a second",
    );
    let (m, f, _) = extract_call_args(&messages[0]);
    assert_eq!(m, "dbg");
    assert_eq!(f, "stop_clear");
}

#[test]
fn drop_swallows_send_errors() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let rpc = Rpc::new(local_caller).unwrap();
    let peer_info = PeerInfo {
        name: NodeName::parse("target@127.0.0.1").unwrap(),
        creation: 7,
    };
    let adapter = MockAdapter {
        fail_send: true,
        ..Default::default()
    };
    let mut trace_live = TraceLive::with_adapter(adapter, rpc, peer_info);

    // Drop must not panic even when the adapter refuses every send.
    let session = trace_live._test_session(Limits::default());
    drop(session);
    // Reaching here without panicking is the assertion.
}

// Ensure the unused atom helper does not trigger a warning if a
// future test deletes its only use.
#[allow(dead_code)]
fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}
