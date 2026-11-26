use std::collections::BTreeSet;

use erly_etf::{Term, decode_with_prefix};
use erly_inspect::process_info::{
    Item, Mfa, ProcessInfoError, ProcessPriority, ProcessStatus, QueryForm,
    parse_process_flag_save_calls_reply, parse_process_info_reply, parse_processes_reply,
};
use erly_symbols::{Atom, Pid};

const ORACLE_TOML: &str = include_str!("../../fixtures/process_info_oracle.toml");

const EXPECTED_ROSTER: [(&str, &str); 16] = [
    ("processes", "-"),
    ("all_items", "-"),
    ("single_item", "memory"),
    ("single_item", "message_queue_len"),
    ("single_item", "status"),
    ("single_item", "trap_exit"),
    ("single_item", "links"),
    ("single_item", "current_function"),
    ("multi_item", "memory,message_queue_len"),
    ("multi_item", "status,priority,trap_exit"),
    ("unregistered_name", "-"),
    ("named_pid", "-"),
    ("dict_pid", "-"),
    ("dead_pid", "-"),
    ("process_flag_local", "5"),
    ("process_flag_nonlocal", "-"),
];

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    scenario: String,
    extra: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    let mut seen = BTreeSet::new();
    for entry in &parsed.entry {
        assert!(
            seen.insert((entry.scenario.as_str(), entry.extra.as_str())),
            "duplicate oracle scenario ({}, {})",
            entry.scenario,
            entry.extra
        );
    }
    let expected: BTreeSet<(&str, &str)> = EXPECTED_ROSTER.into_iter().collect();
    assert_eq!(seen, expected, "process_info oracle roster mismatch");
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

/// Parse the comma-separated extra field into a vec of `Item` values.
///
/// Matches the Erlang probe grammar (`string:split(Extra, ",", all)` ->
/// `list_to_atom`), rejecting empty segments or surrounding whitespace.
fn items_from_extra(extra: &str) -> Vec<Item> {
    assert!(!extra.is_empty(), "oracle extra must not be empty");
    extra
        .split(',')
        .map(|s| {
            assert!(
                !s.is_empty() && s == s.trim(),
                "non-canonical selector token {s:?} in extra {extra:?}"
            );
            item_from_str(s)
        })
        .collect()
}

