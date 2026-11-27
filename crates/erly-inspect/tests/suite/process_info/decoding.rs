// `parse_process_info_reply` returns `Result<_, ProcessInfoError>` which is
// large due to `DecodeItem { item: Item }` where Item carries data.
// Suppressed here; this is test code and the size is acceptable.

use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::{Term, decode_with_prefix, encode_with_prefix};
use erly_inspect::process_info::{
    Item, LastCall, LastCalls, MessageQueueData, ProcessInfo, ProcessInfoError, ProcessPriority,
    ProcessStatus, QueryForm, parse_process_flag_save_calls_reply, parse_process_info_reply,
    parse_processes_reply,
};
use erly_symbols::{Pid, Port};

const PROCESS_INFO: &str = "erlang:process_info";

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

/// Decode a single-item proplist reply and unwrap the `ProcessInfo`.
fn query_one(item: Item, reply: Term) -> Result<ProcessInfo, ProcessInfoError> {
    parse_process_info_reply(reply, PROCESS_INFO, QueryForm::ItemList, &[item])?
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
fn registered_name_empty_elements_with_improper_tail_is_decode_error() {
    let improper_empty = Term::List {
        elements: vec![],
        tail: Box::new(atom_term("not_nil")),
    };
    let reply = proplist_reply("registered_name", improper_empty);
    let err = query_one(Item::RegisteredName, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::RegisteredName,
            ..
        }
    ));
}

#[test]
fn registered_name_wrong_shape_is_decode_error() {
    let reply = proplist_reply("registered_name", Term::SmallInteger(42));
    let err = query_one(Item::RegisteredName, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
            item: Item::CurrentFunction,
            ..
        }
    ));
}

#[test]
fn current_function_undefined_decodes_as_none() {
    // OTP returns `{current_function, undefined}` when `rp->current == NULL`
    // (`erl_bif_info.c:2348-2383`). The field is already `Option<Mfa>`;
    // `undefined` should decode as `None`, not as a `DecodeItem` error.
    // `erlang.erl:8395-8396`: `{current_function, {Module, Function, Arity} | undefined}`.
    let reply = proplist_reply("current_function", atom_term("undefined"));
    let info = query_one(Item::CurrentFunction, reply).unwrap();
    assert!(
        info.current_function.is_none(),
        "current_function should be None for undefined sentinel, got {:?}",
        info.current_function
    );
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
    let expected = vec![
        Term::Tuple(vec![atom_term("event"), Term::SmallInteger(42)]),
        proper_list(vec![atom_term("nested"), Term::SmallInteger(7)]),
    ];
    let msg_list = Term::List {
        elements: expected.clone(),
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("messages", msg_list);
    let info = query_one(Item::Messages, reply).unwrap();
    assert_eq!(info.messages, Some(expected));
}

#[test]
fn messages_non_list_is_decode_error() {
    let reply = proplist_reply("messages", atom_term("not_a_list"));
    let err = query_one(Item::Messages, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        elements: vec![Term::Pid(p.clone())],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("links", link_list);
    let info = query_one(Item::Links, reply).unwrap();
    let links = info.links.unwrap();
    assert_eq!(links.len(), 1);
    assert!(matches!(
        &links[0],
        erly_inspect::process_info::LinkTarget::Pid(actual) if actual == &p
    ));
}

#[test]
fn links_with_port() {
    let port = synthetic_port();
    let link_list = Term::List {
        elements: vec![Term::Port(port.clone())],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("links", link_list);
    let info = query_one(Item::Links, reply).unwrap();
    let links = info.links.unwrap();
    assert_eq!(links.len(), 1);
    assert!(matches!(
        &links[0],
        erly_inspect::process_info::LinkTarget::Port(actual) if actual == &port
    ));
}

#[test]
fn links_preserve_identity_order() {
    let first = Pid::new(atom("first@host"), 1, 2, 3);
    let port = Port::new(atom("port@host"), 4, 5);
    let second = Pid::new(atom("second@host"), 6, 7, 8);
    let link_list = proper_list(vec![
        Term::Pid(first.clone()),
        Term::Port(port.clone()),
        Term::Pid(second.clone()),
    ]);
    let info = query_one(Item::Links, proplist_reply("links", link_list)).unwrap();

    assert_eq!(
        info.links,
        Some(vec![
            erly_inspect::process_info::LinkTarget::Pid(first),
            erly_inspect::process_info::LinkTarget::Port(port),
            erly_inspect::process_info::LinkTarget::Pid(second),
        ])
    );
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
        ProcessInfoError::DecodeItem {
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
        elements: vec![Term::Tuple(vec![
            atom_term("process"),
            Term::Pid(p.clone()),
        ])],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon);
    let info = query_one(Item::Monitors, reply).unwrap();
    let monitors = info.monitors.unwrap();
    assert_eq!(monitors.len(), 1);
    assert!(matches!(
        &monitors[0],
        erly_inspect::process_info::MonitorTarget::Process(actual) if actual == &p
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
        erly_inspect::process_info::MonitorTarget::ProcessName { .. }
    ));
}

#[test]
fn monitors_direct_port_decoded() {
    // {port, Port} -- the direct-port companion to monitors_process_by_pid.
    // OTP emits this when `erlang:monitor(port, PortRef)` is called with
    // an internal port reference; the `is_internal_port(target)` branch
    // at `bif.c::monitor` (around line 891) takes the port path and
    // collect_one_origin_monitor stores the port id in `entity.term`.
    let port = synthetic_port();
    let entry = Term::Tuple(vec![atom_term("port"), Term::Port(port.clone())]);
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
        erly_inspect::process_info::MonitorTarget::Port(p) if p == &port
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
        erly_inspect::process_info::MonitorTarget::PortName { .. }
    ));
}

#[test]
fn monitors_process_atom_target_fails_loud() {
    // `{process, Atom}` is NOT a wire shape current OTP emits: the
    // `erlang:monitor(process, RegName)` path resolves to a named
    // monitor (`bif.c:795-799` sets `name = target_atom` non-NIL;
    // `erl_monitor_link.c:938` sets `ERTS_ML_FLG_NAME`), and
    // `collect_one_origin_monitor` (`erl_bif_info.c:611-628`) routes
    // named monitors through the `{process|port, {Name, Node}}`
    // branch at `erl_bif_info.c:1795-1814`. The only path that emits
    // a bare-atom monitor payload is `ERTS_MON_TYPE_TIME_OFFSET`
    // (`bif.c:943-952`, creating with `target=am_clock_service,
    // name=NIL`), which is already typed as
    // `MonitorTarget::TimeOffset(Atom)`.
    //
    // This test pins the fail-loud contract: if a future OTP release
    // ever surfaces `{process, Atom}` in a monitors reply, the
    // decoder must raise `DecodeItem` rather than silently fabricate
    // a typed value. Same posture as `monitors_unknown_tag_fails_loud`.
    let entry = Term::Tuple(vec![atom_term("process"), atom_term("some_name")]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let err = query_one(Item::Monitors, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::Monitors,
            ..
        }
    ));
}

