use std::sync::Arc;
use std::sync::Mutex;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::system_info::blocking::{
    MaxHeapSize, MaxHeapSizeOptions, MaxHeapSizeSettings, MemoryType, MicrostateAccountingAction,
    NodeFilter, NodeInfo, NodeTypeInfo, NodesInfoOptions, StatisticsKey, SystemFlag,
    SystemFlagPrevious, SystemInfoClient, SystemInfoClientError, SystemInfoKey, SystemInfoValue,
    TimeOffset,
};
use erly_symbols::NodeName;

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (SystemInfoClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = SystemInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn uint(n: i32) -> Term {
    Term::Integer(n)
}

/// A valid system_info reply (integer).
fn si_reply() -> Term {
    uint(4)
}

/// A valid statistics reply (integer for run_queue).
fn stats_reply() -> Term {
    uint(1)
}

/// A valid memory() proplist reply.
fn memory_reply() -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom_term("total"), uint(1024)])],
        tail: Box::new(Term::Nil),
    }
}

/// A valid nodes() reply (empty list).
fn nodes_reply() -> Term {
    Term::Nil
}

/// A valid system_flag reply (previous = false boolean).
fn flag_reply() -> Term {
    atom_term("false")
}

/// Extract the call target `(M, F)` from a RegSend envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

fn extract_call_args(msg: &DistMessage) -> Vec<Term> {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    let Term::List { elements, tail } = &request[3] else {
        panic!("request args is a proper list");
    };
    assert_eq!(**tail, Term::Nil, "request args should be proper");
    elements.clone()
}

fn nodes_with_info_reply(entries: Vec<(&str, Vec<(&str, Term)>)>) -> Term {
    Term::List {
        elements: entries
            .into_iter()
            .map(|(name, pairs)| {
                Term::Tuple(vec![
                    atom_term(name),
                    Term::Map(
                        pairs
                            .into_iter()
                            .map(|(key, value)| (atom_term(key), value))
                            .collect(),
                    ),
                ])
            })
            .collect(),
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Behavioural guarantee 2: five sequential calls record five envelopes.
/// The call sequence: system_info -> statistics -> memory -> nodes -> system_flag.
#[test]
fn sequential_calls_send_five_envelopes_in_order() {
    let replies = vec![
        si_reply(),
        stats_reply(),
        memory_reply(),
        nodes_reply(),
        flag_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.system_info(SystemInfoKey::SchedulersOnline)
        .expect("system_info");
    live.statistics(StatisticsKey::RunQueue)
        .expect("statistics");
    live.memory().expect("memory");
    live.nodes().expect("nodes");
    live.system_flag(SystemFlag::SchedulerWallTime(true))
        .expect("system_flag");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "system_info");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "statistics");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "erlang");
    assert_eq!(f2, "memory");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "erlang");
    assert_eq!(f3, "nodes");

    let (m4, f4) = extract_call_target(&messages[4]);
    assert_eq!(m4, "erlang");
    assert_eq!(f4, "system_flag");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// Behavioural guarantee 4: a `DecodeKey` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: a tuple (wrong shape for a single integer)
    let bad = Term::Tuple(vec![atom_term("bad")]);
    // Second reply: a valid integer (for a second call)
    let good = uint(8);
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.system_info(SystemInfoKey::SchedulersOnline);
    assert!(
        matches!(first, Err(SystemInfoClientError::DecodeKey { .. })),
        "first call should fail with DecodeKey, got {first:?}"
    );

    let second = live.system_info(SystemInfoKey::ProcessCount);
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `memory_one` uses the correct function name.
#[test]
fn memory_one_sends_memory_function() {
    let (mut live, sent) = build_live_with_replies(vec![uint(999)]);
    live.memory_one(MemoryType::Total).expect("memory_one");
    let messages = sent.lock().unwrap();
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "memory");
}

/// `system_info_many` sends N envelopes for N keys.
#[test]
fn system_info_many_sends_n_envelopes() {
    let replies = vec![uint(4), uint(1000), uint(2000)];
    let (mut live, sent) = build_live_with_replies(replies);
    let keys = &[
        SystemInfoKey::SchedulersOnline,
        SystemInfoKey::ProcessCount,
        SystemInfoKey::AtomCount,
    ];
    live.system_info_many(keys).expect("system_info_many");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3);
}

