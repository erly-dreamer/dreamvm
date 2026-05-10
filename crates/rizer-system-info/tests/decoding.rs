//! Per-key decoder tests: happy path and malformed-shape coverage.
//!
//! Each key family has at least one happy-path test and at least one
//! malformed-input test that surfaces `DecodeKey`. Tests drive
//! `SystemInfoLive` via the mock-adapter harness.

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
    Adapter, BuildKind, EmuFlavor, MemoryType, StatisticsKey, SystemFlag, SystemInfoKey,
    SystemInfoLive, SystemInfoLiveError, TimeOffset, TimeWarpMode,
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
    SystemInfoLive::with_adapter(ReplyAdapter::new(replies), rpc, peer_info)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn uint(n: u64) -> Term {
    // Test values are always small enough to fit in i32.
    Term::Integer(n as i32)
}

// ---------------------------------------------------------------------------
// system_info: string keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_otp_release_string_binary() {
    let reply = Term::Binary(b"28".to_vec());
    let mut live = build_live(vec![reply]);
    let val = live.system_info(SystemInfoKey::OtpRelease).unwrap();
    assert!(matches!(val, rizer_system_info::SystemInfoValue::String(s) if s == "28"));
}

#[test]
fn system_info_otp_release_malformed() {
    let reply = atom_term("not_a_string");
    let mut live = build_live(vec![reply]);
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::DecodeKey { .. }),
        "{err:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: unsigned integer keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_process_count_integer() {
    let reply = uint(42);
    let mut live = build_live(vec![reply]);
    let val = live.system_info(SystemInfoKey::ProcessCount).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::UnsignedInteger(42)
    ));
}

#[test]
fn system_info_process_count_malformed() {
    let reply = atom_term("nope");
    let mut live = build_live(vec![reply]);
    let err = live.system_info(SystemInfoKey::ProcessCount).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: boolean keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_smp_support_true() {
    let mut live = build_live(vec![atom_term("true")]);
    let val = live.system_info(SystemInfoKey::SmpSupport).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::Boolean(true)
    ));
}

#[test]
fn system_info_smp_support_false() {
    let mut live = build_live(vec![atom_term("false")]);
    let val = live.system_info(SystemInfoKey::SmpSupport).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::Boolean(false)
    ));
}

#[test]
fn system_info_bool_malformed() {
    let mut live = build_live(vec![uint(1)]);
    let err = live.system_info(SystemInfoKey::SmpSupport).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: emu_flavor
// ---------------------------------------------------------------------------

#[test]
fn system_info_emu_flavor_jit() {
    let mut live = build_live(vec![atom_term("jit")]);
    let val = live.system_info(SystemInfoKey::EmuFlavor).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::EmuFlavor(EmuFlavor::Jit)
    ));
}

#[test]
fn system_info_emu_flavor_emu() {
    let mut live = build_live(vec![atom_term("emu")]);
    let val = live.system_info(SystemInfoKey::EmuFlavor).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::EmuFlavor(EmuFlavor::Emu)
    ));
}

#[test]
fn system_info_emu_flavor_unknown_atom() {
    let mut live = build_live(vec![atom_term("warp_core")]);
    let err = live.system_info(SystemInfoKey::EmuFlavor).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: build_type / emu_type
// ---------------------------------------------------------------------------

#[test]
fn system_info_build_type_opt() {
    let mut live = build_live(vec![atom_term("opt")]);
    let val = live.system_info(SystemInfoKey::BuildType).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::BuildKind(BuildKind::Opt)
    ));
}

#[test]
fn system_info_emu_type_debug() {
    let mut live = build_live(vec![atom_term("debug")]);
    let val = live.system_info(SystemInfoKey::EmuType).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::BuildKind(BuildKind::Debug)
    ));
}

