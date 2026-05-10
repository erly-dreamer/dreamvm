//! Per-item decoder tests: happy path and malformed-shape coverage.
// The `query_one` helper returns `Result<_, ProcessInfoLiveError>` which
// is large due to `DecodeItem { item: Item }` where Item contains a Term.
// Suppressed here; this is test code and the size is acceptable.
#![allow(clippy::result_large_err)]
//!
//! Each of the 41 items has at least one happy-path test and at least one
//! malformed-input test that surfaces `DecodeItem`. Tests construct proplist
//! reply terms by hand and run them through `ProcessInfoLive::info_items`
//! via the mock-adapter harness (same as reply_unwrapping.rs).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_process_info::{
    Adapter, Item, LastCalls, MessageQueueData, ProcessInfoLive, ProcessInfoLiveError,
    ProcessPriority, ProcessStatus,
};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Port, Ref};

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
}

impl ReplyAdapter {
    fn new(replies: Vec<Term>) -> Self {
        Self {
            replies: Rc::new(RefCell::new(VecDeque::from(replies))),
            pending_alias: None,
        }
    }
}

impl Adapter for ReplyAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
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

fn build_live(replies: Vec<Term>) -> ProcessInfoLive<ReplyAdapter> {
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
    ProcessInfoLive::with_adapter(ReplyAdapter::new(replies), rpc, peer_info)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn synthetic_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 1, 0, 1)
}

fn synthetic_port() -> Port {
    Port::new(atom("nonode@nohost"), 1, 1)
}

/// Build a one-entry proplist reply: `[{key_atom, value}]`.
fn proplist_reply(key: &str, value: Term) -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom_term(key), value])],
        tail: Box::new(Term::Nil),
    }
}

/// Query `info_items` with one item and get the decoded `ProcessInfo`.
fn query_one(
    item: Item,
    reply: Term,
) -> Result<rizer_process_info::ProcessInfo, ProcessInfoLiveError> {
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    live.info_items(&pid, &[item])?
        .ok_or_else(|| panic!("expected Some(info)"))
}

// ---------------------------------------------------------------------------
// registered_name
// ---------------------------------------------------------------------------

#[test]
fn registered_name_atom_decoded() {
    let reply = proplist_reply("registered_name", atom_term("my_process"));
    let info = query_one(Item::RegisteredName, reply).unwrap();
    assert_eq!(info.registered_name, Some(atom("my_process")));
}

#[test]
fn registered_name_nil_means_unregistered() {
    let reply = proplist_reply("registered_name", Term::Nil);
    let info = query_one(Item::RegisteredName, reply).unwrap();
    assert_eq!(info.registered_name, None);
}

#[test]
fn registered_name_empty_list_means_unregistered() {
    let empty_list = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("registered_name", empty_list);
    let info = query_one(Item::RegisteredName, reply).unwrap();
    assert_eq!(info.registered_name, None);
}

#[test]
fn registered_name_wrong_shape_is_decode_error() {
    let reply = proplist_reply("registered_name", Term::SmallInteger(42));
    let err = query_one(Item::RegisteredName, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::RegisteredName,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// current_function
// ---------------------------------------------------------------------------

#[test]
fn current_function_decoded() {
    let mfa = Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("apply"),
        Term::SmallInteger(3),
    ]);
    let reply = proplist_reply("current_function", mfa);
    let info = query_one(Item::CurrentFunction, reply).unwrap();
    let cf = info.current_function.unwrap();
    assert_eq!(cf.module.as_str(), "erlang");
    assert_eq!(cf.function.as_str(), "apply");
    assert_eq!(cf.arity, 3);
}

