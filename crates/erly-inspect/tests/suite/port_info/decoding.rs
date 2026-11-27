use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::Term;
use erly_inspect::port_info::{
    Item, Locking, PortInfo, PortInfoError, PortInfoItem, parse_port_info_item_reply,
    parse_port_info_reply, parse_ports_reply,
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

#[test]
fn ports_reply_improper_list_tail_is_unexpected_reply() {
    let first = make_port();
    let second = Port::new(atom("peer@example"), 42, 3);
    let reply = Term::List {
        elements: vec![Term::Port(first)],
        tail: Box::new(Term::Port(second)),
    };
    let err = parse_ports_reply(reply, "erlang:ports").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::UnexpectedReply {
                call: "erlang:ports",
                ..
            }
        ),
        "expected UnexpectedReply for improper ports list tail, got {err:?}"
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
    assert_eq!(info.links, Some(vec![]));
    assert_eq!(info.name, Some("test_driver".to_owned()));
    assert_eq!(info.input, Some(0));
    assert_eq!(info.output, Some(0));
    assert!(info.registered_name.is_none());
    assert_eq!(info.os_pid, None);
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
    assert_eq!(info.os_pid, Some(Some(12345)));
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
    assert_eq!(info.os_pid, Some(None));
}

#[test]
fn port_info_reply_empty_list_variant_is_unexpected_reply() {
    let empty_list = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let err = parse_port_info_reply(empty_list, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::UnexpectedReply {
                call: "erlang:port_info/1",
                ..
            }
        ),
        "expected UnexpectedReply for noncanonical empty list, got {err:?}"
    );
}

#[test]
fn port_info_reply_duplicate_recognized_key_is_malformed_proplist() {
    let dup_id = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(1)),
        tuple2(atom_term("id"), Term::SmallInteger(2)),
    ]);
    assert!(matches!(
        parse_port_info_reply(dup_id, "erlang:port_info/1"),
        Err(PortInfoError::MalformedPropertyList {
            call: "erlang:port_info/1",
            ..
        })
    ));

    // Explicit `{os_pid, undefined}` followed by another `os_pid` entry must
    // also be caught as a duplicate rather than overwritten.
    let dup_os_pid = proper_list(vec![
        tuple2(atom_term("os_pid"), atom_term("undefined")),
        tuple2(atom_term("os_pid"), Term::Integer(99)),
    ]);
    assert!(matches!(
        parse_port_info_reply(dup_os_pid, "erlang:port_info/1"),
        Err(PortInfoError::MalformedPropertyList {
            call: "erlang:port_info/1",
            ..
        })
    ));

    let dup_links = proper_list(vec![
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("links"), proper_list(vec![Term::Pid(make_pid())])),
    ]);
    assert!(matches!(
        parse_port_info_reply(dup_links, "erlang:port_info/1"),
        Err(PortInfoError::MalformedPropertyList {
            call: "erlang:port_info/1",
            ..
        })
    ));
}

