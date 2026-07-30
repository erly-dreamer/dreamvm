//! Unit tests for `port_info` BIF reply decoding.
//!
//! Tests the happy path and the typed-error paths for each decoder:
//! `parse_ports_reply`, `parse_port_info_reply`, and
//! `parse_port_info_item_reply`. Per ADR 0017's test-allocation discipline,
//! these tests call the parse functions directly with hand-built `Term`
//! values; no `Adapter`, no live client.

use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term, proper_list};
use erly_port_info::{
    Item, Locking, PortInfoError, PortInfoItem, parse_port_info_item_reply, parse_port_info_reply,
    parse_ports_reply,
};
use erly_symbols::{Atom, Pid, Port};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_port() -> Port {
    Port::new(atom("nonode@nohost"), 1, 1)
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::Tuple(vec![a, b])
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// parse_ports_reply
// ---------------------------------------------------------------------------

#[test]
fn ports_reply_nil_returns_empty() {
    let result = parse_ports_reply(Term::Nil, "erlang:ports");
    assert!(result.unwrap().is_empty());
}

#[test]
fn ports_reply_list_of_ports_returns_ports() {
    let first = make_port();
    let second = Port::new(atom("peer@example"), 42, 3);
    let reply = proper_list(vec![Term::Port(first.clone()), Term::Port(second.clone())]);
    let ports = parse_ports_reply(reply, "erlang:ports").unwrap();
    assert_eq!(ports, vec![first, second]);
}

#[test]
fn ports_reply_non_list_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_ports_reply(reply, "erlang:ports").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn ports_reply_list_with_non_port_element_is_wrong_value_type() {
    let reply = proper_list(vec![Term::SmallInteger(42)]);
    let err = parse_ports_reply(reply, "erlang:ports").unwrap_err();
    assert!(
        matches!(err, PortInfoError::WrongValueType { .. }),
        "expected WrongValueType, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// parse_port_info_reply
// ---------------------------------------------------------------------------

#[test]
fn port_info_reply_undefined_returns_none() {
    let reply = atom_term("undefined");
    let result = parse_port_info_reply(reply, "erlang:port_info/1").unwrap();
    assert!(result.is_none());
}

#[test]
fn port_info_reply_nil_is_unexpected_reply() {
    // `port_info/1` is spec'd `[ResultItem] | undefined`
    // (erts/preloaded/src/erlang.erl:12248-12259): a live port always
    // yields a non-empty proplist, never a bare `[]`. A top-level
    // `Term::Nil` must therefore surface as a typed `UnexpectedReply`,
    // not be fabricated into a live, all-default `PortInfo`. The
    // `[]`-for-missing-registered-name case lives on the `/2` item path.
    let err = parse_port_info_reply(Term::Nil, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply for a bare nil /1 reply, got {err:?}"
    );
}

#[test]
fn port_info_reply_full_proplist_decodes_known_keys() {
    let pid = make_pid();
    let reply = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(3)),
        tuple2(atom_term("connected"), Term::Pid(pid.clone())),
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("name"), charlist("test_driver")),
        tuple2(atom_term("input"), Term::SmallInteger(0)),
        tuple2(atom_term("output"), Term::SmallInteger(0)),
    ]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap()
        .unwrap();
    assert_eq!(info.id, Some(3));
    assert_eq!(info.connected, Some(pid));
    assert!(info.links.is_empty());
    assert_eq!(info.name, Some("test_driver".to_owned()));
    assert_eq!(info.input, Some(0));
    assert_eq!(info.output, Some(0));
    assert!(info.registered_name.is_none());
}

#[test]
fn port_info_reply_with_registered_name() {
    let pid = make_pid();
    let reply = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(5)),
        tuple2(atom_term("connected"), Term::Pid(pid)),
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("name"), charlist("my_port")),
        tuple2(atom_term("input"), Term::SmallInteger(10)),
        tuple2(atom_term("output"), Term::SmallInteger(20)),
        tuple2(atom_term("registered_name"), atom_term("my_reg_name")),
    ]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap()
        .unwrap();
    assert_eq!(
        info.registered_name,
        Some(Atom::from_utf8(b"my_reg_name").unwrap())
    );
}

#[test]
fn port_info_reply_with_os_pid() {
    let pid = make_pid();
    let reply = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(7)),
        tuple2(atom_term("connected"), Term::Pid(pid)),
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("name"), charlist("cmd")),
        tuple2(atom_term("input"), Term::SmallInteger(0)),
        tuple2(atom_term("output"), Term::SmallInteger(0)),
        tuple2(atom_term("os_pid"), Term::Integer(12345)),
    ]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap()
        .unwrap();
    assert_eq!(info.os_pid, Some(12345));
}

