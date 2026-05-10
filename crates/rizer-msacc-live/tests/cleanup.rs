//! Mock-adapter lifecycle and sequencing tests.
//!
//! Per the scope doc DoD:
//! - `available -> sample -> stats` sequence on one `MsaccLive` records
//!   four envelopes in order (available, start, stats-from-sample, stats).
//! - Drop sends nothing (no cleanup RPC needed).
//! - After a `Decode` error in `stats`, a subsequent `available` still
//!   goes through (connection remains usable, BG 5).

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_msacc_live::{Adapter, MsaccLive, MsaccLiveError};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Ref};

// ---------------------------------------------------------------------------
// RecordingAdapter
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock: {}", self.0)
    }
}

impl std::error::Error for MockError {}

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
    pending_alias: Option<(Ref, rizer_symbols::Pid)>,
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
) -> (MsaccLive<RecordingAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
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
    let live = MsaccLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn valid_msacc_data_list() -> Term {
    let thread_map = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_data")),
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), Term::SmallInteger(1)),
        (
            atom_term("counters"),
            Term::Map(vec![(atom_term("sleep"), Term::SmallInteger(0))]),
        ),
    ]);
    Term::List {
        elements: vec![thread_map],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the M:F from the RPC RegSend envelope.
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

/// `available -> sample -> stats` sequence records four envelopes:
/// available, start (from sample), stats (from sample), stats.
#[test]
fn available_sample_stats_sends_four_envelopes_in_order() {
    let replies = vec![
        atom_term("true"),       // available()
        atom_term("true"),       // sample() -> start/1
        valid_msacc_data_list(), // sample() -> stats/0
        valid_msacc_data_list(), // stats()
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.available().expect("available");
    live.sample(Duration::from_millis(1)).expect("sample");
    live.stats().expect("stats");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "msacc");
    assert_eq!(f0, "available");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "msacc");
    assert_eq!(f1, "start");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "msacc");
    assert_eq!(f2, "stats");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "msacc");
    assert_eq!(f3, "stats");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_sends_no_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC)"
    );
}

/// BG 5: after a Decode error in stats, a subsequent available still goes through.
#[test]
fn decode_error_connection_remains_usable_for_available() {
    // A list containing a non-map element -> Decode from rizer-msacc.
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(42)],
        tail: Box::new(Term::Nil),
    };
    let replies = vec![
        bad_list,          // stats() -> Decode
        atom_term("true"), // available() -> Ok(true)
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    let first = live.stats();
    assert!(
        matches!(first, Err(MsaccLiveError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.available();
    assert!(
        matches!(second, Ok(true)),
        "available after Decode error should succeed; got {second:?}"
    );

    assert_eq!(
        sent.borrow().len(),
        2,
        "two envelopes must have been sent (one per call)"
    );
}

/// `sample(Duration::ZERO)` short-circuits without sending any RPC.
#[test]
fn invalid_window_zero_duration_sends_no_envelope() {
    let (mut live, sent) = build_live_with_replies(vec![]);
    let err = live.sample(Duration::ZERO).unwrap_err();
    assert!(
        matches!(err, MsaccLiveError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.borrow().is_empty(),
        "sample(Duration::ZERO) must not send any RPC"
    );
}