#[test]
fn monitors_port_atom_target_fails_loud() {
    // Sibling of `monitors_process_atom_target_fails_loud`. The same
    // OTP-side analysis applies to the port arm: bare-atom port
    // monitor targets are not emitted by current OTP, and the
    // decoder must fail loud if one ever surfaces rather than
    // fabricate a typed value.
    let entry = Term::Tuple(vec![atom_term("port"), atom_term("some_name")]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let err = query_one(Item::Monitors, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::Monitors,
            ..
        }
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
        ProcessInfoError::DecodeItem {
            item: Item::Monitors,
            ..
        }
    ));
}

#[test]
fn monitors_unknown_tag_fails_loud() {
    // OTP today emits `process` / `port` only (erlang.erl:8420-8422). A new
    // tag (e.g. a future `time_offset`-style monitor variant) must surface
    // as a typed decode error, not be silently dropped: dropping would hide
    // an OTP-version drift. See `CONTRIBUTING.md`.
    let entry = Term::Tuple(vec![atom_term("future_variant"), atom_term("ignored")]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let err = query_one(Item::Monitors, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::Monitors,
            ..
        }
    ));
}

#[test]
fn monitors_time_offset_decoded() {
    // OTP emits `{time_offset, clock_service}` for `ERTS_MON_TYPE_TIME_OFFSET`
    // monitors (`erl_bif_info.c:1830-1847`). The atom payload is `clock_service`
    // in current OTP; we capture it as `MonitorTarget::TimeOffset(Atom)` rather
    // than hard-coding the atom so future OTP-introduced variants are preserved.
    use erly_inspect::process_info::MonitorTarget;
    let entry = Term::Tuple(vec![atom_term("time_offset"), atom_term("clock_service")]);
    let mon_list = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitors", mon_list);
    let info = query_one(Item::Monitors, reply).unwrap();
    let monitors = info.monitors.unwrap();
    assert_eq!(monitors.len(), 1);
    match &monitors[0] {
        MonitorTarget::TimeOffset(a) => {
            assert_eq!(a.as_str(), "clock_service");
        }
        other => panic!("expected TimeOffset, got {other:?}"),
    }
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
        elements: vec![Term::Pid(p.clone())],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitored_by", list);
    let info = query_one(Item::MonitoredBy, reply).unwrap();
    let mby = info.monitored_by.unwrap();
    assert_eq!(mby.len(), 1);
    assert!(matches!(
        &mby[0],
        erly_inspect::process_info::MonitorBy::Pid(actual) if actual == &p
    ));
}

