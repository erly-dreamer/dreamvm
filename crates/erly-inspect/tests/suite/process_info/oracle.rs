use erly_etf::{Term, decode_with_prefix};
use erly_inspect::process_info::{
    Item, ProcessInfoError, QueryForm, parse_process_flag_save_calls_reply,
    parse_process_info_reply, parse_processes_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/process_info_oracle.toml");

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
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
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
fn items_from_extra(extra: &str) -> Vec<Item> {
    extra
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| item_from_str(s.trim()))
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

/// `erlang:processes/0` -- decoder returns a non-empty Vec<Pid>.
fn assert_processes(entry: &Entry, reply: Term) {
    let pids = parse_processes_reply(reply, "erlang:processes/0")
        .unwrap_or_else(|e| panic!("{}: parse_processes_reply failed: {e:?}", entry.description));
    assert!(
        !pids.is_empty(),
        "{}: processes/0 must return at least one pid (the peer has live procs)",
        entry.description
    );
}

/// `erlang:process_info(Pid)` -- BIF-default 17-item proplist.
///
/// The probe targets a live anonymous pid so we expect `Some(info)`.
/// The BIF-default set includes these 17 items (per `pi_1_keys[]` in
/// `erl_bif_info.c:1007-1025`):
///   registered_name, current_function, initial_call, status,
///   messages, message_queue_len, links, dictionary, trap_exit,
///   error_handler, priority, group_leader, total_heap_size,
///   heap_size, stack_size, reductions, garbage_collection.
fn assert_all_items(entry: &Entry, reply: Term) {
    let info = parse_process_info_reply(reply, "erlang:process_info/1", QueryForm::Default, &[])
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_process_info_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| panic!("{}: expected Some(info), got None", entry.description));

    // The BIF-default reply always includes memory-adjacent integers.
    assert!(
        info.heap_size.is_some(),
        "{}: heap_size must be present in BIF-default reply",
        entry.description
    );
    assert!(
        info.total_heap_size.is_some(),
        "{}: total_heap_size must be present in BIF-default reply",
        entry.description
    );
    assert!(
        info.reductions.is_some(),
        "{}: reductions must be present in BIF-default reply",
        entry.description
    );
    assert!(
        info.status.is_some(),
        "{}: status must be present in BIF-default reply",
        entry.description
    );
    assert!(
        info.priority.is_some(),
        "{}: priority must be present in BIF-default reply",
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
/// OTP returns `{registered_name, []}` for an unregistered process.
/// The decoder maps `[]` to `None` on the `Option<Atom>` field
/// (`decode_registered_name` returns `Ok(None)` for `Term::Nil`).
fn assert_unregistered_name(entry: &Entry, reply: Term) {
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

    // `registered_name` is `Option<Atom>`. OTP returns `[]` for an unregistered
    // process; the decoder maps `[]` -> `None`. This scenario verifies the
    // real wire shape: OTP does emit `{registered_name, []}` in the proplist
    // and our decoder handles it correctly.
    assert!(
        info.registered_name.is_none(),
        "{}: registered_name must be None for unregistered pid (OTP returns [])",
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
