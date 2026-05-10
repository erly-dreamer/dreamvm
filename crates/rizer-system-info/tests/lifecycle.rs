//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `system_info -> statistics -> memory -> nodes -> system_flag`
//!   on one `SystemInfoLive` records five RPC envelopes in order
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `SystemInfoLive` does not send any extra envelopes.
//! - After a `DecodeKey` error, the next call still sends a fresh envelope
//!   (connection remains usable per Behavioural guarantee 4).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use rizer_system_info::{
    Adapter, MemoryType, StatisticsKey, SystemFlag, SystemInfoKey, SystemInfoLive,
    SystemInfoLiveError,
};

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
    SystemInfoLive<RecordingAdapter>,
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
    let live = SystemInfoLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn uint(n: i32) -> Term {
    Term::Integer(n)
}

/// A valid system_info reply (integer).
fn si_reply() -> Term {
    uint(4)
}

/// A valid statistics reply (integer for run_queue).
fn stats_reply() -> Term {
    uint(1)
}

/// A valid memory() proplist reply.
fn memory_reply() -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom_term("total"), uint(1024)])],
        tail: Box::new(Term::Nil),
    }
}

/// A valid nodes() reply (empty list).
fn nodes_reply() -> Term {
    Term::Nil
}

/// A valid system_flag reply (previous = false boolean).
fn flag_reply() -> Term {
    atom_term("false")
}

/// Extract the call target `(M, F)` from a RegSend envelope.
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

/// Behavioural guarantee 2: five sequential calls record five envelopes.
/// The call sequence: system_info -> statistics -> memory -> nodes -> system_flag.
#[test]
fn sequential_calls_send_five_envelopes_in_order() {
    let replies = vec![
        si_reply(),
        stats_reply(),
        memory_reply(),
        nodes_reply(),
        flag_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.system_info(SystemInfoKey::SchedulersOnline)
        .expect("system_info");
    live.statistics(StatisticsKey::RunQueue)
        .expect("statistics");
    live.memory().expect("memory");
    live.nodes().expect("nodes");
    live.system_flag(SystemFlag::SchedulerWallTime(true))
        .expect("system_flag");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "system_info");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "statistics");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "erlang");
    assert_eq!(f2, "memory");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "erlang");
    assert_eq!(f3, "nodes");

    let (m4, f4) = extract_call_target(&messages[4]);
    assert_eq!(m4, "erlang");
    assert_eq!(f4, "system_flag");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.borrow();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// Behavioural guarantee 4: a `DecodeKey` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: a tuple (wrong shape for a single integer)
    let bad = Term::Tuple(vec![atom_term("bad")]);
    // Second reply: a valid integer (for a second call)
    let good = uint(8);
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.system_info(SystemInfoKey::SchedulersOnline);
    assert!(
        matches!(first, Err(SystemInfoLiveError::DecodeKey { .. })),
        "first call should fail with DecodeKey, got {first:?}"
    );

    let second = live.system_info(SystemInfoKey::ProcessCount);
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `memory_one` uses the correct function name.
#[test]
fn memory_one_sends_memory_function() {
    let (mut live, sent) = build_live_with_replies(vec![uint(999)]);
    live.memory_one(MemoryType::Total).expect("memory_one");
    let messages = sent.borrow();
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "memory");
}

/// `system_info_many` sends N envelopes for N keys.
#[test]
fn system_info_many_sends_n_envelopes() {
    let replies = vec![uint(4), uint(1000), uint(2000)];
    let (mut live, sent) = build_live_with_replies(replies);
    let keys = &[
        SystemInfoKey::SchedulersOnline,
        SystemInfoKey::ProcessCount,
        SystemInfoKey::AtomCount,
    ];
    live.system_info_many(keys).expect("system_info_many");
    let messages = sent.borrow();
    assert_eq!(messages.len(), 3);
}