/// `system_info_many` short-circuits on the first decode error and returns
/// immediately without sending remaining envelopes. The connection remains
/// usable for a subsequent successful call.
///
/// Setup: three replies where the second is malformed (a bare atom, wrong shape
/// for a `system_info` integer reply). `system_info_many` calls one key at a
/// time; the first succeeds, the second fails, and the third is never attempted.
#[test]
fn system_info_many_short_circuits_on_decode_error() {
    // First reply: valid integer (SchedulersOnline).
    let good1 = uint(4);
    // Second reply: wrong shape -> DecodeKey error.
    let bad = Term::Tuple(vec![atom_term("bad")]);
    // Third reply: consumed by the post-recovery single call below, since
    // the mock hands replies to pending aliases in queue order.
    let good3 = uint(42_000);
    // Fourth reply: never consumed. Its presence pins the FIFO expectation:
    // if the recovery call read this reply instead of the third, the exact
    // value assertion below would fail.
    let good4 = uint(99);

    let (mut live, sent) = build_live_with_replies(vec![good1, bad, good3, good4]);

    let keys = &[
        SystemInfoKey::SchedulersOnline,
        SystemInfoKey::ProcessCount,
        SystemInfoKey::AtomCount,
    ];
    let result = live.system_info_many(keys);
    assert!(
        matches!(result, Err(SystemInfoClientError::DecodeKey { .. })),
        "system_info_many should short-circuit with DecodeKey on the bad reply, got {result:?}"
    );

    // Only two envelopes sent: first key succeeded, second key's reply was bad,
    // third key was never attempted.
    {
        let messages = sent.lock().unwrap();
        assert_eq!(
            messages.len(),
            2,
            "expected exactly 2 envelopes sent (third was not attempted), got {}",
            messages.len()
        );
    }

    // Connection remains usable for a subsequent valid call, which consumes
    // the THIRD queued reply (the first unconsumed one), not the fourth.
    let subsequent = live.system_info(SystemInfoKey::SchedulersOnline);
    assert!(
        matches!(subsequent, Ok(SystemInfoValue::UnsignedInteger(42_000))),
        "recovery call must consume the next queued reply (42_000), got {subsequent:?}"
    );
}

/// `system_info_many` honors repeated keys: each reply is applied in turn,
/// including when both replies are equal values.
#[test]
fn system_info_many_accepts_repeated_keys() {
    let (mut live, sent) = build_live_with_replies(vec![uint(4), uint(4)]);

    let keys = &[SystemInfoKey::ProcessCount, SystemInfoKey::ProcessCount];
    let info = live.system_info_many(keys).expect("repeated keys accepted");
    assert_eq!(info.process_count, Some(4));

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected exactly 2 envelopes sent, got {}",
        messages.len()
    );
}

/// `system_info_many` rejects a key with no aggregate projection instead of
/// silently discarding its decoded value: opaque-term keys (here
/// `cpu_topology`) and the parameterized wordsize variants must be fetched
/// per-key with `system_info(key)`.
#[test]
fn system_info_many_rejects_keys_without_aggregate_projection() {
    // First reply: valid integer (ProcessCount).
    let good1 = uint(4);
    // Second reply: opaque term for cpu_topology, a valid decode with no
    // aggregate field.
    let opaque = atom_term("some_topology_shape");

    let (mut live, sent) = build_live_with_replies(vec![good1, opaque]);

    let keys = &[SystemInfoKey::ProcessCount, SystemInfoKey::CpuTopology];
    let result = live.system_info_many(keys);
    assert!(
        matches!(
            &result,
            Err(SystemInfoClientError::NoAggregateProjection { key })
                if matches!(key, SystemInfoKey::CpuTopology)
        ),
        "system_info_many must reject an unprojected key, got {result:?}"
    );

    // Both envelopes were sent: the projection check runs after the second
    // reply decodes.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected exactly 2 envelopes sent, got {}",
        messages.len()
    );
}

/// `Status::Unknown` -> `SystemInfoClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = SystemInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.schedulers_online();
    assert!(
        matches!(result, Err(SystemInfoClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// `nodes_filtered(Visible)` sends one envelope targeting `erlang:nodes`.
/// Verifies that the request encoding path is exercised and the reply
/// (an empty node list) is accepted as `Ok`.
#[test]
fn nodes_filtered_sends_one_envelope_and_accepts_empty_reply() {
    let (mut live, sent) = build_live_with_replies(vec![nodes_reply()]);
    let names = live
        .nodes_filtered(NodeFilter::Visible)
        .expect("nodes_filtered");
    assert!(names.is_empty(), "expected empty list, got {names:?}");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "expected one envelope");
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "nodes");
}

/// `nodes_with_info(Connected, {connection_id: false, node_type: false})`
/// sends one envelope targeting `erlang:nodes` and accepts an empty reply.
/// Exercises the request-encoding path and the reply-unwrapping path for
/// the two-argument BIF variant.
#[test]
fn nodes_with_info_sends_one_envelope_and_accepts_empty_reply() {
    let (mut live, sent) = build_live_with_replies(vec![nodes_reply()]);
    let opts = NodesInfoOptions::default();
    let infos = live
        .nodes_with_info(NodeFilter::Connected, opts)
        .expect("nodes_with_info");
    assert!(infos.is_empty(), "expected empty list, got {infos:?}");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "expected one envelope");
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "nodes");
}

