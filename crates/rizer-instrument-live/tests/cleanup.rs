//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - `allocations` -> `carriers` -> `allocations` sequence on one
//!   `InstrumentLive` records three RPC envelopes in order
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `InstrumentLive` does not send any extra envelopes
//!   (no cleanup RPC -- both BIFs are read-only).
//! - After a `Decode` error, the next call still sends an envelope
//!   (connection remains usable per Behavioural guarantee 5).

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_instrument_live::{
    Adapter, AllocationsOptions, CarriersOptions, InstrumentLive, InstrumentLiveError,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Ref};

// ---------------------------------------------------------------------------
// RecordingAdapter: records sends, returns alias replies from a queue
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock: {}", self.0)
    }
}

impl std::error::Error for MockError {}

/// Extract the alias ref and sender pid from a `RegSend` RPC envelope.
fn extract_alias(msg: &DistMessage) -> Option<(Ref, rizer_symbols::Pid)> {
    let DistMessage::RegSend { from, message, .. } = msg else {
        return None;
    };
    let Term::Tuple(elems) = message else {
        return None;
    };
    let Term::Tuple(from_with_alias) = elems.get(1)? else {
        return None;
    };
    let Term::List { elements, tail } = from_with_alias.get(1)? else {
        return None;
    };
    if elements.len() != 1 {
        return None;
    }
    let Term::Reference(alias_ref) = tail.as_ref() else {
        return None;
    };
    Some((alias_ref.clone(), from.clone()))
}

#[derive(Default)]
struct RecordingAdapter {
    sent: Rc<RefCell<Vec<DistMessage>>>,
    /// Alias extracted from the last outgoing RegSend; used to build
    /// the matching AliasSend reply.
    pending_alias: Option<(Ref, rizer_symbols::Pid)>,
    /// Canned reply terms, one per expected call.
    replies: std::collections::VecDeque<Term>,
}

impl RecordingAdapter {
    fn with_replies(replies: Vec<Term>, sent: Rc<RefCell<Vec<DistMessage>>>) -> Self {
        Self {
            sent,
            replies: std::collections::VecDeque::from(replies),
            ..Default::default()
        }
    }
}

impl Adapter for RecordingAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        self.pending_alias = extract_alias(&msg);
        self.sent.borrow_mut().push(msg);
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        let Some(reply_term) = self.replies.pop_front() else {
            return Ok(vec![]);
        };
        let Some((alias, from)) = self.pending_alias.take() else {
            return Ok(vec![]);
        };
        let tag = Term::List {
            elements: vec![atom_term("alias")],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        let message = Term::Tuple(vec![tag, reply_term]);
        Ok(vec![DistEvent::Message(DistMessage::AliasSend {
            from,
            alias,
            message,
        })])
    }
}

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (
    InstrumentLive<RecordingAdapter>,
    Rc<RefCell<Vec<DistMessage>>>,
) {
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
    let sent = Rc::new(RefCell::new(Vec::new()));
    let adapter = RecordingAdapter::with_replies(replies, sent.clone());
    let live = InstrumentLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn valid_allocations_reply() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128),
            Term::SmallInteger(0),
            Term::Map(vec![]),
        ]),
    ])
}

fn valid_carriers_reply() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![Term::SmallInteger(0), Term::Nil]),
    ])
}

fn extract_call_target(msg: &DistMessage) -> (String, String) {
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
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3, "request has at least 3 elements");
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Behavioural guarantee 2: multiple sequential calls on the same
/// `InstrumentLive` are supported. Three calls record three envelopes
/// in order.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![
        valid_allocations_reply(),
        valid_carriers_reply(),
        valid_allocations_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.allocations(&AllocationsOptions::default())
        .expect("alloc 1");
    live.carriers(&CarriersOptions::default())
        .expect("carriers");
    live.allocations(&AllocationsOptions::default())
        .expect("alloc 2");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "instrument");
    assert_eq!(f0, "allocations");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "instrument");
    assert_eq!(f1, "carriers");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "instrument");
    assert_eq!(f2, "allocations");
}

/// Drop does not send any cleanup RPC -- both BIFs are read-only.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC needed)"
    );
}

/// Behavioural guarantee 5: a `Decode` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let good = valid_allocations_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.allocations(&AllocationsOptions::default());
    assert!(
        matches!(first, Err(InstrumentLiveError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.allocations(&AllocationsOptions::default());
    assert!(second.is_ok(), "second call should succeed; got {second:?}");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent (one per call)"
    );
}