/// Map a lowercase item name string to the corresponding `Item` variant.
fn item_from_str(s: &str) -> Item {
    match s {
        "registered_name" => Item::RegisteredName,
        "current_function" => Item::CurrentFunction,
        "initial_call" => Item::InitialCall,
        "status" => Item::Status,
        "messages" => Item::Messages,
        "message_queue_len" => Item::MessageQueueLen,
        "links" => Item::Links,
        "monitors" => Item::Monitors,
        "monitored_by" => Item::MonitoredBy,
        "dictionary" => Item::Dictionary,
        "trap_exit" => Item::TrapExit,
        "error_handler" => Item::ErrorHandler,
        "heap_size" => Item::HeapSize,
        "stack_size" => Item::StackSize,
        "memory" => Item::Memory,
        "garbage_collection" => Item::GarbageCollection,
        "group_leader" => Item::GroupLeader,
        "reductions" => Item::Reductions,
        "priority" => Item::Priority,
        "trace" => Item::Trace,
        "binary" => Item::Binary,
        "sequential_trace_token" => Item::SequentialTraceToken,
        "catchlevel" => Item::Catchlevel,
        "backtrace" => Item::Backtrace,
        "last_calls" => Item::LastCalls,
        "total_heap_size" => Item::TotalHeapSize,
        "suspending" => Item::Suspending,
        "min_heap_size" => Item::MinHeapSize,
        "min_bin_vheap_size" => Item::MinBinVheapSize,
        "max_heap_size" => Item::MaxHeapSize,
        "current_location" => Item::CurrentLocation,
        "current_stacktrace" => Item::CurrentStacktrace,
        "message_queue_data" => Item::MessageQueueData,
        "garbage_collection_info" => Item::GarbageCollectionInfo,
        "magic_ref" => Item::MagicRef,
        "fullsweep_after" => Item::FullsweepAfter,
        "parent" => Item::Parent,
        "async_dist" => Item::AsyncDist,
        "label" => Item::Label,
        "priority_messages" => Item::PriorityMessages,
        other => panic!("unknown item name in oracle extra: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn process_info_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.scenario.as_str() {
            "processes" => assert_processes(entry, reply),
            "all_items" => assert_all_items(entry, reply),
            "single_item" => assert_single_item(entry, reply),
            "multi_item" => assert_multi_item(entry, reply),
            "named_pid" => assert_named_pid(entry, reply),
            "unregistered_name" => assert_unregistered_name(entry, reply),
            "dict_pid" => assert_dict_pid(entry, reply),
            "dead_pid" => assert_dead_pid(entry, reply),
            "process_flag_local" => assert_process_flag_local(entry, reply),
            "process_flag_nonlocal" => assert_process_flag_nonlocal(entry, reply),
            other => panic!("unknown scenario in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-scenario assertion helpers
// ---------------------------------------------------------------------------

/// `erlang:processes/0` -- decoder returns the complete ordered 51-pid capture.
fn assert_processes(entry: &Entry, reply: Term) {
    let pids = parse_processes_reply(reply, "erlang:processes/0")
        .unwrap_or_else(|e| panic!("{}: parse_processes_reply failed: {e:?}", entry.description));
    let node = Atom::known("pi_oracle_peer@127.0.0.1");
    let expected_ids: [u32; 51] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 43, 45, 46, 47, 49, 50, 51, 52, 53, 55, 56, 58, 59, 60, 61,
        62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 82, 83, 88, 90,
        92, 94, 96,
    ];
    let expected: Vec<Pid> = expected_ids
        .into_iter()
        .map(|id| Pid::new(node.clone(), id, 0, 0x6b01_13b1))
        .collect();
    assert_eq!(
        pids, expected,
        "{}: processes/0 must decode the exact ordered 51-pid capture",
        entry.description
    );
}

/// `erlang:process_info(Pid)` -- BIF-default proplist (16 captured properties;
/// `messages` is omitted from the default set and `registered_name` is omitted
/// when unregistered; `suspending` is included).
///
/// The probe targets a live anonymous pid sleeping in `timer:sleep/1`, so we
/// expect `Some(info)` with all 16 captured properties projected.
fn assert_all_items(entry: &Entry, reply: Term) {
    let info = parse_process_info_reply(reply, "erlang:process_info/1", QueryForm::Default, &[])
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_process_info_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    assert!(info.registered_name.is_none(), "{}", entry.description);
    assert_eq!(
        info.current_function,
        Some(Mfa::new(Atom::known("timer"), Atom::known("sleep"), 1)),
        "{}",
        entry.description
    );
    assert_eq!(
        info.initial_call,
        Some(Mfa::new(Atom::known("timer"), Atom::known("sleep"), 1)),
        "{}",
        entry.description
    );
    assert_eq!(
        info.status,
        Some(ProcessStatus::Waiting),
        "{}",
        entry.description
    );
    assert!(info.messages.is_none(), "{}", entry.description);
    assert_eq!(info.message_queue_len, Some(0), "{}", entry.description);
    assert_eq!(
        info.links.as_deref(),
        Some(&[][..]),
        "{}",
        entry.description
    );
    assert_eq!(
        info.dictionary.as_deref(),
        Some(&[][..]),
        "{}",
        entry.description
    );
    assert_eq!(info.trap_exit, Some(false), "{}", entry.description);
    assert_eq!(
        info.error_handler,
        Some(Atom::known("error_handler")),
        "{}",
        entry.description
    );
    assert_eq!(
        info.priority,
        Some(ProcessPriority::Normal),
        "{}",
        entry.description
    );
    assert_eq!(
        info.group_leader,
        Some(Pid::new(
            Atom::known("pi_oracle_peer@127.0.0.1"),
            74,
            0,
            0x6b01_13b1,
        )),
        "{}",
        entry.description
    );
    assert_eq!(info.total_heap_size, Some(233), "{}", entry.description);
    assert_eq!(info.heap_size, Some(233), "{}", entry.description);
    assert_eq!(info.stack_size, Some(1), "{}", entry.description);
    assert_eq!(info.reductions, Some(223), "{}", entry.description);

    let gc = info
        .garbage_collection
        .as_ref()
        .expect("garbage_collection present");
    assert_eq!(gc.minor_gcs, Some(0), "{}", entry.description);
    assert_eq!(gc.fullsweep_after, Some(65_535), "{}", entry.description);
    assert_eq!(gc.min_heap_size, Some(233), "{}", entry.description);
    assert_eq!(gc.min_bin_vheap_size, Some(46_422), "{}", entry.description);
    assert!(gc.max_heap_size.is_some(), "{}", entry.description);
    assert!(gc.extra.is_empty(), "{}", entry.description);

    assert_eq!(
        info.suspending.as_deref(),
        Some(&[][..]),
        "{}",
        entry.description
    );
}

/// `erlang:process_info(Pid, Item)` -- single item, plain atom form.
///
/// OTP's single-item form returns `{Item, Value}` not a proplist. The
/// decoder wraps this into the standard `ProcessInfo` struct.
fn assert_single_item(entry: &Entry, reply: Term) {
    let items = items_from_extra(&entry.extra);
    assert_eq!(
        items.len(),
        1,
        "{}: expected one item in extra",
        entry.description
    );
    let item = items[0].clone();
    let info =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            })
            .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    // Assert the queried item decoded into a non-None field.
    assert_item_present(&info, &item, entry);
}

/// `erlang:process_info(Pid, [I1, I2, ...])` -- explicit multi-item list.
fn assert_multi_item(entry: &Entry, reply: Term) {
    let items = items_from_extra(&entry.extra);
    assert!(
        items.len() > 1,
        "{}: expected multiple items in extra",
        entry.description
    );
    let info =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            })
            .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    for item in &items {
        assert_item_present(&info, item, entry);
    }
}