#[test]
fn system_info_build_type_malformed() {
    let mut live = build_live(vec![atom_term("warp_drive")]);
    let err = live.system_info(SystemInfoKey::BuildType).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: logical_processors (unknown | integer)
// ---------------------------------------------------------------------------

#[test]
fn system_info_logical_processors_known() {
    let mut live = build_live(vec![uint(8)]);
    let val = live.system_info(SystemInfoKey::LogicalProcessors).unwrap();
    assert!(
        matches!(
            val,
            rizer_system_info::SystemInfoValue::LogicalProcessors(Some(8))
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_logical_processors_unknown() {
    let mut live = build_live(vec![atom_term("unknown")]);
    let val = live.system_info(SystemInfoKey::LogicalProcessors).unwrap();
    assert!(
        matches!(
            val,
            rizer_system_info::SystemInfoValue::LogicalProcessors(None)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: time_offset
// ---------------------------------------------------------------------------

#[test]
fn system_info_time_offset_preliminary() {
    let mut live = build_live(vec![atom_term("preliminary")]);
    let val = live.system_info(SystemInfoKey::TimeOffset).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeOffset(TimeOffset::Preliminary)
    ));
}

#[test]
fn system_info_time_offset_final() {
    let mut live = build_live(vec![atom_term("final")]);
    let val = live.system_info(SystemInfoKey::TimeOffset).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeOffset(TimeOffset::Final)
    ));
}

#[test]
fn system_info_time_offset_volatile() {
    let mut live = build_live(vec![atom_term("volatile")]);
    let val = live.system_info(SystemInfoKey::TimeOffset).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeOffset(TimeOffset::Volatile)
    ));
}

#[test]
fn system_info_time_offset_malformed() {
    let mut live = build_live(vec![atom_term("sporadic")]);
    let err = live.system_info(SystemInfoKey::TimeOffset).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: time_warp_mode
// ---------------------------------------------------------------------------

#[test]
fn system_info_time_warp_mode_no_time_warp() {
    let mut live = build_live(vec![atom_term("no_time_warp")]);
    let val = live.system_info(SystemInfoKey::TimeWarpMode).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::NoTimeWarp)
    ));
}

#[test]
fn system_info_time_warp_mode_single() {
    let mut live = build_live(vec![atom_term("single_time_warp")]);
    let val = live.system_info(SystemInfoKey::TimeWarpMode).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::SingleTimeWarp)
    ));
}

#[test]
fn system_info_time_warp_mode_multi() {
    let mut live = build_live(vec![atom_term("multi_time_warp")]);
    let val = live.system_info(SystemInfoKey::TimeWarpMode).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::MultiTimeWarp)
    ));
}

// ---------------------------------------------------------------------------
// system_info: heap_sizes list
// ---------------------------------------------------------------------------