#[test]
fn port_info_reply_with_os_pid_undefined() {
    let pid = make_pid();
    let reply = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(7)),
        tuple2(atom_term("connected"), Term::Pid(pid)),
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("name"), charlist("pipe_port")),
        tuple2(atom_term("input"), Term::SmallInteger(0)),
        tuple2(atom_term("output"), Term::SmallInteger(0)),
        tuple2(atom_term("os_pid"), atom_term("undefined")),
    ]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap()
        .unwrap();
    assert_eq!(info.os_pid, None);
}

#[test]
fn port_info_reply_unknown_keys_are_silently_ignored() {
    let reply = proper_list(vec![tuple2(
        atom_term("future_key_not_in_this_crate"),
        Term::SmallInteger(0),
    )]);
    // Should not error -- unknown keys are forward-compat no-ops.
    let result = parse_port_info_reply(reply, "erlang:port_info/1");
    assert!(result.is_ok(), "unexpected error: {result:?}");
}

#[test]
fn port_info_reply_non_list_is_unexpected_reply() {
    let reply = atom_term("badrpc");
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn port_info_reply_malformed_entry_non_tuple_is_malformed_proplist() {
    let reply = proper_list(vec![Term::SmallInteger(99)]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(err, PortInfoError::MalformedPropertyList { .. }),
        "expected MalformedPropertyList, got {err:?}"
    );
}

#[test]
fn port_info_reply_wrong_type_for_id_is_wrong_value_type() {
    let reply = proper_list(vec![tuple2(atom_term("id"), atom_term("bad"))]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(err, PortInfoError::WrongValueType { key: "id", .. }),
        "expected WrongValueType for key `id`, got {err:?}"
    );
}

#[test]
fn port_info_reply_wrong_type_for_connected_is_wrong_value_type() {
    let reply = proper_list(vec![tuple2(atom_term("connected"), Term::SmallInteger(0))]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::WrongValueType {
                key: "connected",
                ..
            }
        ),
        "expected WrongValueType for `connected`, got {err:?}"
    );
}

#[test]
fn port_info_reply_non_pid_in_links_is_non_pid_in_list() {
    let reply = proper_list(vec![tuple2(
        atom_term("links"),
        proper_list(vec![atom_term("not_a_pid")]),
    )]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(err, PortInfoError::NonPidInList { key: "links", .. }),
        "expected NonPidInList for `links`, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// parse_port_info_item_reply
// ---------------------------------------------------------------------------

#[test]
fn port_info_item_undefined_returns_none() {
    let reply = atom_term("undefined");
    let result = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap();
    assert!(result.is_none());
}

#[test]
fn port_info_item_id_happy_path() {
    let reply = tuple2(atom_term("id"), Term::SmallInteger(42));
    let item = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Id(42));
}

#[test]
fn port_info_item_connected_happy_path() {
    let pid = make_pid();
    let reply = tuple2(atom_term("connected"), Term::Pid(pid.clone()));
    let item = parse_port_info_item_reply(reply, &Item::Connected, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Connected(pid));
}

#[test]
fn port_info_item_links_empty_happy_path() {
    let reply = tuple2(atom_term("links"), Term::Nil);
    let item = parse_port_info_item_reply(reply, &Item::Links, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Links(vec![]));
}

#[test]
fn port_info_item_links_with_pids() {
    let first = make_pid();
    let second = Pid::new(atom("peer@example"), 42, 7, 3);
    let reply = tuple2(
        atom_term("links"),
        proper_list(vec![Term::Pid(first.clone()), Term::Pid(second.clone())]),
    );
    let item = parse_port_info_item_reply(reply, &Item::Links, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Links(vec![first, second]));
}

#[test]
fn port_info_item_locking_port_level() {
    let reply = tuple2(atom_term("locking"), atom_term("port_level"));
    let item = parse_port_info_item_reply(reply, &Item::Locking, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Locking(Locking::PortLevel));
}

#[test]
fn port_info_item_locking_driver_level() {
    let reply = tuple2(atom_term("locking"), atom_term("driver_level"));
    let item = parse_port_info_item_reply(reply, &Item::Locking, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Locking(Locking::DriverLevel));
}

/// Per the OTP type spec at erts/preloaded/src/erlang.erl:12284, `false`
/// is a documented Locking value alongside `port_level` and `driver_level`.
/// The current in-tree C emitter at erl_bif_info.c:3863 only branches on
/// the two driver-locking modes, so this case is unreachable from a
/// stock OTP build today -- but a future driver-model change or a
/// third-party port driver could emit it, and the spec is the contract.
#[test]
fn port_info_item_locking_false() {
    let reply = tuple2(atom_term("locking"), atom_term("false"));
    let item = parse_port_info_item_reply(reply, &Item::Locking, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Locking(Locking::None));
}

#[test]
fn port_info_item_locking_unknown_atom_is_error() {
    let reply = tuple2(atom_term("locking"), atom_term("weird_locking"));
    let err = parse_port_info_item_reply(reply, &Item::Locking, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnknownLockingValue { .. }),
        "expected UnknownLockingValue, got {err:?}"
    );
}

