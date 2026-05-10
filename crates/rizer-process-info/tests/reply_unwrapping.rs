//! Reply-shape unwrapping tests.
//!
//! Exercises `undefined` -> `Ok(None)`, list -> decoded `ProcessInfo`,
//! malformed shape -> `UnexpectedReply`, and per-error-variant coverage.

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
// Mock adapter infrastructure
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

struct ReplyAdapter {
    replies: Rc<RefCell<VecDeque<Term>>>,
    pending_alias: Option<(Ref, Pid)>,
    send_error: bool,
}

impl ReplyAdapter {
    fn new(replies: Vec<Term>) -> Self {
        Self {
            replies: Rc::new(RefCell::new(VecDeque::from(replies))),
            pending_alias: None,
            send_error: false,
        }
    }

    fn failing() -> Self {
        Self {
            replies: Rc::new(RefCell::new(VecDeque::new())),
            pending_alias: None,
            send_error: true,
        }
    }
}

impl Adapter for ReplyAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        if self.send_error {
            return Err(MockError("send failure"));
        }
        self.pending_alias = extract_alias(&msg);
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

fn build_live(replies: Vec<Term>) -> ProcessInfoLive<ReplyAdapter> {
    make_live(ReplyAdapter::new(replies))
}

fn build_failing_live() -> ProcessInfoLive<ReplyAdapter> {
    make_live(ReplyAdapter::failing())
}

fn make_live(adapter: ReplyAdapter) -> ProcessInfoLive<ReplyAdapter> {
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
    ProcessInfoLive::with_adapter(adapter, rpc, peer_info)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 42, 0, 1)
}

// ---------------------------------------------------------------------------
// Dead process: `undefined` -> `Ok(None)`
// ---------------------------------------------------------------------------

#[test]
fn undefined_reply_returns_ok_none() {
    let mut live = build_live(vec![Term::Atom(atom("undefined"))]);
    let pid = synthetic_pid();
    let result = live.info(&pid);
    assert!(
        matches!(result, Ok(None)),
        "undefined BIF reply should produce Ok(None), got {result:?}"
    );
}

#[test]
fn info_items_undefined_returns_ok_none() {
    let mut live = build_live(vec![Term::Atom(atom("undefined"))]);
    let pid = synthetic_pid();
    let result = live.info_items(&pid, &[Item::Memory]);
    assert!(matches!(result, Ok(None)));
}

// ---------------------------------------------------------------------------
// Empty list -> Ok(Some(default ProcessInfo))
// ---------------------------------------------------------------------------

#[test]
fn empty_list_reply_returns_ok_some_default() {
    let mut live = build_live(vec![Term::Nil]);
    let pid = synthetic_pid();
    let result = live.info(&pid);
    assert!(matches!(result, Ok(Some(_))));
}

// ---------------------------------------------------------------------------
// Malformed shape -> `UnexpectedReply`
// ---------------------------------------------------------------------------

#[test]
fn bare_non_undefined_atom_is_unexpected() {
    let mut live = build_live(vec![Term::Atom(atom("something_else"))]);
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(
            err,
            ProcessInfoLiveError::UnexpectedReply {
                call: "erlang:process_info",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn tuple_reply_is_unexpected() {
    let t = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
    let mut live = build_live(vec![t]);
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(matches!(err, ProcessInfoLiveError::UnexpectedReply { .. }));
}

#[test]
fn processes_non_list_reply_is_unexpected() {
    let mut live = build_live(vec![Term::Atom(atom("garbage"))]);
    let err = live.list_processes().unwrap_err();
    assert!(
        matches!(
            err,
            ProcessInfoLiveError::UnexpectedReply {
                call: "erlang:processes",
                ..
            }
        ),
        "expected UnexpectedReply for processes, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Per-error-variant coverage
// ---------------------------------------------------------------------------

/// `Adapter` error: the adapter's `send` returns an Err.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout`: the adapter never returns events so the poll loop times out.
/// We use a special no-reply adapter that always returns empty on poll.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued; poll always returns empty.
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(
        matches!(err, ProcessInfoLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown`: surface the error variant directly by constructing it.
/// The variant fires in practice when the dist channel closes mid-call.
#[test]
fn node_down_error_displays_call_name() {
    let err = ProcessInfoLiveError::NodeDown {
        call: "erlang:process_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:process_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcEncode`: creation == 0 causes `Rpc::new` to fail but we bypass that.
/// Instead, build a `Rpc` with creation=1, then check `from` for the error.
/// The real trigger is `LocalCaller { creation: 0 }` -- verify it rejects.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0, // triggers RpcEncodeError::InvalidLocalCreation
    };
    let result = Rpc::new(local_caller);
    let rpc_err = result.unwrap_err();
    let wrapped: ProcessInfoLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, ProcessInfoLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}

/// `DecodeItem`: proplist arrives but a specific item's value is malformed.
#[test]
fn decode_item_error_surfaces_for_malformed_item_value() {
    let bad_proplist = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(atom("status")),
            Term::SmallInteger(99), // expected an atom
        ])],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![bad_proplist]);
    let pid = synthetic_pid();
    let err = live.info_items(&pid, &[Item::Status]).unwrap_err();
    assert!(
        matches!(
            err,
            ProcessInfoLiveError::DecodeItem {
                item: Item::Status,
                ..
            }
        ),
        "expected DecodeItem for status, got {err:?}"
    );
}

/// `UnexpectedReply`: a malformed proplist element (not a 2-tuple) inside a list.
#[test]
fn unexpected_reply_for_malformed_proplist_element() {
    let bad_proplist = Term::List {
        elements: vec![Term::SmallInteger(42)], // not a {key, value} tuple
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![bad_proplist]);
    let pid = synthetic_pid();
    let err = live.info(&pid).unwrap_err();
    assert!(matches!(err, ProcessInfoLiveError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// list_processes: empty list and pid list
// ---------------------------------------------------------------------------

#[test]
fn list_processes_empty() {
    let mut live = build_live(vec![Term::Nil]);
    let pids = live.list_processes().unwrap();
    assert!(pids.is_empty());
}

#[test]
fn list_processes_with_pids() {
    let p = synthetic_pid();
    let pid_list = Term::List {
        elements: vec![Term::Pid(p.clone())],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![pid_list]);
    let pids = live.list_processes().unwrap();
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], p);
}

#[test]
fn list_processes_non_pid_element_is_unexpected() {
    let bad = Term::List {
        elements: vec![Term::SmallInteger(1)],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![bad]);
    let err = live.list_processes().unwrap_err();
    assert!(matches!(err, ProcessInfoLiveError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// Decode error does not invalidate connection (behavioural guarantee 7)
// ---------------------------------------------------------------------------

#[test]
fn decode_error_leaves_connection_usable() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(atom("status")),
            Term::SmallInteger(99),
        ])],
        tail: Box::new(Term::Nil),
    };
    let good = Term::Atom(atom("undefined")); // dead process -> Ok(None)
    let mut live = build_live(vec![bad, good]);
    let pid = synthetic_pid();

    let first = live.info_items(&pid, &[Item::Status]);
    assert!(
        matches!(first, Err(ProcessInfoLiveError::DecodeItem { .. })),
        "first call: expected DecodeItem, got {first:?}"
    );

    let second = live.info(&pid);
    assert!(
        matches!(second, Ok(None)),
        "second call: expected Ok(None), got {second:?}"
    );
}