#[test]
fn nodes_with_info_decodes_non_empty_reply() {
    let reply = nodes_with_info_reply(vec![(
        "peer@host",
        vec![
            ("connection_id", uint(42)),
            ("node_type", atom_term("hidden")),
        ],
    )]);
    let (mut live, sent) = build_live_with_replies(vec![reply]);
    let opts = NodesInfoOptions {
        connection_id: true,
        node_type: true,
    };

    let infos = live
        .nodes_with_info(NodeFilter::Connected, opts)
        .expect("nodes_with_info");

    assert_eq!(
        infos,
        vec![NodeInfo {
            name: NodeName::parse("peer@host").expect("valid node name"),
            connection_id: Some(Some(42)),
            node_type: Some(NodeTypeInfo::Hidden),
        }]
    );
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "expected one envelope");
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "erlang");
    assert_eq!(f, "nodes");
}

// ---------------------------------------------------------------------------
// nodes_with_info_iter
// ---------------------------------------------------------------------------

/// Empty cluster: `nodes_with_info_iter` over an empty `erlang:nodes/2`
/// reply yields zero items.
///
/// The RPC reply is monolithic; an empty list is valid OTP output.
#[test]
fn nodes_with_info_iter_empty_cluster_yields_no_items() {
    let (mut live, _sent) = build_live_with_replies(vec![nodes_reply()]);
    let opts = NodesInfoOptions::default();
    let items: Vec<_> = live
        .nodes_with_info_iter(NodeFilter::Connected, opts)
        .collect();
    assert!(items.is_empty(), "expected zero items, got {items:?}");
}

/// Single-node cluster: `nodes_with_info_iter` yields one `Ok(NodeInfo)`.
///
/// Builds the minimal wire shape OTP uses for `erlang:nodes/2`:
/// a list of `{NodeName, #{}}` pairs (empty map when no options requested).
#[test]
fn nodes_with_info_iter_single_node_yields_one_ok_item() {
    // OTP wire shape: [{atom_name, #{}}]
    // atom_term builds a Term::Atom; an empty map has no pairs.
    let map_term = Term::Map(vec![]);
    let pair = Term::Tuple(vec![atom_term("peer@host"), map_term]);
    let list_reply = Term::List {
        elements: vec![pair],
        tail: Box::new(Term::Nil),
    };

    let (mut live, _sent) = build_live_with_replies(vec![list_reply]);
    let opts = NodesInfoOptions::default();
    let items: Vec<_> = live
        .nodes_with_info_iter(NodeFilter::Connected, opts)
        .collect();
    assert_eq!(items.len(), 1, "expected one item, got {items:?}");
    let info = items.into_iter().next().unwrap().expect("expected Ok");
    assert_eq!(info.name.to_string(), "peer@host");
}

#[test]
fn nodes_with_info_iter_decode_error_yields_one_err_then_stops() {
    let reply = nodes_with_info_reply(vec![(
        "peer@host",
        vec![("connection_id", atom_term("not_an_integer"))],
    )]);
    let (mut live, _sent) = build_live_with_replies(vec![reply]);
    let opts = NodesInfoOptions {
        connection_id: true,
        node_type: false,
    };
    let mut iter = live.nodes_with_info_iter(NodeFilter::Connected, opts);

    let first = iter.next();
    assert!(
        matches!(first, Some(Err(SystemInfoClientError::DecodeKey { .. }))),
        "expected one Err(DecodeKey), got {first:?}"
    );
    assert!(
        iter.next().is_none(),
        "iterator must end after the Err item"
    );
}