#[test]
fn monitored_by_preserves_identity_order() {
    let pid = Pid::new(atom("process@host"), 1, 2, 3);
    let port = Port::new(atom("port@host"), 4, 5);
    let list = proper_list(vec![Term::Pid(pid.clone()), Term::Port(port.clone())]);
    let info = query_one(Item::MonitoredBy, proplist_reply("monitored_by", list)).unwrap();

    assert_eq!(
        info.monitored_by,
        Some(vec![
            erly_inspect::process_info::MonitorBy::Pid(pid),
            erly_inspect::process_info::MonitorBy::Port(port),
        ])
    );
}

#[test]
fn monitored_by_other_shape() {
    // NIF resources and other unknown shapes land in MonitorBy::Other.
    let bytes = vec![1, 2, 3, 4];
    let original_allocation = bytes.as_ptr();
    let list = Term::List {
        elements: vec![Term::Binary(bytes)],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("monitored_by", list);
    let info = query_one(Item::MonitoredBy, reply).unwrap();
    let mby = info.monitored_by.unwrap();
    assert_eq!(mby.len(), 1);
    assert!(matches!(
        &mby[0],
        erly_inspect::process_info::MonitorBy::Other(Term::Binary(actual))
            if actual == &[1, 2, 3, 4] && actual.as_ptr() == original_allocation
    ));
}

#[test]
fn monitored_by_bad_shape() {
    let reply = proplist_reply("monitored_by", atom_term("bad"));
    let err = query_one(Item::MonitoredBy, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
    let key = Term::Tuple(vec![atom_term("tenant"), Term::SmallInteger(3)]);
    let value = proper_list(vec![atom_term("active"), Term::SmallInteger(9)]);
    let entry = Term::Tuple(vec![key.clone(), value.clone()]);
    let dict = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("dictionary", dict);
    let info = query_one(Item::Dictionary, reply).unwrap();
    let d = info.dictionary.unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0], (key, value));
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
    // OTP unconditionally emits `max_heap_size` inside the GC proplist
    // (`erl_bif_info.c:2072-2091`); the decoder captures the map as a
    // raw `Term`, so the test pins shape preservation rather than the
    // map's internal schema (that is exercised separately under
    // `Item::MaxHeapSize`).
    let max_heap_map = Term::Map(vec![
        (atom_term("size"), Term::SmallInteger(0)),
        (atom_term("kill"), atom_term("true")),
    ]);
    let entries = Term::List {
        elements: vec![
            Term::Tuple(vec![atom_term("minor_gcs"), Term::SmallInteger(3)]),
            Term::Tuple(vec![atom_term("fullsweep_after"), Term::Integer(65535)]),
            Term::Tuple(vec![atom_term("min_heap_size"), Term::SmallInteger(233)]),
            Term::Tuple(vec![atom_term("min_bin_vheap_size"), Term::Integer(46368)]),
            Term::Tuple(vec![atom_term("max_heap_size"), max_heap_map.clone()]),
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
    assert_eq!(gc.max_heap_size.as_ref(), Some(&max_heap_map));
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
    let big_value = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0xFF; 16],
    });
    let reply = proplist_reply("reductions", big_value);
    let err = query_one(Item::Reductions, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
            item: Item::Catchlevel,
            ..
        }
    ));
}

#[test]
fn catchlevel_exceeds_u32_surfaces_decode_item_not_truncation() {
    // u32::MAX + 1 = 4294967296; OTP would never send this for catchlevel
    // in practice, but if it did, the decoder must surface a typed error,
    // not silently truncate to 0.
    use erly_etf::{BigInt, Sign};
    let huge = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 1], // 2^32
    });
    let reply = proplist_reply("catchlevel", huge);
    let err = query_one(Item::Catchlevel, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
            item: Item::LastCalls,
            ..
        }
    ));
}

#[test]
fn last_calls_bare_atoms_decoded() {
    // OTP emits bare atoms `send`, `receive`, `timeout` as well as `{M,F,A}`
    // tuples; all must decode without error (erl_bif_info.c:2216-2221).
    let frame = Term::Tuple(vec![atom_term("m"), atom_term("f"), Term::SmallInteger(1)]);
    let list = Term::List {
        elements: vec![atom_term("send"), frame, atom_term("receive")],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("last_calls", list);
    let info = query_one(Item::LastCalls, reply).unwrap();
    match &info.last_calls {
        Some(LastCalls::Enabled(frames)) => {
            assert_eq!(frames.len(), 3);
            assert_eq!(frames[0], LastCall::Send);
            assert!(matches!(frames[1], LastCall::Mfa(_)));
            assert_eq!(frames[2], LastCall::Receive);
        }
        other => panic!("expected LastCalls::Enabled, got {other:?}"),
    }
}

#[test]
fn last_calls_timeout_bare_atom_decoded() {
    let list = Term::List {
        elements: vec![atom_term("timeout")],
        tail: Box::new(Term::Nil),
    };
    let reply = proplist_reply("last_calls", list);
    let info = query_one(Item::LastCalls, reply).unwrap();
    match &info.last_calls {
        Some(LastCalls::Enabled(frames)) => {
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0], LastCall::Timeout);
        }
        other => panic!("expected LastCalls::Enabled([Timeout]), got {other:?}"),
    }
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
            item: Item::MaxHeapSize,
            ..
        }
    ));
}