/// `erlang:process_info(NamedPid, [registered_name])` -- returns the atom.
fn assert_named_pid(entry: &Entry, reply: Term) {
    let items = [Item::RegisteredName];
    let info =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            })
            .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    // `registered_name` field is `Option<Atom>`: `Some(atom)` = registered.
    // The probe registered the pid as `oracle_named`.
    let name = info.registered_name.as_ref().unwrap_or_else(|| {
        panic!(
            "{}: registered_name must be Some(atom) for named pid",
            entry.description
        )
    });
    assert_eq!(
        name.as_str(),
        "oracle_named",
        "{}: registered_name must be oracle_named",
        entry.description
    );
}

/// `erlang:process_info(UnregisteredPid, [registered_name])` -- returns `[]`.
///
/// OTP returns `{registered_name, []}` for an unregistered process, which
/// normalizes to `None` on `ProcessInfo::registered_name` (shared with an
/// unqueried name). Checking the raw reply shape separately ensures the
/// fixture actually carries `[{registered_name, []}]`.
fn assert_unregistered_name(entry: &Entry, reply: Term) {
    assert_eq!(
        reply,
        Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("registered_name")),
                Term::Nil,
            ])],
            tail: Box::new(Term::Nil),
        },
        "{}: raw OTP reply must be [{{registered_name, []}}]",
        entry.description
    );
    let items = [Item::RegisteredName];
    let info =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            })
            .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    assert!(
        info.registered_name.is_none(),
        "{}: registered_name must normalize [] -> None for unregistered pid",
        entry.description
    );
}

/// `erlang:process_info(DictPid, [dictionary])` -- non-empty dictionary.
///
/// The probe targets `application_controller`, which always carries
/// OTP-internal entries (`$initial_call`, `$ancestors`) in its process
/// dictionary. The assertion verifies the dictionary decoder returns a
/// non-empty list of `(Term, Term)` pairs from the real OTP wire shape.
fn assert_dict_pid(entry: &Entry, reply: Term) {
    let items = [Item::Dictionary];
    let info =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            })
            .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    let dict = info
        .dictionary
        .as_ref()
        .unwrap_or_else(|| panic!("{}: dictionary must be present", entry.description));
    // application_controller always has OTP-internal dict entries.
    assert!(
        !dict.is_empty(),
        "{}: dictionary must be non-empty (application_controller has OTP-internal entries)",
        entry.description
    );
}

/// `erlang:process_info(DeadPid, [memory])` -- dead process returns undefined.
fn assert_dead_pid(entry: &Entry, reply: Term) {
    let items = [Item::Memory];
    let result =
        parse_process_info_reply(reply, "erlang:process_info/2", QueryForm::ItemList, &items)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: parse_process_info_reply failed: {e:?}",
                    entry.description
                )
            });
    assert!(
        result.is_none(),
        "{}: dead pid must decode to None (BIF returns undefined), got {:?}",
        entry.description,
        result
    );
}

/// `erlang:process_flag(TargetPid, save_calls, N)` -- peer-local pid, returns
/// the flag's previous value.
///
/// The probe's `TargetPid` has never had `save_calls` set before this
/// scenario runs, so the previous value OTP reports must be the documented
/// default: `0`.
fn assert_process_flag_local(entry: &Entry, reply: Term) {
    let old =
        parse_process_flag_save_calls_reply(reply, "erlang:process_flag/3").unwrap_or_else(|e| {
            panic!(
                "{}: parse_process_flag_save_calls_reply failed: {e:?}",
                entry.description
            )
        });
    assert_eq!(
        old, 0,
        "{}: TargetPid's save_calls previous value must be the default 0",
        entry.description
    );
}

/// `erlang:process_flag(ControlPid, save_calls, 1)` -- non-local pid, raises
/// `badarg` (`erlang.erl` line 5514), which `rpc:call/4` wraps as
/// `{badrpc, {'EXIT', {badarg, _}}}`.
fn assert_process_flag_nonlocal(entry: &Entry, reply: Term) {
    let err =
        parse_process_flag_save_calls_reply(reply, "erlang:process_flag/3").expect_err(&format!(
            "{}: expected an error for a non-local pid",
            entry.description
        ));
    assert!(
        matches!(err, ProcessInfoError::BadRpc { .. }),
        "{}: expected BadRpc, got {err:?}",
        entry.description
    );
}

/// Assert that the field corresponding to `item` is `Some` in `info`.
///
/// Covers the items actually used in single_item and multi_item scenarios.
fn assert_item_present(info: &erly_inspect::process_info::ProcessInfo, item: &Item, entry: &Entry) {
    let present = match item {
        Item::Memory => info.memory.is_some(),
        Item::MessageQueueLen => info.message_queue_len.is_some(),
        Item::Status => info.status.is_some(),
        Item::TrapExit => info.trap_exit.is_some(),
        Item::Links => info.links.is_some(),
        Item::Priority => info.priority.is_some(),
        Item::CurrentFunction => info.current_function.is_some(),
        _ => panic!(
            "{}: assert_item_present not implemented for {:?}",
            entry.description, item
        ),
    };
    assert!(
        present,
        "{}: item {:?} was queried but its field is None in the decoded result",
        entry.description, item
    );
}