/// RPC-level failure: `nodes_with_info_iter` over a failing adapter yields
/// exactly one `Err` item and then ends.
///
/// The RPC reply is monolithic; a transport failure short-circuits the
/// whole call. The iterator surfaces this as one `Err` to keep the
/// caller's loop uniform (no special-case for the outer `Result`).
#[test]
fn nodes_with_info_iter_rpc_failure_yields_one_err_then_stops() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut live = SystemInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let opts = NodesInfoOptions::default();
    let mut iter = live.nodes_with_info_iter(NodeFilter::Connected, opts);
    let first = iter.next();
    assert!(
        matches!(first, Some(Err(SystemInfoClientError::Adapter(_)))),
        "expected one Err(Adapter), got {first:?}"
    );
    let second = iter.next();
    assert!(second.is_none(), "iterator must end after the Err item");
}

#[test]
fn system_flag_variants_send_expected_flag_atoms_and_decode_previous_values() {
    let replies = vec![
        uint(10),
        uint(4),
        uint(2),
        uint(128),
        atom_term("true"),
        uint(233),
        uint(46422),
        Term::Map(vec![
            (atom_term("size"), uint(0)),
            (atom_term("kill"), atom_term("true")),
            (atom_term("error_logger"), atom_term("true")),
            (atom_term("include_shared_binaries"), atom_term("false")),
        ]),
        uint(7),
        atom_term("volatile"),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    assert_eq!(
        live.system_flag(SystemFlag::FullsweepAfter(7))
            .expect("fullsweep_after"),
        SystemFlagPrevious::UnsignedInteger(10)
    );
    assert_eq!(
        live.system_flag(SystemFlag::SchedulersOnline(2))
            .expect("schedulers_online"),
        SystemFlagPrevious::UnsignedInteger(4)
    );
    assert_eq!(
        live.system_flag(SystemFlag::DirtyCpuSchedulersOnline(1))
            .expect("dirty_cpu_schedulers_online"),
        SystemFlagPrevious::UnsignedInteger(2)
    );
    assert_eq!(
        live.system_flag(SystemFlag::OutstandingSystemRequestsLimit(64))
            .expect("outstanding_system_requests_limit"),
        SystemFlagPrevious::UnsignedInteger(128)
    );
    assert_eq!(
        live.system_flag(SystemFlag::MicrostateAccounting(
            MicrostateAccountingAction::TrueAction
        ))
        .expect("microstate_accounting"),
        SystemFlagPrevious::Boolean(true)
    );
    assert_eq!(
        live.system_flag(SystemFlag::MinHeapSize(376))
            .expect("min_heap_size"),
        SystemFlagPrevious::UnsignedInteger(233)
    );
    assert_eq!(
        live.system_flag(SystemFlag::MinBinVHeapSize(50000))
            .expect("min_bin_vheap_size"),
        SystemFlagPrevious::UnsignedInteger(46422)
    );
    let max_options = MaxHeapSizeOptions {
        size: 100_000,
        kill: Some(false),
        error_logger: Some(true),
        include_shared_binaries: Some(true),
    };
    assert_eq!(
        live.system_flag(SystemFlag::MaxHeapSize(MaxHeapSize::Options(
            max_options.clone()
        )))
        .expect("max_heap_size"),
        SystemFlagPrevious::MaxHeapSize(MaxHeapSizeSettings {
            size: 0,
            kill: true,
            error_logger: true,
            include_shared_binaries: false,
        })
    );
    assert_eq!(
        live.system_flag(SystemFlag::TraceControlWord(9))
            .expect("trace_control_word"),
        SystemFlagPrevious::UnsignedInteger(7)
    );
    assert_eq!(
        live.system_flag(SystemFlag::TimeOffsetFinalize)
            .expect("time_offset"),
        SystemFlagPrevious::TimeOffset(TimeOffset::Volatile)
    );

    let messages = sent.lock().unwrap();
    let expected = [
        "fullsweep_after",
        "schedulers_online",
        "dirty_cpu_schedulers_online",
        "outstanding_system_requests_limit",
        "microstate_accounting",
        "min_heap_size",
        "min_bin_vheap_size",
        "max_heap_size",
        "trace_control_word",
        "time_offset",
    ];
    assert_eq!(messages.len(), expected.len());
    for (message, flag_name) in messages.iter().zip(expected) {
        let (m, f) = extract_call_target(message);
        assert_eq!(m, "erlang");
        assert_eq!(f, "system_flag");
        let args = extract_call_args(message);
        assert_eq!(args.len(), 2, "system_flag args");
        assert_eq!(args[0], atom_term(flag_name));
    }
    assert_eq!(
        extract_call_args(&messages[7])[1],
        Term::Map(vec![
            (atom_term("size"), uint(100_000)),
            (atom_term("kill"), atom_term("false")),
            (atom_term("error_logger"), atom_term("true")),
            (atom_term("include_shared_binaries"), atom_term("true")),
        ])
    );
}