#[test]
fn max_heap_size_ignores_unknown_map_keys() {
    let map = Term::Map(vec![
        (atom_term("size"), Term::Integer(4096)),
        (atom_term("future_option"), Term::Binary(vec![1, 2, 3])),
        (Term::SmallInteger(1), atom_term("ignored")),
    ]);
    let reply = proplist_reply("max_heap_size", map);

    let info = query_one(Item::MaxHeapSize, reply).unwrap();
    let max_heap_size = info.max_heap_size.unwrap();
    assert_eq!(max_heap_size.size, 4096);
    assert!(!max_heap_size.kill);
    assert!(!max_heap_size.error_logger);
    assert!(!max_heap_size.include_shared_binaries);
}

#[test]
fn max_heap_size_rejects_malformed_known_value() {
    let map = Term::Map(vec![(atom_term("kill"), Term::SmallInteger(1))]);
    let reply = proplist_reply("max_heap_size", map);

    let error = query_one(Item::MaxHeapSize, reply).unwrap_err();
    assert!(matches!(
        error,
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
            item: Item::CurrentLocation,
            ..
        }
    ));
}

#[test]
fn current_location_bad_nested_line_reports_current_location() {
    let location = proper_list(vec![Term::Tuple(vec![
        atom_term("line"),
        atom_term("not_a_line"),
    ])]);
    let mfa = Term::Tuple(vec![
        atom_term("module"),
        atom_term("function"),
        Term::SmallInteger(1),
        location,
    ]);
    let err = query_one(
        Item::CurrentLocation,
        proplist_reply("current_location", mfa),
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::CurrentLocation,
            ..
        }
    ));
}

#[test]
fn current_location_undefined_decodes_as_none() {
    // Same code path as `current_function`: `erl_bif_info.c:2348-2383` emits
    // `undefined` when `rp->current == NULL`; `ERTS_PI_IX_CURRENT_LOCATION`
    // calls the same C function with `full_info=1` (`:1640-1643`).
    // `erlang.erl:8395-8396` types `current_function` as `{M, F, A} | undefined`;
    // `current_location` shares the same pattern.
    let reply = proplist_reply("current_location", atom_term("undefined"));
    let info = query_one(Item::CurrentLocation, reply).unwrap();
    assert!(
        info.current_location.is_none(),
        "current_location should be None for undefined sentinel, got {:?}",
        info.current_location
    );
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
        erly_inspect::process_info::StackFrameArity::Arity(1)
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
        erly_inspect::process_info::StackFrameArity::Args(args) => {
            assert_eq!(args.len(), 2);
        }
        other => panic!("expected Args, got {other:?}"),
    }
}

#[test]
fn current_stacktrace_bad_function_reports_current_stacktrace() {
    let frame = Term::Tuple(vec![
        atom_term("module"),
        Term::SmallInteger(7),
        Term::SmallInteger(1),
    ]);
    let err = query_one(
        Item::CurrentStacktrace,
        proplist_reply("current_stacktrace", proper_list(vec![frame])),
    )
    .unwrap_err();

    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::CurrentStacktrace,
            ..
        }
    ));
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
        ProcessInfoError::DecodeItem {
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
        ProcessInfoError::DecodeItem {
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

#[test]
fn fullsweep_after_accepts_u32_max() {
    use erly_etf::{BigInt, Sign};
    let max = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![255, 255, 255, 255],
    });
    let reply = proplist_reply("fullsweep_after", max);
    let info = query_one(Item::FullsweepAfter, reply).unwrap();
    assert_eq!(info.fullsweep_after, Some(u32::MAX));
}

#[test]
fn fullsweep_after_bad_type_reports_exact_item() {
    let reply = proplist_reply("fullsweep_after", atom_term("not_an_integer"));
    let err = query_one(Item::FullsweepAfter, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::FullsweepAfter,
            ..
        }
    ));
}

