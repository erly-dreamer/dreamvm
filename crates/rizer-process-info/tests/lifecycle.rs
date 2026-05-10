//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - `list_processes` -> `info` -> `info_items` sequence on one
//!   `ProcessInfoLive` records three RPC envelopes in order
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `ProcessInfoLive` does not send any extra envelopes
//!   (no cleanup RPC -- both BIFs are read-only).
//! - After a `DecodeItem` error, the next call still sends an envelope
//!   (connection remains usable per Behavioural guarantee 7).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_process_info::{Adapter, Item, ProcessInfoLive, ProcessInfoLiveError};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// RecordingAdapter: records sends, returns canned replies
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock: {}", self.0)
    }
}

impl std::error::Error for MockError {}

fn extract_alias(msg: &DistMessage) -> Option<(Ref, Pid)> {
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

struct RecordingAdapter {
    sent: Rc<RefCell<Vec<DistMessage>>>,
    pending_alias: Option<(Ref, Pid)>,
    replies: VecDeque<Term>,
}

impl RecordingAdapter {
    fn new(replies: Vec<Term>, sent: Rc<RefCell<Vec<DistMessage>>>) -> Self {
        Self {
            sent,
            replies: VecDeque::from(replies),
            pending_alias: None,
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
            elements: vec![Term::Atom(atom("alias"))],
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
    ProcessInfoLive<RecordingAdapter>,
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
    let adapter = RecordingAdapter::new(replies, sent.clone());
    let live = ProcessInfoLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 1, 0, 1)
}

/// Build a minimal valid pid-list reply (for `list_processes`).
fn pid_list_reply() -> Term {
    let p = synthetic_pid();
    Term::List {
        elements: vec![Term::Pid(p)],
        tail: Box::new(Term::Nil),
    }
}

/// Build a minimal valid process_info proplist reply with just status.
fn process_info_reply() -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(atom("status")),
            Term::Atom(atom("waiting")),
        ])],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the call target (M, F) from a RegSend envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3);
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
/// `ProcessInfoLive` are supported. Three calls record three envelopes
/// in order.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let replies = vec![pid_list_reply(), process_info_reply(), process_info_reply()];
    let (mut live, sent) = build_live_with_replies(replies);
    let pid = synthetic_pid();

    live.list_processes().expect("list_processes");
    live.info(&pid).expect("info");
    live.info_items(&pid, &[Item::Status]).expect("info_items");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "processes");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "process_info");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "erlang");
    assert_eq!(f2, "process_info");
}

/// Drop does not send any cleanup RPC -- process_info and processes are read-only.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC)"
    );
}

/// Behavioural guarantee 7: a `DecodeItem` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(atom("status")),
            Term::SmallInteger(99), // wrong shape
        ])],
        tail: Box::new(Term::Nil),
    };
    let good = Term::Atom(atom("undefined")); // dead pid -> Ok(None)
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);
    let pid = synthetic_pid();

    let first = live.info_items(&pid, &[Item::Status]);
    assert!(
        matches!(first, Err(ProcessInfoLiveError::DecodeItem { .. })),
        "first call should fail with DecodeItem, got {first:?}"
    );

    let second = live.info(&pid);
    assert!(
        matches!(second, Ok(None)),
        "second call should return Ok(None); got {second:?}"
    );

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent (one per call), got {}",
        messages.len()
    );
}