#[test]
fn system_info_heap_sizes_list() {
    let reply = Term::List {
        elements: vec![uint(233), uint(610), uint(1597)],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let val = live.system_info(SystemInfoKey::HeapSizes).unwrap();
    assert!(
        matches!(&val, rizer_system_info::SystemInfoValue::HeapSizes(v) if v == &vec![233, 610, 1597]),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// statistics: integer
// ---------------------------------------------------------------------------

#[test]
fn statistics_run_queue_integer() {
    let mut live = build_live(vec![uint(3)]);
    let val = live.statistics(StatisticsKey::RunQueue).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::StatisticsValue::Integer(3)
    ));
}

#[test]
fn statistics_run_queue_malformed() {
    let mut live = build_live(vec![atom_term("nope")]);
    let err = live.statistics(StatisticsKey::RunQueue).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// statistics: pair
// ---------------------------------------------------------------------------

#[test]
fn statistics_runtime_pair() {
    let reply = Term::Tuple(vec![uint(1000), uint(500)]);
    let mut live = build_live(vec![reply]);
    let val = live.statistics(StatisticsKey::Runtime).unwrap();
    assert!(matches!(
        val,
        rizer_system_info::StatisticsValue::Pair(1000, 500)
    ));
}

#[test]
fn statistics_pair_malformed() {
    let reply = uint(42); // not a tuple
    let mut live = build_live(vec![reply]);
    let err = live.statistics(StatisticsKey::Runtime).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// statistics: garbage_collection 3-tuple
// ---------------------------------------------------------------------------

#[test]
fn statistics_gc_triple() {
    let reply = Term::Tuple(vec![uint(50), uint(1_000_000), uint(0)]);
    let mut live = build_live(vec![reply]);
    let val = live.statistics(StatisticsKey::GarbageCollection).unwrap();
    assert!(
        matches!(
            val,
            rizer_system_info::StatisticsValue::GarbageCollection {
                number_gcs: 50,
                words_reclaimed: 1_000_000,
            }
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// statistics: io nested tuple
// ---------------------------------------------------------------------------

#[test]
fn statistics_io_nested() {
    let input_tup = Term::Tuple(vec![atom_term("input"), uint(8192)]);
    let output_tup = Term::Tuple(vec![atom_term("output"), uint(4096)]);
    let reply = Term::Tuple(vec![input_tup, output_tup]);
    let mut live = build_live(vec![reply]);
    let val = live.statistics(StatisticsKey::Io).unwrap();
    assert!(
        matches!(
            val,
            rizer_system_info::StatisticsValue::Io {
                input: 8192,
                output: 4096,
            }
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// statistics: integer list
// ---------------------------------------------------------------------------

#[test]
fn statistics_run_queue_lengths_list() {
    let reply = Term::List {
        elements: vec![uint(1), uint(2), uint(3)],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let val = live.statistics(StatisticsKey::RunQueueLengths).unwrap();
    assert!(
        matches!(&val, rizer_system_info::StatisticsValue::IntegerList(v) if *v == vec![1u64, 2, 3]),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// statistics: scheduler_wall_time list or undefined
// ---------------------------------------------------------------------------

#[test]
fn statistics_scheduler_wall_time_undefined() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let val = live.statistics(StatisticsKey::SchedulerWallTime).unwrap();
    assert!(
        matches!(
            val,
            rizer_system_info::StatisticsValue::SchedulerWallTime(None)
        ),
        "{val:?}"
    );
}

#[test]
fn statistics_scheduler_wall_time_list() {
    let entry = Term::Tuple(vec![uint(1), uint(500), uint(1000)]);
    let reply = Term::List {
        elements: vec![entry],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let val = live.statistics(StatisticsKey::SchedulerWallTime).unwrap();
    match val {
        rizer_system_info::StatisticsValue::SchedulerWallTime(Some(v)) => {
            assert_eq!(v.len(), 1);
            assert_eq!(v[0].scheduler_id, 1);
            assert_eq!(v[0].active_time, 500);
            assert_eq!(v[0].total_time, 1000);
        }
        other => panic!("expected Some scheduler wall time, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// memory: proplist parsing
// ---------------------------------------------------------------------------

#[test]
fn memory_proplist_populates_all_known_fields() {
    let entries = vec![
        ("total", 100u64),
        ("processes", 50),
        ("processes_used", 45),
        ("system", 50),
        ("atom", 5),
        ("atom_used", 4),
        ("binary", 10),
        ("code", 20),
        ("ets", 15),
    ];
    let elements: Vec<Term> = entries
        .iter()
        .map(|(k, v)| Term::Tuple(vec![atom_term(k), uint(*v)]))
        .collect();
    let reply = Term::List {
        elements,
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let snap = live.memory().unwrap();
    assert_eq!(snap.total, Some(100));
    assert_eq!(snap.processes, Some(50));
    assert_eq!(snap.processes_used, Some(45));
    assert_eq!(snap.system, Some(50));
    assert_eq!(snap.atom, Some(5));
    assert_eq!(snap.atom_used, Some(4));
    assert_eq!(snap.binary, Some(10));
    assert_eq!(snap.code, Some(20));
    assert_eq!(snap.ets, Some(15));
}

#[test]
fn memory_proplist_ignores_unknown_keys() {
    // Future OTP may add keys we don't know about -- they should be silently ignored.
    let reply = Term::List {
        elements: vec![
            Term::Tuple(vec![atom_term("total"), uint(42)]),
            Term::Tuple(vec![atom_term("super_secret_future_key"), uint(999)]),
        ],
        tail: Box::new(Term::Nil),
    };
    let mut live = build_live(vec![reply]);
    let snap = live.memory().unwrap();
    assert_eq!(snap.total, Some(42));
}

#[test]
fn memory_one_returns_u64() {
    let mut live = build_live(vec![uint(12345)]);
    let val = live.memory_one(MemoryType::Total).unwrap();
    assert_eq!(val, 12345);
}

#[test]
fn memory_one_malformed() {
    let mut live = build_live(vec![atom_term("nope")]);
    let err = live.memory_one(MemoryType::Total).unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// nodes: list parsing
// ---------------------------------------------------------------------------

#[test]
fn nodes_empty_list() {
    let mut live = build_live(vec![Term::Nil]);
    let names = live.nodes().unwrap();
    assert!(names.is_empty());
}

#[test]
fn nodes_non_list_is_unexpected() {
    let mut live = build_live(vec![atom_term("garbage")]);
    let err = live.nodes().unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::UnexpectedReply { .. }));
}

// ---------------------------------------------------------------------------
// nodes_with_info: map-pair decoding per opts
// ---------------------------------------------------------------------------

/// Build a `[{NodeName, #{...}}]` reply for `nodes/2`.
fn nodes_with_info_reply(entries: Vec<(&str, Vec<(&str, Term)>)>) -> Term {
    let elements = entries
        .into_iter()
        .map(|(name, map_pairs)| {
            let pairs = map_pairs
                .into_iter()
                .map(|(k, v)| (atom_term(k), v))
                .collect();
            Term::Tuple(vec![atom_term(name), Term::Map(pairs)])
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

#[test]
fn nodes_with_info_connection_id_present_integer() {
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("connection_id", Term::Integer(13_892_108))],
    )]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: true,
                node_type: false,
            },
        )
        .unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].connection_id, Some(Some(13_892_108)));
    assert_eq!(infos[0].node_type, None);
}

#[test]
fn nodes_with_info_connection_id_undefined() {
    let reply = nodes_with_info_reply(vec![(
        "self@127.0.0.1",
        vec![("connection_id", atom_term("undefined"))],
    )]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::This,
            rizer_system_info::NodesInfoOptions {
                connection_id: true,
                node_type: false,
            },
        )
        .unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].connection_id, Some(None));
}

#[test]
fn nodes_with_info_connection_id_bigint_within_i64() {
    // ERTS uses Uint32 for connection_id (per erl_node_tables.h:141).
    // Values above i32::MAX (2_147_483_648..=4_294_967_295) encode as
    // BigInt on the wire. The decoder must still accept them.
    let big = rizer_etf::BigInt {
        sign: rizer_etf::Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x80], // 0x80000000 = 2_147_483_648
    };
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("connection_id", Term::BigInt(big))],
    )]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: true,
                node_type: false,
            },
        )
        .unwrap();
    assert_eq!(infos[0].connection_id, Some(Some(2_147_483_648_i64)));
}

#[test]
fn nodes_with_info_connection_id_key_absent() {
    // opts.connection_id requested but the BIF omitted the key from
    // the map (e.g. the node entry has no info for it).
    let reply = nodes_with_info_reply(vec![("peer@127.0.0.1", vec![])]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: true,
                node_type: false,
            },
        )
        .unwrap();
    // Key absent collapses to Some(None) per the current shape.
    assert_eq!(infos[0].connection_id, Some(None));
}

#[test]
fn nodes_with_info_node_type_visible() {
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("node_type", atom_term("visible"))],
    )]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: false,
                node_type: true,
            },
        )
        .unwrap();
    assert_eq!(
        infos[0].node_type,
        Some(rizer_system_info::NodeTypeInfo::Visible)
    );
}