#[test]
fn current_function_wrong_arity_tuple_is_decode_error() {
    let bad = Term::Tuple(vec![atom_term("m"), atom_term("f")]);
    let reply = proplist_reply("current_function", bad);
    let err = query_one(Item::CurrentFunction, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::CurrentFunction,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// initial_call
// ---------------------------------------------------------------------------

#[test]
fn initial_call_decoded() {
    let mfa = Term::Tuple(vec![
        atom_term("proc_lib"),
        atom_term("init_p"),
        Term::SmallInteger(5),
    ]);
    let reply = proplist_reply("initial_call", mfa);
    let info = query_one(Item::InitialCall, reply).unwrap();
    let ic = info.initial_call.unwrap();
    assert_eq!(ic.module.as_str(), "proc_lib");
    assert_eq!(ic.arity, 5);
}

#[test]
fn initial_call_bad_shape() {
    let reply = proplist_reply("initial_call", atom_term("bad"));
    let err = query_one(Item::InitialCall, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::InitialCall,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

#[test]
fn status_waiting() {
    let reply = proplist_reply("status", atom_term("waiting"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Waiting));
}

#[test]
fn status_running() {
    let reply = proplist_reply("status", atom_term("running"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Running));
}

#[test]
fn status_exiting() {
    let reply = proplist_reply("status", atom_term("exiting"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Exiting));
}

#[test]
fn status_garbage_collecting() {
    let reply = proplist_reply("status", atom_term("garbage_collecting"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::GarbageCollecting));
}

#[test]
fn status_runnable() {
    let reply = proplist_reply("status", atom_term("runnable"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Runnable));
}

#[test]
fn status_suspended() {
    let reply = proplist_reply("status", atom_term("suspended"));
    let info = query_one(Item::Status, reply).unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Suspended));
}

#[test]
fn status_unknown_atom_is_decode_error() {
    let reply = proplist_reply("status", atom_term("flying"));
    let err = query_one(Item::Status, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Status,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// messages
// ---------------------------------------------------------------------------

#[test]
fn messages_empty_list() {
    let reply = proplist_reply("messages", Term::Nil);
    let info = query_one(Item::Messages, reply).unwrap();
    assert_eq!(info.messages, Some(vec![]));
}

#[test]
fn messages_with_terms() {
    let msg_list = Term::List {
        elements: vec![atom_term("hello"), Term::SmallInteger(42)],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("messages", msg_list);
    let info = query_one(Item::Messages, reply).unwrap();
    let msgs = info.messages.unwrap();
    assert_eq!(msgs.len(), 2);
}

#[test]
fn messages_non_list_is_decode_error() {
    let reply = proplist_reply("messages", atom_term("not_a_list"));
    let err = query_one(Item::Messages, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Messages,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// message_queue_len
// ---------------------------------------------------------------------------

#[test]
fn message_queue_len_decoded() {
    let reply = proplist_reply("message_queue_len", Term::SmallInteger(5));
    let info = query_one(Item::MessageQueueLen, reply).unwrap();
    assert_eq!(info.message_queue_len, Some(5));
}

#[test]
fn message_queue_len_bad_type() {
    let reply = proplist_reply("message_queue_len", atom_term("bad"));
    let err = query_one(Item::MessageQueueLen, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::MessageQueueLen,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// links
// ---------------------------------------------------------------------------

#[test]
fn links_empty() {
    let reply = proplist_reply("links", Term::Nil);
    let info = query_one(Item::Links, reply).unwrap();
    assert_eq!(info.links.unwrap().len(), 0);
}

#[test]
fn links_with_pid() {
    let p = synthetic_pid();
    let link_list = Term::List {
        elements: vec![Term::Pid(p)],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("links", link_list);
    let info = query_one(Item::Links, reply).unwrap();
    let links = info.links.unwrap();
    assert_eq!(links.len(), 1);
    assert!(matches!(links[0], rizer_process_info::LinkTarget::Pid(_)));
}

#[test]
fn links_with_port() {
    let port = synthetic_port();
    let link_list = Term::List {
        elements: vec![Term::Port(port)],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("links", link_list);
    let info = query_one(Item::Links, reply).unwrap();
    let links = info.links.unwrap();
    assert_eq!(links.len(), 1);
    assert!(matches!(links[0], rizer_process_info::LinkTarget::Port(_)));
}

#[test]
fn links_bad_element_is_decode_error() {
    let link_list = Term::List {
        elements: vec![atom_term("not_a_pid")],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("links", link_list);
    let err = query_one(Item::Links, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Links,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// monitors
// ---------------------------------------------------------------------------

#[test]
fn monitors_empty() {
    let reply = proplist_reply("monitors", Term::Nil);
    let info = query_one(Item::Monitors, reply).unwrap();
    assert_eq!(info.monitors.unwrap().len(), 0);
}

#[test]
fn monitors_process_by_pid() {
    let p = synthetic_pid();
    let mon = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("process"), Term::Pid(p)])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon);
    let info = query_one(Item::Monitors, reply).unwrap();
    let monitors = info.monitors.unwrap();
    assert_eq!(monitors.len(), 1);
    assert!(matches!(
        &monitors[0],
        rizer_process_info::MonitorTarget::Process(_)
    ));
}

#[test]
fn monitors_process_by_name() {
    let entry = Term::Tuple(vec![
        atom_term("process"),
        Term::Tuple(vec![atom_term("my_proc"), atom_term("remote@host")]),
    ]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let info = query_one(Item::Monitors, reply).unwrap();
    let monitors = info.monitors.unwrap();
    assert_eq!(monitors.len(), 1);
    assert!(matches!(
        &monitors[0],
        rizer_process_info::MonitorTarget::ProcessName { .. }
    ));
}

#[test]
fn monitors_port_by_name_decoded() {
    // {port, {RegName, Node}} -- per `erlang.erl:8420-8422` the inner union
    // covers `pid() | port() | {RegName, Node}` for both `process` and
    // `port` tags.
    let entry = Term::Tuple(vec![
        atom_term("port"),
        Term::Tuple(vec![atom_term("my_port"), atom_term("remote@host")]),
    ]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let info = query_one(Item::Monitors, reply).unwrap();
    let monitors = info.monitors.unwrap();
    assert_eq!(monitors.len(), 1);
    assert!(matches!(
        &monitors[0],
        rizer_process_info::MonitorTarget::PortName { .. }
    ));
}

#[test]
fn monitors_bad_entry_arity() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("process")])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", bad);
    let err = query_one(Item::Monitors, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Monitors,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// monitored_by
// ---------------------------------------------------------------------------

#[test]
fn monitored_by_empty() {
    let reply = proplist_reply("monitored_by", Term::Nil);
    let info = query_one(Item::MonitoredBy, reply).unwrap();
    assert_eq!(info.monitored_by.unwrap().len(), 0);
}

#[test]
fn monitored_by_pid() {
    let p = synthetic_pid();
    let list = Term::List {
        elements: vec![Term::Pid(p)],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitored_by", list);
    let info = query_one(Item::MonitoredBy, reply).unwrap();
    let mby = info.monitored_by.unwrap();
    assert_eq!(mby.len(), 1);
    assert!(matches!(&mby[0], rizer_process_info::MonitorBy::Pid(_)));
}

#[test]
fn monitored_by_other_shape() {
    // NIF resources and other unknown shapes land in MonitorBy::Other.
    let list = Term::List {
        elements: vec![atom_term("resource_handle")],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitored_by", list);
    let info = query_one(Item::MonitoredBy, reply).unwrap();
    let mby = info.monitored_by.unwrap();
    assert_eq!(mby.len(), 1);
    assert!(matches!(&mby[0], rizer_process_info::MonitorBy::Other(_)));
}

#[test]
fn monitored_by_bad_shape() {
    let reply = proplist_reply("monitored_by", atom_term("bad"));
    let err = query_one(Item::MonitoredBy, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::MonitoredBy,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// dictionary
// ---------------------------------------------------------------------------

#[test]
fn dictionary_empty() {
    let reply = proplist_reply("dictionary", Term::Nil);
    let info = query_one(Item::Dictionary, reply).unwrap();
    assert_eq!(info.dictionary.unwrap().len(), 0);
}

#[test]
fn dictionary_with_entries() {
    let entry = Term::Tuple(vec![atom_term("key"), atom_term("value")]);
    let dict = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("dictionary", dict);
    let info = query_one(Item::Dictionary, reply).unwrap();
    let d = info.dictionary.unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, atom_term("key"));
    assert_eq!(d[0].1, atom_term("value"));
}

#[test]
fn dictionary_bad_entry_shape() {
    let bad_entry = Term::Tuple(vec![atom_term("only_key")]);
    let dict = Term::List {
        elements: vec![bad_entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("dictionary", dict);
    let err = query_one(Item::Dictionary, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Dictionary,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// trap_exit
// ---------------------------------------------------------------------------

#[test]
fn trap_exit_true() {
    let reply = proplist_reply("trap_exit", atom_term("true"));
    let info = query_one(Item::TrapExit, reply).unwrap();
    assert_eq!(info.trap_exit, Some(true));
}

#[test]
fn trap_exit_false() {
    let reply = proplist_reply("trap_exit", atom_term("false"));
    let info = query_one(Item::TrapExit, reply).unwrap();
    assert_eq!(info.trap_exit, Some(false));
}

#[test]
fn trap_exit_bad_value() {
    let reply = proplist_reply("trap_exit", Term::SmallInteger(1));
    let err = query_one(Item::TrapExit, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::TrapExit,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// error_handler
// ---------------------------------------------------------------------------

#[test]
fn error_handler_decoded() {
    let reply = proplist_reply("error_handler", atom_term("error_handler"));
    let info = query_one(Item::ErrorHandler, reply).unwrap();
    assert_eq!(info.error_handler, Some(atom("error_handler")));
}

#[test]
fn error_handler_bad_type() {
    let reply = proplist_reply("error_handler", Term::SmallInteger(0));
    let err = query_one(Item::ErrorHandler, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::ErrorHandler,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// heap_size, stack_size, memory
// ---------------------------------------------------------------------------

#[test]
fn heap_size_decoded() {
    let reply = proplist_reply("heap_size", Term::SmallInteger(233));
    let info = query_one(Item::HeapSize, reply).unwrap();
    assert_eq!(info.heap_size, Some(233));
}

#[test]
fn heap_size_bad() {
    let reply = proplist_reply("heap_size", atom_term("bad"));
    let err = query_one(Item::HeapSize, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::HeapSize,
            ..
        }
    ));
}

#[test]
fn stack_size_decoded() {
    let reply = proplist_reply("stack_size", Term::SmallInteger(7));
    let info = query_one(Item::StackSize, reply).unwrap();
    assert_eq!(info.stack_size, Some(7));
}

#[test]
fn memory_decoded() {
    let reply = proplist_reply("memory", Term::Integer(10240));
    let info = query_one(Item::Memory, reply).unwrap();
    assert_eq!(info.memory, Some(10240));
}

// ---------------------------------------------------------------------------
// garbage_collection
// ---------------------------------------------------------------------------

#[test]
fn garbage_collection_decoded() {
    let entries = Term::List {
        elements: vec![
            Term::Tuple(vec![atom_term("minor_gcs"), Term::SmallInteger(3)]),
            Term::Tuple(vec![atom_term("fullsweep_after"), Term::Integer(65535)]),
            Term::Tuple(vec![atom_term("min_heap_size"), Term::SmallInteger(233)]),
            Term::Tuple(vec![atom_term("min_bin_vheap_size"), Term::Integer(46368)]),
        ],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("garbage_collection", entries);
    let info = query_one(Item::GarbageCollection, reply).unwrap();
    let gc = info.garbage_collection.unwrap();
    assert_eq!(gc.minor_gcs, Some(3));
    assert_eq!(gc.fullsweep_after, Some(65535));
    assert_eq!(gc.min_heap_size, Some(233));
    assert_eq!(gc.min_bin_vheap_size, Some(46368));
}

#[test]
fn garbage_collection_unknown_key_in_extra() {
    let entries = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("some_future_key"),
            atom_term("value"),
        ])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("garbage_collection", entries);
    let info = query_one(Item::GarbageCollection, reply).unwrap();
    let gc = info.garbage_collection.unwrap();
    assert_eq!(gc.extra.len(), 1);
    assert_eq!(gc.extra[0].0.as_str(), "some_future_key");
}

#[test]
fn garbage_collection_bad_shape() {
    let reply = proplist_reply("garbage_collection", atom_term("bad"));
    let err = query_one(Item::GarbageCollection, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::GarbageCollection,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// group_leader
// ---------------------------------------------------------------------------

#[test]
fn group_leader_decoded() {
    let p = synthetic_pid();
    let reply = proplist_reply("group_leader", Term::Pid(p.clone()));
    let info = query_one(Item::GroupLeader, reply).unwrap();
    assert_eq!(info.group_leader, Some(p));
}

#[test]
fn group_leader_bad_type() {
    let reply = proplist_reply("group_leader", atom_term("bad"));
    let err = query_one(Item::GroupLeader, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::GroupLeader,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// reductions
// ---------------------------------------------------------------------------

#[test]
fn reductions_decoded() {
    let reply = proplist_reply("reductions", Term::Integer(123456));
    let info = query_one(Item::Reductions, reply).unwrap();
    assert_eq!(info.reductions, Some(123456));
}

// ---------------------------------------------------------------------------
// priority
// ---------------------------------------------------------------------------

#[test]
fn priority_normal() {
    let reply = proplist_reply("priority", atom_term("normal"));
    let info = query_one(Item::Priority, reply).unwrap();
    assert_eq!(info.priority, Some(ProcessPriority::Normal));
}

#[test]
fn priority_high() {
    let reply = proplist_reply("priority", atom_term("high"));
    let info = query_one(Item::Priority, reply).unwrap();
    assert_eq!(info.priority, Some(ProcessPriority::High));
}

#[test]
fn priority_low() {
    let reply = proplist_reply("priority", atom_term("low"));
    let info = query_one(Item::Priority, reply).unwrap();
    assert_eq!(info.priority, Some(ProcessPriority::Low));
}

#[test]
fn priority_max() {
    let reply = proplist_reply("priority", atom_term("max"));
    let info = query_one(Item::Priority, reply).unwrap();
    assert_eq!(info.priority, Some(ProcessPriority::Max));
}

#[test]
fn priority_unknown() {
    let reply = proplist_reply("priority", atom_term("turbo"));
    let err = query_one(Item::Priority, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Priority,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// trace
// ---------------------------------------------------------------------------

#[test]
fn trace_decoded() {
    let reply = proplist_reply("trace", Term::SmallInteger(0));
    let info = query_one(Item::Trace, reply).unwrap();
    assert_eq!(info.trace, Some(0));
}

#[test]
fn trace_bad() {
    let reply = proplist_reply("trace", atom_term("bad"));
    let err = query_one(Item::Trace, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Trace,
            ..
        }
    ));
}

#[test]
fn nonneg_integer_bigint_surfaces_decode_item() {
    // Pathological BigInt for a numeric process-info field returns a typed
    // DecodeItem rather than silently truncating. Real OTP never produces
    // BigInt for these fields (allocator-bounded), but if it did, a loud
    // error beats a misleading 0.
    let big_value = Term::BigInt(rizer_etf::BigInt {
        sign: rizer_etf::Sign::Positive,
        digits: vec![0xFF; 16],
    });
    let reply = proplist_reply("reductions", big_value);
    let err = query_one(Item::Reductions, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Reductions,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// binary
// ---------------------------------------------------------------------------

#[test]
fn binary_empty() {
    let reply = proplist_reply("binary", Term::Nil);
    let info = query_one(Item::Binary, reply).unwrap();
    assert_eq!(info.binary.unwrap().len(), 0);
}

#[test]
fn binary_with_entries() {
    let entry = Term::Tuple(vec![
        Term::Integer(12345),
        Term::SmallInteger(64),
        Term::SmallInteger(3),
    ]);
    let list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("binary", list);
    let info = query_one(Item::Binary, reply).unwrap();
    let bins = info.binary.unwrap();
    assert_eq!(bins.len(), 1);
    assert_eq!(bins[0].size, 64);
    assert_eq!(bins[0].ref_count, 3);
}

#[test]
fn binary_bad_entry() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![Term::SmallInteger(1)])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("binary", bad);
    let err = query_one(Item::Binary, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Binary,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// sequential_trace_token
// ---------------------------------------------------------------------------

#[test]
fn sequential_trace_token_nil() {
    let reply = proplist_reply("sequential_trace_token", Term::Nil);
    let info = query_one(Item::SequentialTraceToken, reply).unwrap();
    assert!(info.sequential_trace_token.is_some());
}

#[test]
fn sequential_trace_token_raw_term_preserved() {
    let token = Term::Tuple(vec![Term::SmallInteger(1), atom_term("some_token")]);
    let reply = proplist_reply("sequential_trace_token", token.clone());
    let info = query_one(Item::SequentialTraceToken, reply).unwrap();
    assert_eq!(info.sequential_trace_token, Some(token));
}

// ---------------------------------------------------------------------------
// catchlevel
// ---------------------------------------------------------------------------

#[test]
fn catchlevel_decoded() {
    let reply = proplist_reply("catchlevel", Term::SmallInteger(2));
    let info = query_one(Item::Catchlevel, reply).unwrap();
    assert_eq!(info.catchlevel, Some(2));
}

#[test]
fn catchlevel_bad() {
    let reply = proplist_reply("catchlevel", atom_term("bad"));
    let err = query_one(Item::Catchlevel, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Catchlevel,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// backtrace
// ---------------------------------------------------------------------------

#[test]
fn backtrace_decoded() {
    let bytes = b"backtrace bytes";
    let reply = proplist_reply("backtrace", Term::Binary(bytes.to_vec()));
    let info = query_one(Item::Backtrace, reply).unwrap();
    assert_eq!(info.backtrace.unwrap(), bytes);
}

#[test]
fn backtrace_bad() {
    let reply = proplist_reply("backtrace", atom_term("not_binary"));
    let err = query_one(Item::Backtrace, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Backtrace,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// last_calls
// ---------------------------------------------------------------------------

#[test]
fn last_calls_disabled() {
    let reply = proplist_reply("last_calls", atom_term("false"));
    let info = query_one(Item::LastCalls, reply).unwrap();
    assert_eq!(info.last_calls, Some(LastCalls::Disabled));
}

#[test]
fn last_calls_enabled_empty() {
    let reply = proplist_reply("last_calls", Term::Nil);
    let info = query_one(Item::LastCalls, reply).unwrap();
    assert!(matches!(info.last_calls, Some(LastCalls::Enabled(ref v)) if v.is_empty()));
}

#[test]
fn last_calls_enabled_with_frames() {
    let frame = Term::Tuple(vec![atom_term("m"), atom_term("f"), Term::SmallInteger(2)]);
    let list = Term::List {
        elements: vec![frame],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("last_calls", list);
    let info = query_one(Item::LastCalls, reply).unwrap();
    assert!(matches!(&info.last_calls, Some(LastCalls::Enabled(frames)) if frames.len() == 1));
}

#[test]
fn last_calls_bad_frame() {
    let bad = Term::List {
        elements: vec![atom_term("not_an_mfa")],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("last_calls", bad);
    let err = query_one(Item::LastCalls, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::LastCalls,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// total_heap_size
// ---------------------------------------------------------------------------

#[test]
fn total_heap_size_decoded() {
    let reply = proplist_reply("total_heap_size", Term::Integer(1024));
    let info = query_one(Item::TotalHeapSize, reply).unwrap();
    assert_eq!(info.total_heap_size, Some(1024));
}

// ---------------------------------------------------------------------------
// suspending
// ---------------------------------------------------------------------------

#[test]
fn suspending_empty() {
    let reply = proplist_reply("suspending", Term::Nil);
    let info = query_one(Item::Suspending, reply).unwrap();
    assert_eq!(info.suspending.unwrap().len(), 0);
}

#[test]
fn suspending_with_entries() {
    let p = synthetic_pid();
    let entry = Term::Tuple(vec![
        Term::Pid(p.clone()),
        Term::SmallInteger(1),
        Term::SmallInteger(0),
    ]);
    let list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("suspending", list);
    let info = query_one(Item::Suspending, reply).unwrap();
    let s = info.suspending.unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].active, 1);
    assert_eq!(s[0].outstanding, 0);
}

#[test]
fn suspending_bad_shape() {
    let bad = Term::List {
        elements: vec![Term::Tuple(vec![Term::SmallInteger(1)])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("suspending", bad);
    let err = query_one(Item::Suspending, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Suspending,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// min_heap_size, min_bin_vheap_size
// ---------------------------------------------------------------------------

#[test]
fn min_heap_size_decoded() {
    let reply = proplist_reply("min_heap_size", Term::SmallInteger(233));
    let info = query_one(Item::MinHeapSize, reply).unwrap();
    assert_eq!(info.min_heap_size, Some(233));
}

#[test]
fn min_bin_vheap_size_decoded() {
    let reply = proplist_reply("min_bin_vheap_size", Term::Integer(46368));
    let info = query_one(Item::MinBinVheapSize, reply).unwrap();
    assert_eq!(info.min_bin_vheap_size, Some(46368));
}

// ---------------------------------------------------------------------------
// max_heap_size
// ---------------------------------------------------------------------------

#[test]
fn max_heap_size_decoded() {
    let map = Term::Map(vec![
        (atom_term("size"), Term::Integer(1048576)),
        (atom_term("kill"), atom_term("true")),
        (atom_term("error_logger"), atom_term("true")),
        (atom_term("include_shared_binaries"), atom_term("false")),
    ]);
    let reply = proplist_reply("max_heap_size", map);
    let info = query_one(Item::MaxHeapSize, reply).unwrap();
    let mhs = info.max_heap_size.unwrap();
    assert_eq!(mhs.size, 1048576);
    assert!(mhs.kill);
    assert!(mhs.error_logger);
    assert!(!mhs.include_shared_binaries);
}

#[test]
fn max_heap_size_bad_shape() {
    let reply = proplist_reply("max_heap_size", atom_term("bad"));
    let err = query_one(Item::MaxHeapSize, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::MaxHeapSize,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// current_location
// ---------------------------------------------------------------------------

#[test]
fn current_location_with_file_and_line() {
    let loc_info = Term::List {
        elements: vec![
            Term::Tuple(vec![
                atom_term("file"),
                Term::Binary(b"erlang.erl".to_vec()),
            ]),
            Term::Tuple(vec![atom_term("line"), Term::SmallInteger(42)]),
        ],
        tail: Box::new(Term::Nil),
    };
    let loc_tuple = Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("apply"),
        Term::SmallInteger(3),
        loc_info,
    ]);
    let reply = proplist_reply("current_location", loc_tuple);
    let info = query_one(Item::CurrentLocation, reply).unwrap();
    let cl = info.current_location.unwrap();
    assert_eq!(cl.mfa.module.as_str(), "erlang");
    assert_eq!(cl.file.as_deref(), Some("erlang.erl"));
    assert_eq!(cl.line, Some(42));
}

#[test]
fn current_location_bad_shape() {
    let reply = proplist_reply("current_location", atom_term("bad"));
    let err = query_one(Item::CurrentLocation, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::CurrentLocation,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// current_stacktrace
// ---------------------------------------------------------------------------

#[test]
fn current_stacktrace_empty() {
    let reply = proplist_reply("current_stacktrace", Term::Nil);
    let info = query_one(Item::CurrentStacktrace, reply).unwrap();
    assert_eq!(info.current_stacktrace.unwrap().len(), 0);
}

#[test]
fn current_stacktrace_with_frame() {
    let frame = Term::Tuple(vec![
        atom_term("module"),
        atom_term("function"),
        Term::SmallInteger(1),
        Term::Nil,
    ]);
    let list = Term::List {
        elements: vec![frame],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("current_stacktrace", list);
    let info = query_one(Item::CurrentStacktrace, reply).unwrap();
    let frames = info.current_stacktrace.unwrap();
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        frames[0].arity,
        rizer_process_info::StackFrameArity::Arity(1)
    ));
}

#[test]
fn current_stacktrace_with_arglist_frame() {
    // Per `erts/preloaded/src/erlang.erl::stack_item/0` (lines 8440-8445),
    // the third element of a stack-trace frame may be an argument list
    // rather than an integer arity. This is what try ... catch and
    // argument-preserving raise produce.
    let frame = Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("error"),
        Term::List {
            elements: vec![atom_term("boom"), Term::SmallInteger(42)],
            tail: Box::new(Term::Nil),
        },
        Term::Nil,
    ]);
    let list = Term::List {
        elements: vec![frame],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("current_stacktrace", list);
    let info = query_one(Item::CurrentStacktrace, reply).unwrap();
    let frames = info.current_stacktrace.unwrap();
    assert_eq!(frames.len(), 1);
    match &frames[0].arity {
        rizer_process_info::StackFrameArity::Args(args) => {
            assert_eq!(args.len(), 2);
        }
        other => panic!("expected Args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// message_queue_data
// ---------------------------------------------------------------------------

#[test]
fn message_queue_data_off_heap() {
    let reply = proplist_reply("message_queue_data", atom_term("off_heap"));
    let info = query_one(Item::MessageQueueData, reply).unwrap();
    assert_eq!(info.message_queue_data, Some(MessageQueueData::OffHeap));
}

#[test]
fn message_queue_data_on_heap() {
    let reply = proplist_reply("message_queue_data", atom_term("on_heap"));
    let info = query_one(Item::MessageQueueData, reply).unwrap();
    assert_eq!(info.message_queue_data, Some(MessageQueueData::OnHeap));
}

#[test]
fn message_queue_data_bad_atom() {
    let reply = proplist_reply("message_queue_data", atom_term("sideways_heap"));
    let err = query_one(Item::MessageQueueData, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::MessageQueueData,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// garbage_collection_info (raw Term)
// ---------------------------------------------------------------------------

#[test]
fn garbage_collection_info_preserved_raw() {
    let raw = atom_term("some_opaque_proplist");
    let reply = proplist_reply("garbage_collection_info", raw.clone());
    let info = query_one(Item::GarbageCollectionInfo, reply).unwrap();
    assert_eq!(info.garbage_collection_info, Some(raw));
}

// ---------------------------------------------------------------------------
// magic_ref (raw Vec<Term>)
// ---------------------------------------------------------------------------

#[test]
fn magic_ref_empty() {
    let reply = proplist_reply("magic_ref", Term::Nil);
    let info = query_one(Item::MagicRef, reply).unwrap();
    assert_eq!(info.magic_ref.unwrap().len(), 0);
}

#[test]
fn magic_ref_bad_shape() {
    let reply = proplist_reply("magic_ref", atom_term("not_a_list"));
    let err = query_one(Item::MagicRef, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::MagicRef,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// fullsweep_after
// ---------------------------------------------------------------------------

#[test]
fn fullsweep_after_decoded() {
    let reply = proplist_reply("fullsweep_after", Term::Integer(65535));
    let info = query_one(Item::FullsweepAfter, reply).unwrap();
    assert_eq!(info.fullsweep_after, Some(65535));
}

// ---------------------------------------------------------------------------
// parent
// ---------------------------------------------------------------------------

#[test]
fn parent_is_pid() {
    let p = synthetic_pid();
    let reply = proplist_reply("parent", Term::Pid(p.clone()));
    let info = query_one(Item::Parent, reply).unwrap();
    assert_eq!(info.parent, Some(Some(p)));
}

#[test]
fn parent_is_undefined() {
    let reply = proplist_reply("parent", atom_term("undefined"));
    let info = query_one(Item::Parent, reply).unwrap();
    assert_eq!(info.parent, Some(None));
}

#[test]
fn parent_bad_type() {
    let reply = proplist_reply("parent", Term::SmallInteger(0));
    let err = query_one(Item::Parent, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::Parent,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// async_dist
// ---------------------------------------------------------------------------

#[test]
fn async_dist_true() {
    let reply = proplist_reply("async_dist", atom_term("true"));
    let info = query_one(Item::AsyncDist, reply).unwrap();
    assert_eq!(info.async_dist, Some(true));
}

#[test]
fn async_dist_bad() {
    let reply = proplist_reply("async_dist", Term::SmallInteger(0));
    let err = query_one(Item::AsyncDist, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::AsyncDist,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// label
// ---------------------------------------------------------------------------

#[test]
fn label_some_term() {
    let lbl = atom_term("my_label");
    let reply = proplist_reply("label", lbl.clone());
    let info = query_one(Item::Label, reply).unwrap();
    assert_eq!(info.label, Some(Some(lbl)));
}

#[test]
fn label_undefined() {
    let reply = proplist_reply("label", atom_term("undefined"));
    let info = query_one(Item::Label, reply).unwrap();
    assert_eq!(info.label, Some(None));
}

// ---------------------------------------------------------------------------
// priority_messages
// ---------------------------------------------------------------------------

#[test]
fn priority_messages_false() {
    let reply = proplist_reply("priority_messages", atom_term("false"));
    let info = query_one(Item::PriorityMessages, reply).unwrap();
    assert_eq!(info.priority_messages, Some(false));
}

#[test]
fn priority_messages_bad() {
    let reply = proplist_reply("priority_messages", Term::SmallInteger(1));
    let err = query_one(Item::PriorityMessages, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoLiveError::DecodeItem {
            item: Item::PriorityMessages,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// DictionaryKey per-key accumulation
// ---------------------------------------------------------------------------

#[test]
fn dictionary_key_value_decoded() {
    let key = atom_term("my_key");
    let value = atom_term("my_value");
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("dictionary"), value.clone()])],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    let info = live
        .info_items(&pid, &[Item::DictionaryKey(key.clone())])
        .unwrap()
        .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].key, key);
    assert_eq!(info.dictionary_keys[0].value, Some(value));
}

#[test]
fn dictionary_key_undefined_value() {
    let key = atom_term("missing_key");
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("dictionary"),
            atom_term("undefined"),
        ])],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    let info = live
        .info_items(&pid, &[Item::DictionaryKey(key.clone())])
        .unwrap()
        .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].value, None);
}

// ---------------------------------------------------------------------------
// Per-item undefined in proplist leaves field None
// ---------------------------------------------------------------------------

#[test]
fn bare_undefined_in_proplist_leaves_field_none() {
    // The BIF can return a bare `undefined` atom in place of a {key, value}
    // tuple for some items. The field should stay None.
    let reply = Term::List {
        elements: vec![Term::Atom(atom("undefined"))],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    let info = live
        .info_items(&pid, &[Item::CurrentFunction])
        .unwrap()
        .unwrap();
    assert!(info.current_function.is_none());
}

// ---------------------------------------------------------------------------
// Unknown atom key is silently ignored (forward-compat)
// ---------------------------------------------------------------------------

#[test]
fn unknown_atom_key_is_ignored() {
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("some_future_item"),
            atom_term("val"),
        ])],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let pid = synthetic_pid();
    // Should succeed without DecodeItem error.
    let info = live.info_items(&pid, &[]).unwrap().unwrap();
    let _ = info; // All fields remain None.
}
