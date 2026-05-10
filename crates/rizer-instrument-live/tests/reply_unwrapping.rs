//! Reply-shape unwrapping tests.
//!
//! Exercises the `{ok, Term}` / `{error, not_enabled}` / malformed /
//! decode-mismatch paths without going through the network. Uses a
//! `ReplyAdapter` that injects canned reply terms as proper alias-send
//! events so the `Rpc` state machine can match them.
//!
//! Per the scope doc DoD: "Reply unwrapping: `{ok, Term}` -> decoded
//! value, `{error, not_enabled}` -> `NotEnabled`, malformed shape ->
//! `UnexpectedReply`, decoded but mismatched ETF -> `Decode { source:
//! InstrumentError::_ }`."

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_instrument_live::{
    Adapter, AllocationsOptions, CarriersOptions, InstrumentLive, InstrumentLiveError,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Mock adapter: captures outgoing RegSend, returns canned alias replies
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
///
/// The Rpc state machine encodes calls as:
/// `RegSend { from, message: {'$gen_call', {FromPid, [alias|Ref]}, ...} }`.
/// We need the `Ref` to synthesise a matching `AliasSend` reply.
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
    /// Canned reply payloads to return, in order.
    replies: Rc<RefCell<VecDeque<Term>>>,
    /// The alias ref extracted from the most recent outgoing RegSend.
    /// Used to build a matching AliasSend event on the next poll.
    pending_alias: Option<(Ref, Pid)>,
    /// Record of all sent messages (for assertions).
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
        // Build the OTP alias-reply shape: {[alias|AliasRef], ReplyTerm}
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

fn build_live(replies: Vec<Term>) -> (InstrumentLive<ReplyAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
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
    let live = InstrumentLive::with_adapter(adapter, rpc, peer_info);
    (live, sent)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// Build a minimal valid `{ok, {HistStart, UnscannedSize, #{}}}` allocations term.
fn valid_allocations_term() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128), // histogram_start
            Term::SmallInteger(0),   // unscanned_size
            Term::Map(vec![]),       // empty origins map
        ]),
    ])
}

/// Build a minimal valid `{ok, {HistStart, []}}` carriers term.
fn valid_carriers_term() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(0), // histogram_start
            Term::Nil,             // empty carriers list
        ]),
    ])
}

fn not_enabled_term() -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term("not_enabled")])
}

// ---------------------------------------------------------------------------
// Tests: allocations reply shapes
// ---------------------------------------------------------------------------

#[test]
fn allocations_ok_decodes_successfully() {
    let (mut live, _sent) = build_live(vec![valid_allocations_term()]);
    let result = live.allocations(&AllocationsOptions::default());
    assert!(result.is_ok(), "expected Ok(Allocations), got {result:?}");
}

#[test]
fn allocations_not_enabled_surfaces_typed_variant() {
    let (mut live, _sent) = build_live(vec![not_enabled_term()]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::NotEnabled {
                call: "instrument:allocations"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[test]
fn allocations_bare_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::UnexpectedReply {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn allocations_bad_inner_term_yields_decode_error() {
    // `{ok, junk}` -- passes the envelope check but fails the parser.
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::Decode {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: carriers reply shapes
// ---------------------------------------------------------------------------

#[test]
fn carriers_ok_decodes_successfully() {
    let (mut live, _sent) = build_live(vec![valid_carriers_term()]);
    let result = live.carriers(&CarriersOptions::default());
    assert!(result.is_ok(), "expected Ok(Carriers), got {result:?}");
}

#[test]
fn carriers_not_enabled_surfaces_typed_variant() {
    let (mut live, _sent) = build_live(vec![not_enabled_term()]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::NotEnabled {
                call: "instrument:carriers"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[test]
fn carriers_bare_atom_reply_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("garbage")]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::UnexpectedReply {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn carriers_bad_inner_term_yields_decode_error() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let (mut live, _sent) = build_live(vec![bad]);
    let err = live.carriers(&CarriersOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentLiveError::Decode {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected Decode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Decode-error does not invalidate connection (Behavioural guarantee 5)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_does_not_prevent_subsequent_call() {
    let bad = Term::Tuple(vec![atom_term("ok"), atom_term("junk")]);
    let good = valid_allocations_term();
    let (mut live, _sent) = build_live(vec![bad, good]);

    let first = live.allocations(&AllocationsOptions::default());
    assert!(
        matches!(first, Err(InstrumentLiveError::Decode { .. })),
        "first call should fail with Decode"
    );

    let second = live.allocations(&AllocationsOptions::default());
    assert!(
        second.is_ok(),
        "second call on same InstrumentLive should succeed; got {second:?}"
    );
}
