//! Reply-shape unwrapping tests.
//!
//! Per-error-variant coverage: `UnexpectedReply`, `DecodeKey`, `RpcEncode`,
//! `RpcTimeout` (marked slow/ignore), `NodeDown`, `Adapter`.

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
    Adapter, StatisticsKey, SystemFlag, SystemInfoKey, SystemInfoLive, SystemInfoLiveError,
};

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

fn build_live(replies: Vec<Term>) -> SystemInfoLive<ReplyAdapter> {
    make_live(ReplyAdapter::new(replies))
}

fn build_failing_live() -> SystemInfoLive<ReplyAdapter> {
    make_live(ReplyAdapter::failing())
}

fn make_live(adapter: ReplyAdapter) -> SystemInfoLive<ReplyAdapter> {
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
    SystemInfoLive::with_adapter(adapter, rpc, peer_info)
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

// ---------------------------------------------------------------------------
// UnexpectedReply
// ---------------------------------------------------------------------------

/// nodes() with a non-list reply should produce UnexpectedReply.
#[test]
fn unexpected_reply_nodes_non_list() {
    let mut live = build_live(vec![atom_term("garbage")]);
    let err = live.nodes().unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoLiveError::UnexpectedReply {
                call: "erlang:nodes",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// memory() with a non-list reply should produce UnexpectedReply.
#[test]
fn unexpected_reply_memory_non_list() {
    let mut live = build_live(vec![atom_term("garbage")]);
    let err = live.memory().unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoLiveError::UnexpectedReply {
                call: "erlang:memory",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// DecodeKey
// ---------------------------------------------------------------------------

/// system_info with a wrong-shape reply produces DecodeKey.
#[test]
fn decode_key_system_info_wrong_shape() {
    let mut live = build_live(vec![Term::Tuple(vec![atom_term("a"), atom_term("b")])]); // not an integer
    let err = live
        .system_info(SystemInfoKey::SchedulersOnline)
        .unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::DecodeKey { .. }),
        "expected DecodeKey, got {err:?}"
    );
}

/// statistics with wrong shape produces DecodeKey.
#[test]
fn decode_key_statistics_wrong_shape() {
    let mut live = build_live(vec![atom_term("nope")]);
    let err = live.statistics(StatisticsKey::RunQueue).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::DecodeKey { .. }),
        "expected DecodeKey, got {err:?}"
    );
}

/// system_flag with wrong-shape previous value produces DecodeKey.
#[test]
fn decode_key_system_flag_wrong_previous() {
    let mut live = build_live(vec![Term::Tuple(vec![atom_term("x")])]);
    let err = live
        .system_flag(SystemFlag::BacktraceDepth(10))
        .unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::DecodeKey { .. }),
        "expected DecodeKey, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// RpcEncode
// ---------------------------------------------------------------------------

/// `Rpc::new` with creation=0 produces `RpcEncodeError::InvalidLocalCreation`.
/// Converting it wraps into `SystemInfoLiveError::RpcEncode`.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller);
    let rpc_err = result.unwrap_err();
    let wrapped: SystemInfoLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, SystemInfoLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown
// ---------------------------------------------------------------------------

/// Constructing a NodeDown error directly and checking its display.
/// The variant fires in practice when the dist channel closes mid-call.
#[test]
fn node_down_error_displays_call_name() {
    let err = SystemInfoLiveError::NodeDown {
        call: "erlang:system_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:system_info"),
        "NodeDown should display the call name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// RpcTimeout
// ---------------------------------------------------------------------------

#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies -- poll always returns empty.
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

/// Adapter `send` failure surfaces as `SystemInfoLiveError::Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

// Behavioural guarantee 4 (DecodeKey leaves the connection usable) is
// covered by `decode_error_connection_remains_usable` in
// `tests/lifecycle.rs`, which additionally asserts two envelopes were
// sent. Not duplicated here.

// ---------------------------------------------------------------------------
// nodes_with_info: non-list reply is unexpected
// ---------------------------------------------------------------------------

#[test]
fn nodes_with_info_non_list_unexpected() {
    let mut live = build_live(vec![atom_term("bad")]);
    let opts = rizer_system_info::NodesInfoOptions::default();
    let err = live
        .nodes_with_info(rizer_system_info::NodeFilter::Visible, opts)
        .unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// schedulers_online convenience
// ---------------------------------------------------------------------------

#[test]
fn schedulers_online_returns_u32() {
    let mut live = build_live(vec![uint(8)]);
    let n = live.schedulers_online().unwrap();
    assert_eq!(n, 8u32);
}