#[test]
fn fullsweep_after_exceeds_u32_reports_exact_item() {
    use erly_etf::{BigInt, Sign};
    let overflow = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 1],
    });
    let reply = proplist_reply("fullsweep_after", overflow);
    let err = query_one(Item::FullsweepAfter, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
            item: Item::FullsweepAfter,
            ..
        }
    ));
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
        ProcessInfoError::DecodeItem {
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
fn async_dist_false() {
    let reply = proplist_reply("async_dist", atom_term("false"));
    let info = query_one(Item::AsyncDist, reply).unwrap();
    assert_eq!(info.async_dist, Some(false));
}

#[test]
fn async_dist_bad() {
    let reply = proplist_reply("async_dist", Term::SmallInteger(0));
    let err = query_one(Item::AsyncDist, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
fn priority_messages_true() {
    let reply = proplist_reply("priority_messages", atom_term("true"));
    let info = query_one(Item::PriorityMessages, reply).unwrap();
    assert_eq!(info.priority_messages, Some(true));
}

#[test]
fn priority_messages_bad() {
    let reply = proplist_reply("priority_messages", Term::SmallInteger(1));
    let err = query_one(Item::PriorityMessages, reply).unwrap_err();
    assert!(matches!(
        err,
        ProcessInfoError::DecodeItem {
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
    // OTP wire shape: `{{dictionary, Key}, Value}` (tuple key, not atom key).
    // `erl_bif_info.c:852` sets `ERTS_PI_FLAG_KEY_TUPLE2` for the DictionaryKey
    // item; `pi_ix2arg` at `:872-880` wraps the extra arg as `{dictionary, Key}`;
    // `process_info_aux` at `:2334` then wraps the whole entry as
    // `{{dictionary, Key}, Value}`.
    // `erlang.erl:8403`: `{{dictionary, Key :: term()}, Value :: term()}`.
    let key = atom_term("my_key");
    let value = atom_term("my_value");
    let tuple_key = Term::Tuple(vec![atom_term("dictionary"), key.clone()]);
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![tuple_key, value.clone()])],
        tail: Box::new(Term::Nil),
    };
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::DictionaryKey(key.clone())],
    )
    .unwrap()
    .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].key, key);
    assert_eq!(info.dictionary_keys[0].value, Some(value));
}

#[test]
fn dictionary_key_undefined_value() {
    // OTP wire shape when key is absent: `{{dictionary, Key}, undefined}`.
    let key = atom_term("missing_key");
    let tuple_key = Term::Tuple(vec![atom_term("dictionary"), key.clone()]);
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![tuple_key, atom_term("undefined")])],
        tail: Box::new(Term::Nil),
    };
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::DictionaryKey(key.clone())],
    )
    .unwrap()
    .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].value, None);
}

#[test]
fn multiple_dictionary_keys_accumulate_in_order() {
    let first_key = atom_term("first_key");
    let second_key = atom_term("second_key");
    let first_value = atom_term("first_value");
    let second_value = atom_term("second_value");
    let first_tuple_key = Term::Tuple(vec![atom_term("dictionary"), first_key.clone()]);
    let second_tuple_key = Term::Tuple(vec![atom_term("dictionary"), second_key.clone()]);
    let reply = Term::List {
        elements: vec![
            Term::Tuple(vec![first_tuple_key, first_value.clone()]),
            Term::Tuple(vec![second_tuple_key, second_value.clone()]),
        ],
        tail: Box::new(Term::Nil),
    };
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[
            Item::DictionaryKey(first_key.clone()),
            Item::DictionaryKey(second_key.clone()),
        ],
    )
    .unwrap()
    .unwrap();

    assert_eq!(info.dictionary_keys.len(), 2);
    assert_eq!(info.dictionary_keys[0].key, first_key);
    assert_eq!(info.dictionary_keys[0].value, Some(first_value));
    assert_eq!(info.dictionary_keys[1].key, second_key);
    assert_eq!(info.dictionary_keys[1].value, Some(second_value));
}

#[test]
fn dictionary_key_mismatch_is_unexpected_reply() {
    let requested = atom_term("requested_key");
    let returned = atom_term("different_key");
    let reply = proper_list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom_term("dictionary"), returned]),
        atom_term("value"),
    ])]);
    let err = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::DictionaryKey(requested)],
    )
    .unwrap_err();
    assert!(matches!(err, ProcessInfoError::UnexpectedReply { .. }));
}

#[test]
fn dictionary_key_empty_list_round_trips_through_wire_tags() {
    // A caller-side `[]` may be spelled as a zero-length list segment
    // (`Term::List` with no elements and a nil tail). That spelling encodes
    // as NIL_EXT (`erly_etf` `begin_list`), and the node echoes `[]`, which
    // decodes as `Term::Nil`. The per-key match must treat the two
    // spellings as the same term, not rank them apart as nil vs cons.
    let requested = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let echoed = decode_with_prefix(&encode_with_prefix(&requested))
        .expect("an empty list round trips through the wire");
    assert_eq!(echoed, Term::Nil);
    let reply = proper_list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom_term("dictionary"), echoed]),
        atom_term("ok"),
    ])]);
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::DictionaryKey(requested)],
    )
    .unwrap()
    .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].value, Some(atom_term("ok")));
}

