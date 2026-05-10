//! Reply-shape unwrapping tests.
//!
//! Exercises all reply paths without going through the network. Uses a
//! `ReplyAdapter` that injects canned reply terms as proper alias-send
//! events so the `Rpc` state machine can match them.
//!
//! Per the scope doc DoD:
//! - `available()` `true` / `false` atom handling.
//! - `available()` malformed (integer reply) -> `UnexpectedReply`.
//! - `start` returns `true` -> proceeds; reply not `true` -> `UnexpectedReply`.
//! - `stats` returns a valid msacc_data list -> decoded `MsaccData`.
//! - `stats` returns malformed shape -> `UnexpectedReply` or `Decode`.
//! - `Decode` error does not invalidate the connection.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_msacc_live::{Adapter, MsaccLive, MsaccLiveError};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Mock adapter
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

struct ReplyAdapter {
    replies: Rc<RefCell<VecDeque<Term>>>,
    pending_alias: Option<(Ref, Pid)>,
    sent: Rc<RefCell<Vec<DistMessage>>>,
}

impl ReplyAdapter {
    fn new(replies: Vec<Term>) -> (Self, Rc<RefCell<Vec<DistMessage>>>) {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let adapter = Self {
            replies: Rc::new(RefCell::new(VecDeque::from(replies))),
            pending_alias: None,
            sent: sent.clone(),
        };
        (adapter, sent)
    }
}

impl Adapter for ReplyAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        self.pending_alias = extract_alias(&msg);
        self.sent.borrow_mut().push(msg);
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        let Some(reply_term) = self.replies.borrow_mut().pop_front() else {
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

fn build_live(replies: Vec<Term>) -> (MsaccLive<ReplyAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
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
    let (adapter, sent) = ReplyAdapter::new(replies);
    let live = MsaccLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// Build a minimal valid msacc_data list with one scheduler thread.
///
/// Shape: `[#{'$type' => msacc_data, type => scheduler, id => 1,
///            counters => #{sleep => 0}}]`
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

// ---------------------------------------------------------------------------
// available() tests
// ---------------------------------------------------------------------------

#[test]
fn available_true_atom_returns_ok_true() {
    let (mut live, _sent) = build_live(vec![atom_term("true")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(true)),
        "expected Ok(true), got {result:?}"
    );
}

#[test]
fn available_false_atom_returns_ok_false() {
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let result = live.available();
    assert!(
        matches!(result, Ok(false)),
        "expected Ok(false), got {result:?}"
    );
}

#[test]
fn available_integer_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(1)]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn available_tuple_reply_is_unexpected() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("nope")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.available().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:available",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() -- start reply checks
// ---------------------------------------------------------------------------

#[test]
fn sample_start_not_true_yields_unexpected_reply() {
    // start/1 returns false -> UnexpectedReply (spec says -> true always)
    let (mut live, _sent) = build_live(vec![atom_term("false")]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start, got {err:?}"
    );
}

#[test]
fn sample_start_integer_reply_yields_unexpected_reply() {
    let (mut live, _sent) = build_live(vec![Term::SmallInteger(0)]);
    let err = live.sample(Duration::from_millis(1)).unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:start",
                ..
            }
        ),
        "expected UnexpectedReply for start integer reply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stats() / sample() -- stats reply decoding
// ---------------------------------------------------------------------------

#[test]
fn stats_valid_list_decodes_to_msacc_data() {
    let (mut live, _sent) = build_live(vec![valid_msacc_data_list()]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    let data = result.unwrap();
    assert_eq!(data.threads().len(), 1);
}

#[test]
fn stats_empty_list_decodes_to_zero_thread_msacc_data() {
    let (mut live, _sent) = build_live(vec![Term::Nil]);
    let result = live.stats();
    assert!(result.is_ok(), "expected Ok(MsaccData) for empty list");
    assert_eq!(result.unwrap().threads().len(), 0);
}

#[test]
fn stats_malformed_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn stats_tuple_reply_is_unexpected() {
    // instrument-live style {ok, _} does NOT apply to msacc:stats/0
    let bad = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::UnexpectedReply {
                call: "msacc:stats",
                ..
            }
        ),
        "expected UnexpectedReply for tuple reply, got {err:?}"
    );
}

#[test]
fn stats_list_with_malformed_thread_map_yields_decode() {
    // A list, but containing something that is not a valid thread map.
    let bad_thread = Term::SmallInteger(42);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let (mut live, _sent) = build_live(vec![bad_list]);
    let err = live.stats().unwrap_err();
    assert!(
        matches!(
            err,
            MsaccLiveError::Decode {
                call: "msacc:stats",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample() success path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_msacc_data() {
    // Two replies queued: true (from start/1), then the data list (from stats/0).
    let (mut live, _sent) = build_live(vec![atom_term("true"), valid_msacc_data_list()]);
    let result = live.sample(Duration::from_millis(1));
    assert!(result.is_ok(), "expected Ok(MsaccData), got {result:?}");
    assert_eq!(result.unwrap().threads().len(), 1);
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate the connection (BG 5)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    // First stats() call gets a malformed list -> Decode.
    // Second stats() call gets a valid list -> Ok.
    let bad_thread = Term::SmallInteger(99);
    let bad_list = Term::List {
        elements: vec![bad_thread],
        tail: Box::new(Term::Nil),
    };
    let good = valid_msacc_data_list();
    let (mut live, _sent) = build_live(vec![bad_list, good]);

    let first = live.stats();
    assert!(
        matches!(first, Err(MsaccLiveError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.stats();
    assert!(
        second.is_ok(),
        "second call on same MsaccLive should succeed; got {second:?}"
    );
}