#[test]
fn port_info_item_memory() {
    let reply = tuple2(atom_term("memory"), Term::Integer(1024));
    let item = parse_port_info_item_reply(reply, &Item::Memory, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Memory(1024));
}

#[test]
fn port_info_item_monitors_empty() {
    let reply = tuple2(atom_term("monitors"), Term::Nil);
    let item = parse_port_info_item_reply(reply, &Item::Monitors, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Monitors(vec![]));
}

#[test]
fn port_info_item_monitors_with_process_pid() {
    let first = make_pid();
    let second = Pid::new(atom("peer@example"), 42, 7, 3);
    let reply = tuple2(
        atom_term("monitors"),
        proper_list(vec![
            Term::Tuple(vec![atom_term("process"), Term::Pid(first.clone())]),
            Term::Tuple(vec![atom_term("process"), Term::Pid(second.clone())]),
        ]),
    );
    let item = parse_port_info_item_reply(reply, &Item::Monitors, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Monitors(vec![first, second]));
}

#[test]
fn port_info_item_name_happy_path() {
    let reply = tuple2(atom_term("name"), charlist("test_port"));
    let item = parse_port_info_item_reply(reply, &Item::Name, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Name("test_port".to_owned()));
}

#[test]
fn port_info_item_os_pid_some() {
    let reply = tuple2(atom_term("os_pid"), Term::Integer(9999));
    let item = parse_port_info_item_reply(reply, &Item::OsPid, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::OsPid(Some(9999)));
}

#[test]
fn port_info_item_os_pid_undefined() {
    let reply = tuple2(atom_term("os_pid"), atom_term("undefined"));
    let item = parse_port_info_item_reply(reply, &Item::OsPid, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::OsPid(None));
}

#[test]
fn port_info_item_parallelism_true() {
    let reply = tuple2(atom_term("parallelism"), atom_term("true"));
    let item = parse_port_info_item_reply(reply, &Item::Parallelism, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Parallelism(true));
}

#[test]
fn port_info_item_parallelism_false() {
    let reply = tuple2(atom_term("parallelism"), atom_term("false"));
    let item = parse_port_info_item_reply(reply, &Item::Parallelism, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::Parallelism(false));
}

#[test]
fn port_info_item_queue_size() {
    let reply = tuple2(atom_term("queue_size"), Term::SmallInteger(0));
    let item = parse_port_info_item_reply(reply, &Item::QueueSize, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::QueueSize(0));
}