#[test]
fn dictionary_key_matches_equivalent_integer_wire_tags() {
    let requested = Term::Integer(7);
    let returned = Term::SmallInteger(7);
    let reply = proper_list(vec![Term::Tuple(vec![
        Term::Tuple(vec![atom_term("dictionary"), returned.clone()]),
        atom_term("ok"),
    ])]);
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::DictionaryKey(requested)],
    )
    .unwrap()
    .unwrap();
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].key, returned);
    assert_eq!(info.dictionary_keys[0].value, Some(atom_term("ok")));
}

#[test]
fn process_info_items_descriptor_decodes_dictionary_key_queries() {
    use erly_inspect::process_info::calls::ProcessInfoItems;

    let key = atom_term("session");
    let call = ProcessInfoItems {
        pid: synthetic_pid(),
        items: vec![Item::Status, Item::DictionaryKey(key.clone())],
    };
    let env = call.encode();
    assert_eq!(env.function.as_str(), "process_info");

    let reply = proper_list(vec![
        Term::Tuple(vec![atom_term("status"), atom_term("waiting")]),
        Term::Tuple(vec![
            Term::Tuple(vec![atom_term("dictionary"), key.clone()]),
            Term::SmallInteger(42),
        ]),
    ]);
    let info = call.decode(reply).unwrap().unwrap();
    assert_eq!(info.status, Some(ProcessStatus::Waiting));
    assert_eq!(info.dictionary_keys.len(), 1);
    assert_eq!(info.dictionary_keys[0].key, key);
    assert_eq!(info.dictionary_keys[0].value, Some(Term::SmallInteger(42)));
}

#[test]
fn item_list_rejects_unrequested_key_and_empty_nonempty_mismatch() {
    // Requesting `[Item::Status]` must reject `{memory, 1024}`.
    let wrong_key = proplist_reply("memory", Term::Integer(1024));
    let err = parse_process_info_reply(
        wrong_key,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::Status],
    )
    .unwrap_err();
    assert!(matches!(err, ProcessInfoError::UnexpectedReply { .. }));

    // Requesting `[Item::Status]` must reject empty `[]` (both Nil and List).
    assert!(matches!(
        parse_process_info_reply(
            Term::Nil,
            PROCESS_INFO,
            QueryForm::ItemList,
            &[Item::Status]
        ),
        Err(ProcessInfoError::UnexpectedReply { .. })
    ));
    let empty_list = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    assert!(matches!(
        parse_process_info_reply(
            empty_list,
            PROCESS_INFO,
            QueryForm::ItemList,
            &[Item::Status]
        ),
        Err(ProcessInfoError::UnexpectedReply { .. })
    ));

    // Requesting `[]` must reject non-empty replies.
    let extra = proplist_reply("status", atom_term("waiting"));
    assert!(matches!(
        parse_process_info_reply(extra, PROCESS_INFO, QueryForm::ItemList, &[]),
        Err(ProcessInfoError::UnexpectedReply { .. })
    ));
}

#[test]
fn default_form_rejects_noncanonical_empty_list() {
    let empty_list = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let err =
        parse_process_info_reply(empty_list, PROCESS_INFO, QueryForm::Default, &[]).unwrap_err();
    assert!(matches!(err, ProcessInfoError::UnexpectedReply { .. }));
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
    let info = parse_process_info_reply(
        reply,
        PROCESS_INFO,
        QueryForm::ItemList,
        &[Item::CurrentFunction],
    )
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
    // Should succeed without DecodeItem error.
    let info = parse_process_info_reply(reply, PROCESS_INFO, QueryForm::Default, &[])
        .unwrap()
        .unwrap();
    let _ = info; // All fields remain None.
}