#[test]
fn nodes_with_info_node_type_each_variant() {
    use rizer_system_info::NodeTypeInfo;
    for (atom_name, expected) in [
        ("visible", NodeTypeInfo::Visible),
        ("hidden", NodeTypeInfo::Hidden),
        ("this", NodeTypeInfo::This),
        ("known", NodeTypeInfo::Known),
    ] {
        let reply = nodes_with_info_reply(vec![(
            "peer@127.0.0.1",
            vec![("node_type", atom_term(atom_name))],
        )]);
        let mut live = build_live(vec![reply]);
        let infos = live
            .nodes_with_info(
                rizer_system_info::NodeFilter::Connected,
                rizer_system_info::NodesInfoOptions {
                    connection_id: false,
                    node_type: true,
                },
            )
            .unwrap();
        assert_eq!(infos[0].node_type, Some(expected), "atom: {atom_name}");
    }
}

#[test]
fn nodes_with_info_node_type_unknown_atom_decodes_as_error() {
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("node_type", atom_term("not_a_known_variant"))],
    )]);
    let mut live = build_live(vec![reply]);
    let err = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: false,
                node_type: true,
            },
        )
        .unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}

#[test]
fn nodes_with_info_both_keys_populated() {
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![
            ("connection_id", Term::Integer(42)),
            ("node_type", atom_term("hidden")),
        ],
    )]);
    let mut live = build_live(vec![reply]);
    let infos = live
        .nodes_with_info(
            rizer_system_info::NodeFilter::Connected,
            rizer_system_info::NodesInfoOptions {
                connection_id: true,
                node_type: true,
            },
        )
        .unwrap();
    assert_eq!(infos[0].connection_id, Some(Some(42)));
    assert_eq!(
        infos[0].node_type,
        Some(rizer_system_info::NodeTypeInfo::Hidden)
    );
}

// ---------------------------------------------------------------------------
// system_flag: previous value decoding
// ---------------------------------------------------------------------------

#[test]
fn system_flag_previous_unsigned_integer() {
    let mut live = build_live(vec![uint(10)]);
    let prev = live.system_flag(SystemFlag::BacktraceDepth(20)).unwrap();
    assert!(
        matches!(
            prev,
            rizer_system_info::SystemFlagPrevious::UnsignedInteger(10)
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_boolean() {
    let mut live = build_live(vec![atom_term("false")]);
    let prev = live
        .system_flag(SystemFlag::SchedulerWallTime(true))
        .unwrap();
    assert!(
        matches!(prev, rizer_system_info::SystemFlagPrevious::Boolean(false)),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_multi_scheduling_enabled() {
    let mut live = build_live(vec![atom_term("enabled")]);
    let prev = live
        .system_flag(SystemFlag::MultiScheduling(
            rizer_system_info::MultiSchedulingBlockState::Block,
        ))
        .unwrap();
    assert!(
        matches!(
            prev,
            rizer_system_info::SystemFlagPrevious::MultiSchedulingState(
                rizer_system_info::MultiSchedulingState::Enabled
            )
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_malformed() {
    let mut live = build_live(vec![atom_term("not_an_int")]);
    let err = live
        .system_flag(SystemFlag::BacktraceDepth(20))
        .unwrap_err();
    assert!(matches!(err, SystemInfoLiveError::DecodeKey { .. }));
}