#[test]
fn port_info_item_registered_name_with_name() {
    let reply = tuple2(atom_term("registered_name"), atom_term("my_port_name"));
    let item = parse_port_info_item_reply(reply, &Item::RegisteredName, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(
        item,
        PortInfoItem::RegisteredName(Some(Atom::from_utf8(b"my_port_name").unwrap()))
    );
}

#[test]
fn port_info_item_registered_name_empty_list_returns_none_name() {
    // OTP returns `[]` for `registered_name` when the port has no name.
    let reply = Term::Nil;
    let item = parse_port_info_item_reply(reply, &Item::RegisteredName, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::RegisteredName(None));
}

#[test]
fn port_info_item_non_tuple_reply_is_unexpected_reply() {
    let reply = Term::SmallInteger(0);
    let err = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn port_info_item_wrong_key_in_tuple_is_unexpected_reply() {
    // Reply key doesn't match what we asked for.
    let reply = tuple2(atom_term("connected"), Term::SmallInteger(42));
    let err = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(err, PortInfoError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn port_info_item_wrong_value_type_for_id() {
    let reply = tuple2(atom_term("id"), atom_term("not_an_integer"));
    let err = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(err, PortInfoError::WrongValueType { key: "id", .. }),
        "expected WrongValueType for `id`, got {err:?}"
    );
}

#[test]
fn port_info_item_wrong_value_type_for_connected() {
    let reply = tuple2(atom_term("connected"), Term::SmallInteger(0));
    let err =
        parse_port_info_item_reply(reply, &Item::Connected, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::WrongValueType {
                key: "connected",
                ..
            }
        ),
        "expected WrongValueType for `connected`, got {err:?}"
    );
}

#[test]
fn port_info_item_non_pid_in_links_list() {
    let reply = tuple2(
        atom_term("links"),
        proper_list(vec![atom_term("not_a_pid")]),
    );
    let err = parse_port_info_item_reply(reply, &Item::Links, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(err, PortInfoError::NonPidInList { key: "links", .. }),
        "expected NonPidInList, got {err:?}"
    );
}

#[test]
fn port_info_item_monitored_by_with_pids() {
    let first = make_pid();
    let second = Pid::new(atom("peer@example"), 42, 7, 3);
    let reply = tuple2(
        atom_term("monitored_by"),
        proper_list(vec![Term::Pid(first.clone()), Term::Pid(second.clone())]),
    );
    let item = parse_port_info_item_reply(reply, &Item::MonitoredBy, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item, PortInfoItem::MonitoredBy(vec![first, second]));
}

#[test]
fn port_info_item_input_and_output() {
    let reply_in = tuple2(atom_term("input"), Term::SmallInteger(100));
    let item_in = parse_port_info_item_reply(reply_in, &Item::Input, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item_in, PortInfoItem::Input(100));

    let reply_out = tuple2(atom_term("output"), Term::SmallInteger(200));
    let item_out = parse_port_info_item_reply(reply_out, &Item::Output, "erlang:port_info/2")
        .unwrap()
        .unwrap();
    assert_eq!(item_out, PortInfoItem::Output(200));
}

// ---------------------------------------------------------------------------
// Improper charlist rejection
// ---------------------------------------------------------------------------

/// An improper charlist for `name` (proper prefix + non-Nil tail atom) must
/// return `Err`, not `Ok` with the silently-decoded prefix.
///
/// `[104, 105 | bad]` encodes "hi" as the head but the tail is the atom
/// `bad`, making it improper.  The decoder must reject this.
#[test]
fn port_info_item_name_improper_charlist_is_error() {
    let improper_charlist = Term::List {
        elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
        tail: Box::new(atom_term("bad")),
    };
    let reply = tuple2(atom_term("name"), improper_charlist);
    let result = parse_port_info_item_reply(reply, &Item::Name, "erlang:port_info/2");
    assert!(
        matches!(
            result,
            Err(PortInfoError::WrongValueType { key: "name", .. })
        ),
        "expected WrongValueType for improper charlist, got {result:?}"
    );
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface PortInfoError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} tuple would surface as UnexpectedReply -- typed
// source discarded.
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn binary_reason() -> (Term, *const u8) {
    let bytes = vec![1, 2, 3, 4];
    let allocation = bytes.as_ptr();
    (Term::Binary(bytes), allocation)
}

fn assert_binary_reason_moved(error: PortInfoError, call: &'static str, allocation: *const u8) {
    let PortInfoError::BadRpc {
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
fn ports_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_ports_reply(reply, "erlang:ports").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::BadRpc {
                call: "erlang:ports",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn ports_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_ports_reply(badrpc(reason), "erlang:ports").unwrap_err();
    assert_binary_reason_moved(error, "erlang:ports", allocation);
}

#[test]
fn ports_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_ports_reply(badrpc(reason.clone()), "erlang:ports").unwrap_err();
    let PortInfoError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn port_info_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::BadRpc {
                call: "erlang:port_info/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn port_info_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_port_info_reply(badrpc(reason), "erlang:port_info/1").unwrap_err();
    assert_binary_reason_moved(error, "erlang:port_info/1", allocation);
}

#[test]
fn port_info_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_port_info_reply(badrpc(reason.clone()), "erlang:port_info/1").unwrap_err();
    let PortInfoError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn port_info_item_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_port_info_item_reply(reply, &Item::Id, "erlang:port_info/2").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::BadRpc {
                call: "erlang:port_info/2",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn port_info_item_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error =
        parse_port_info_item_reply(badrpc(reason), &Item::Id, "erlang:port_info/2").unwrap_err();
    assert_binary_reason_moved(error, "erlang:port_info/2", allocation);
}

#[test]
fn port_info_item_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_port_info_item_reply(badrpc(reason.clone()), &Item::Id, "erlang:port_info/2")
        .unwrap_err();
    let PortInfoError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}