#[test]
fn port_info_reply_distinguishes_absent_links_and_os_pid() {
    let reply = proper_list(vec![tuple2(atom_term("id"), Term::SmallInteger(9))]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .unwrap()
        .unwrap();
    assert_eq!(info.id, Some(9));
    assert_eq!(info.links, None);
    assert_eq!(info.os_pid, None);
}

#[test]
fn port_info_improper_pid_and_monitor_lists_are_rejected() {
    let pid = make_pid();
    let improper_pids = Term::List {
        elements: vec![Term::Pid(pid.clone())],
        tail: Box::new(Term::Pid(pid.clone())),
    };
    let links_item = tuple2(atom_term("links"), improper_pids.clone());
    assert!(matches!(
        parse_port_info_item_reply(links_item, &Item::Links, "erlang:port_info/2"),
        Err(PortInfoError::WrongValueType { key: "links", .. })
    ));
    let monitored_by_item = tuple2(atom_term("monitored_by"), improper_pids.clone());
    assert!(matches!(
        parse_port_info_item_reply(monitored_by_item, &Item::MonitoredBy, "erlang:port_info/2"),
        Err(PortInfoError::WrongValueType {
            key: "monitored_by",
            ..
        })
    ));
    let whole_reply = proper_list(vec![tuple2(atom_term("links"), improper_pids)]);
    assert!(matches!(
        parse_port_info_reply(whole_reply, "erlang:port_info/1"),
        Err(PortInfoError::WrongValueType { key: "links", .. })
    ));

    let improper_monitors = Term::List {
        elements: vec![tuple2(atom_term("process"), Term::Pid(pid.clone()))],
        tail: Box::new(tuple2(atom_term("process"), Term::Pid(pid))),
    };
    let monitors_item = tuple2(atom_term("monitors"), improper_monitors);
    assert!(matches!(
        parse_port_info_item_reply(monitors_item, &Item::Monitors, "erlang:port_info/2"),
        Err(PortInfoError::WrongValueType {
            key: "monitors",
            ..
        })
    ));
}

#[test]
fn port_info_segmented_proper_pid_and_monitor_lists_are_accepted() {
    // A proper list may arrive as chained segments: `[P1 | [P2]]` spells
    // the same list as `[P1, P2]`. The pid and monitor decoders must walk
    // segments to the final nil tail instead of rejecting the first
    // non-nil segment tail as improper.
    let first = make_pid();
    let second = Pid::new(atom("peer@example"), 7, 0, 2);
    let segmented_pids = Term::List {
        elements: vec![Term::Pid(first.clone())],
        tail: Box::new(Term::List {
            elements: vec![Term::Pid(second.clone())],
            tail: Box::new(Term::Nil),
        }),
    };
    let links = parse_port_info_item_reply(
        tuple2(atom_term("links"), segmented_pids.clone()),
        &Item::Links,
        "erlang:port_info/2",
    )
    .expect("segmented proper links must decode")
    .expect("a recognized item always yields Some");
    assert_eq!(links, PortInfoItem::Links(vec![first, second]));

    let monitored_by = parse_port_info_item_reply(
        tuple2(atom_term("monitored_by"), segmented_pids),
        &Item::MonitoredBy,
        "erlang:port_info/2",
    )
    .expect("segmented proper monitored_by must decode")
    .expect("a recognized item always yields Some");
    assert_eq!(
        monitored_by,
        PortInfoItem::MonitoredBy(vec![make_pid(), Pid::new(atom("peer@example"), 7, 0, 2)])
    );

    let monitor_first = make_pid();
    let monitor_second = Pid::new(atom("peer@example"), 9, 0, 2);
    let segmented_monitors = Term::List {
        elements: vec![tuple2(
            atom_term("process"),
            Term::Pid(monitor_first.clone()),
        )],
        tail: Box::new(Term::List {
            elements: vec![tuple2(
                atom_term("process"),
                Term::Pid(monitor_second.clone()),
            )],
            tail: Box::new(Term::Nil),
        }),
    };
    let monitors = parse_port_info_item_reply(
        tuple2(atom_term("monitors"), segmented_monitors),
        &Item::Monitors,
        "erlang:port_info/2",
    )
    .expect("segmented proper monitors must decode")
    .expect("a recognized item always yields Some");
    assert_eq!(
        monitors,
        PortInfoItem::Monitors(vec![monitor_first, monitor_second])
    );
}

#[test]
fn port_info_reply_unknown_keys_are_silently_ignored() {
    let reply = proper_list(vec![tuple2(
        atom_term("future_key_not_in_this_crate"),
        Term::SmallInteger(0),
    )]);
    // Unknown keys are forward-compat no-ops, leaving a live PortInfo intact.
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .expect("unknown keys should decode cleanly")
        .expect("unknown-key proplist must still yield Some(PortInfo)");
    assert_eq!(info, PortInfo::default());
}

#[test]
fn port_info_reply_unknown_key_preserves_recognized_fields() {
    let reply = proper_list(vec![
        tuple2(
            atom_term("future_key_not_in_this_crate"),
            Term::SmallInteger(0),
        ),
        tuple2(atom_term("id"), Term::SmallInteger(7)),
        tuple2(atom_term("input"), Term::SmallInteger(42)),
    ]);
    let info = parse_port_info_reply(reply, "erlang:port_info/1")
        .expect("mixed unknown/known proplist should decode")
        .expect("mixed proplist must yield Some(PortInfo)");
    assert_eq!(info.id, Some(7));
    assert_eq!(info.input, Some(42));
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
fn port_info_reply_improper_list_tail_is_unexpected_reply() {
    let reply = Term::List {
        elements: vec![tuple2(atom_term("id"), Term::SmallInteger(1))],
        tail: Box::new(Term::SmallInteger(99)),
    };
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::UnexpectedReply {
                call: "erlang:port_info/1",
                ..
            }
        ),
        "expected UnexpectedReply for improper port_info/1 proplist tail, got {err:?}"
    );
}

#[test]
fn port_info_reply_malformed_entry_wrong_tuple_size_is_malformed_proplist() {
    let reply = proper_list(vec![Term::Tuple(vec![
        atom_term("id"),
        Term::SmallInteger(1),
        atom_term("extra"),
    ])]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::MalformedPropertyList {
                call: "erlang:port_info/1",
                ..
            }
        ),
        "expected MalformedPropertyList for 3-tuple entry, got {err:?}"
    );
}

#[test]
fn port_info_reply_malformed_entry_non_atom_key_is_malformed_proplist() {
    let reply = proper_list(vec![tuple2(Term::SmallInteger(1), Term::SmallInteger(2))]);
    let err = parse_port_info_reply(reply, "erlang:port_info/1").unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoError::MalformedPropertyList {
                call: "erlang:port_info/1",
                ..
            }
        ),
        "expected MalformedPropertyList for non-atom key, got {err:?}"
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