#[test]
fn proplist_entry_bad_key_unexpected_reply_carries_full_entry() {
    // Regression: when a proplist entry's key position is not an atom,
    // UnexpectedReply.term should carry the full {Key, Value} entry, not
    // just the bad key term. Otherwise the diagnostic loses context.
    let bad_key = Term::Integer(42); // integer where an atom was expected
    let bad_entry = Term::Tuple(vec![bad_key, Term::Integer(123)]);
    let reply = Term::List {
        elements: vec![bad_entry.clone()],
        tail: Box::new(Term::Nil),
    };
    let err = parse_process_info_reply(reply, PROCESS_INFO, QueryForm::Default, &[]).unwrap_err();
    match err {
        ProcessInfoError::UnexpectedReply { term, .. } => {
            assert_eq!(*term, bad_entry, "should carry full entry, not just key");
        }
        other => panic!("expected UnexpectedReply, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Bare Nil reply: form-dependent (default rejects, item-list accepts)
// ---------------------------------------------------------------------------

/// `process_info(Pid)` (default `/1`) is spec'd `[InfoTuple] | undefined`
/// (`erts/preloaded/src/erlang.erl:5573-5576`): a live process always yields
/// a non-empty proplist (it always includes `status`, `links`, and the rest
/// of the default items), never a bare `[]`. A top-level `Term::Nil` is
/// therefore not a valid `/1` reply -- it must surface as a typed
/// `UnexpectedReply`, not be fabricated into an all-`None` `ProcessInfo`.
#[test]
fn nil_reply_default_form_is_unexpected_reply() {
    let err =
        parse_process_info_reply(Term::Nil, PROCESS_INFO, QueryForm::Default, &[]).unwrap_err();
    match err {
        ProcessInfoError::UnexpectedReply { term, .. } => {
            assert_eq!(*term, Term::Nil, "should carry the bare nil reply");
        }
        other => panic!("expected UnexpectedReply for a bare nil /1 reply, got {other:?}"),
    }
}

/// `process_info(Pid, [])` (explicit `/2` empty item list) is spec'd
/// `InfoTupleList | [] | undefined` (`erts/preloaded/src/erlang.erl:8684-8692`):
/// an empty item list legitimately returns `[]`, which decodes to an
/// all-`None` `ProcessInfo`. Distinguished from the default form purely by
/// `QueryForm::ItemList`; the reply term is identical.
#[test]
fn nil_reply_item_list_form_yields_empty_process_info() {
    let info = parse_process_info_reply(Term::Nil, PROCESS_INFO, QueryForm::ItemList, &[])
        .expect("empty-item-list nil reply must not error")
        .expect("empty-item-list nil reply: process alive, all fields None");
    assert!(info.status.is_none(), "status should be None");
    assert!(
        info.registered_name.is_none(),
        "registered_name should be None"
    );
    assert!(
        info.current_function.is_none(),
        "current_function should be None"
    );
}

#[test]
fn non_list_process_info_reply_is_unexpected_reply() {
    let reply = Term::Integer(42);
    let err = parse_process_info_reply(reply.clone(), PROCESS_INFO, QueryForm::ItemList, &[])
        .unwrap_err();
    match err {
        ProcessInfoError::UnexpectedReply { term, .. } => {
            assert_eq!(*term, reply);
        }
        other => panic!("expected UnexpectedReply, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Improper-list tail surfaces UnexpectedReply
// ---------------------------------------------------------------------------

/// `parse_process_info_reply` must reject an improper proplist (non-Nil tail)
/// rather than silently dropping the tail.
#[test]
fn improper_proplist_tail_surfaces_unexpected_reply() {
    let improper = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("status"), atom_term("waiting")])],
        tail: Box::new(Term::Integer(99)), // non-Nil tail
    };
    let err =
        parse_process_info_reply(improper, PROCESS_INFO, QueryForm::ItemList, &[Item::Status])
            .unwrap_err();
    assert!(
        matches!(err, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper proplist, got {err:?}"
    );
}

/// `parse_processes_reply` must reject an improper pid list (non-Nil tail)
/// rather than silently dropping the tail element.
#[test]
fn improper_pid_list_tail_surfaces_unexpected_reply() {
    let pid = synthetic_pid();
    let improper = Term::List {
        elements: vec![Term::Pid(pid.clone())],
        tail: Box::new(Term::Pid(pid)), // non-Nil tail -- the "extra" pid
    };
    let err = parse_processes_reply(improper, "erlang:processes").unwrap_err();
    assert!(
        matches!(err, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper pid list, got {err:?}"
    );
}

#[test]
fn empty_processes_reply_decodes_to_empty_vec() {
    let pids = parse_processes_reply(Term::Nil, "erlang:processes").unwrap();
    assert!(pids.is_empty());
}

#[test]
fn process_list_non_pid_element_surfaces_unexpected_reply() {
    let non_pid = atom_term("not_a_pid");
    let reply = Term::List {
        elements: vec![non_pid.clone()],
        tail: Box::new(Term::Nil),
    };
    let err = parse_processes_reply(reply, "erlang:processes").unwrap_err();
    match err {
        ProcessInfoError::UnexpectedReply { term, .. } => {
            assert_eq!(*term, non_pid);
        }
        other => panic!("expected UnexpectedReply, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// process_flag/3 (save_calls)
// ---------------------------------------------------------------------------

const PROCESS_FLAG: &str = "erlang:process_flag/3";

#[test]
fn process_flag_save_calls_small_integer_reply_decodes() {
    let v = parse_process_flag_save_calls_reply(Term::SmallInteger(0), PROCESS_FLAG).unwrap();
    assert_eq!(v, 0);
}

#[test]
fn process_flag_save_calls_integer_reply_decodes() {
    let v = parse_process_flag_save_calls_reply(Term::Integer(5000), PROCESS_FLAG).unwrap();
    assert_eq!(v, 5000);
}

#[test]
fn process_flag_save_calls_non_integer_reply_is_unexpected_reply() {
    let err = parse_process_flag_save_calls_reply(atom_term("ok"), PROCESS_FLAG).unwrap_err();
    assert!(
        matches!(err, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn process_flag_save_calls_negative_integer_is_unexpected_reply() {
    // OTP's OldValue spec is non_neg_integer(); a negative reply would be a
    // decoder-visible OTP-contract violation, not a legitimate value.
    let err = parse_process_flag_save_calls_reply(Term::Integer(-1), PROCESS_FLAG).unwrap_err();
    assert!(
        matches!(err, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn process_flag_save_calls_max_bound_decodes_and_above_is_unexpected_reply() {
    let max_val = parse_process_flag_save_calls_reply(Term::Integer(10_000), PROCESS_FLAG).unwrap();
    assert_eq!(max_val, 10_000);

    let above_max =
        parse_process_flag_save_calls_reply(Term::Integer(10_001), PROCESS_FLAG).unwrap_err();
    assert!(
        matches!(above_max, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply for 10001, got {above_max:?}"
    );
}

#[test]
fn process_flag_save_calls_out_of_u16_range_is_unexpected_reply() {
    // No real OTP peer returns a save_calls value above the documented
    // 10000 cap, but the decoder must not silently truncate an
    // out-of-u16-range integer -- it surfaces a typed error instead.
    let too_big = i32::from(u16::MAX) + 1;
    let err =
        parse_process_flag_save_calls_reply(Term::Integer(too_big), PROCESS_FLAG).unwrap_err();
    assert!(
        matches!(err, ProcessInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn process_flag_save_calls_badrpc_nonlocal_pid_surfaces_bad_rpc() {
    // erlang.erl::process_flag/3 raises badarg when Pid is not local to the
    // executing node (line 5514); rpc:call/4 wraps that as
    // {badrpc, {'EXIT', {badarg, _}}}.
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("badarg")]);
    let err =
        parse_process_flag_save_calls_reply(badrpc(reason.clone()), PROCESS_FLAG).unwrap_err();
    let ProcessInfoError::BadRpc {
        call: "erlang:process_flag/3",
        reason: got,
    } = err
    else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(*got, reason);
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface ProcessInfoError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} tuple would surface as UnexpectedReply -- typed
// source discarded.
// ===========================================================================

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn binary_reason() -> (Term, *const u8) {
    let bytes = vec![1, 2, 3, 4];
    let allocation = bytes.as_ptr();
    (Term::Binary(bytes), allocation)
}

fn assert_binary_reason_moved(error: ProcessInfoError, call: &'static str, allocation: *const u8) {
    let ProcessInfoError::BadRpc {
        call: got_call,
        reason,
    } = error
    else {
        panic!("expected BadRpc");
    };
    assert_eq!(got_call, call);
    let Term::Binary(bytes) = reason.as_ref() else {
        panic!("expected binary reason");
    };
    assert_eq!(bytes.as_ptr(), allocation);
}

#[test]
fn process_info_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_process_info_reply(reply, "erlang:process_info", QueryForm::Default, &[])
        .unwrap_err();
    assert!(
        matches!(
            err,
            ProcessInfoError::BadRpc {
                call: "erlang:process_info",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn process_info_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_process_info_reply(
        badrpc(reason),
        "erlang:process_info",
        QueryForm::Default,
        &[],
    )
    .unwrap_err();
    assert_binary_reason_moved(error, "erlang:process_info", allocation);
}

#[test]
fn process_info_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_process_info_reply(
        badrpc(reason.clone()),
        "erlang:process_info",
        QueryForm::Default,
        &[],
    )
    .unwrap_err();
    let ProcessInfoError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn processes_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_processes_reply(reply, "erlang:processes").unwrap_err();
    assert!(
        matches!(
            err,
            ProcessInfoError::BadRpc {
                call: "erlang:processes",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn processes_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_processes_reply(badrpc(reason), "erlang:processes").unwrap_err();
    assert_binary_reason_moved(error, "erlang:processes", allocation);
}

#[test]
fn processes_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_processes_reply(badrpc(reason.clone()), "erlang:processes").unwrap_err();
    let ProcessInfoError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn process_flag_save_calls_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_process_flag_save_calls_reply(badrpc(reason), PROCESS_FLAG).unwrap_err();
    assert_binary_reason_moved(error, PROCESS_FLAG, allocation);
}
