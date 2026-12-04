use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::Term;
use erly_symbols::{Pid, Port};

use erly_inspect::system_info::{
    BuildKind, CpuTopologyVariant, DynamicTrace, EmuFlavor, Endianness, MaxHeapSize,
    MaxHeapSizeOptions, MaxHeapSizeSettings, MemoryType, MultiSchedulingStatus, NodeFilter,
    NodesInfoOptions, OsFamily, OsType, OsVersion, SequentialTracer, Snif, StatisticsKey,
    SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    TimeOffset, TimeWarpMode, apply_system_info_value, parse_memory_one_reply, parse_memory_reply,
    parse_nodes_reply, parse_nodes_with_info_reply, parse_statistics_reply,
    parse_system_flag_reply, parse_system_info_reply,
};

const SYSTEM_INFO: &str = "erlang:system_info";
const STATISTICS: &str = "erlang:statistics";
const MEMORY: &str = "erlang:memory";
const NODES: &str = "erlang:nodes";
const SYSTEM_FLAG: &str = "erlang:system_flag";

fn uint(n: u64) -> Term {
    // Test values are always small enough to fit in i32.
    Term::Integer(n as i32)
}

// ---------------------------------------------------------------------------
// system_info: ETS settings, SNIFs, and sequential tracer
// ---------------------------------------------------------------------------

#[test]
fn ets_realloc_moves_decodes_boolean() {
    let value = parse_system_info_reply(
        atom_term("true"),
        SystemInfoKey::EtsReallocMoves,
        SYSTEM_INFO,
    )
    .expect("ets_realloc_moves");
    assert_eq!(value, SystemInfoValue::Boolean(true));
}

#[test]
fn ets_always_compress_decodes_boolean() {
    let value = parse_system_info_reply(
        atom_term("false"),
        SystemInfoKey::EtsAlwaysCompress,
        SYSTEM_INFO,
    )
    .expect("ets_always_compress");
    assert_eq!(value, SystemInfoValue::Boolean(false));
}

#[test]
fn ets_setting_rejects_non_boolean() {
    let err =
        parse_system_info_reply(uint(1), SystemInfoKey::EtsReallocMoves, SYSTEM_INFO).unwrap_err();
    assert!(matches!(
        err,
        SystemInfoError::DecodeKey {
            key: erly_inspect::system_info::ErrorKey::SystemInfo(SystemInfoKey::EtsReallocMoves),
            ..
        }
    ));
}

#[test]
fn snifs_decodes_mfa_list() {
    let reply = proper_list(vec![
        Term::Tuple(vec![atom_term("erlang"), atom_term("length"), uint(1)]),
        Term::Tuple(vec![atom_term("lists"), atom_term("reverse"), uint(2)]),
    ]);
    let value = parse_system_info_reply(reply, SystemInfoKey::Snifs, SYSTEM_INFO).expect("snifs");
    assert_eq!(
        value,
        SystemInfoValue::Snifs(vec![
            Snif {
                module: atom("erlang"),
                function: atom("length"),
                arity: 1,
            },
            Snif {
                module: atom("lists"),
                function: atom("reverse"),
                arity: 2,
            },
        ])
    );
}

#[test]
fn snifs_decodes_empty_list() {
    let value =
        parse_system_info_reply(Term::Nil, SystemInfoKey::Snifs, SYSTEM_INFO).expect("snifs");
    assert_eq!(value, SystemInfoValue::Snifs(vec![]));
}

#[test]
fn snifs_rejects_bad_tuple_shape() {
    let reply = proper_list(vec![Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("length"),
    ])]);
    let err = parse_system_info_reply(reply, SystemInfoKey::Snifs, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn snifs_rejects_non_atom_module() {
    let reply = proper_list(vec![Term::Tuple(vec![
        uint(1),
        atom_term("length"),
        uint(1),
    ])]);
    let err = parse_system_info_reply(reply, SystemInfoKey::Snifs, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn sequential_tracer_decodes_disabled() {
    let reply = Term::Tuple(vec![atom_term("sequential_tracer"), atom_term("false")]);
    let value = parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO)
        .expect("sequential_tracer");
    assert_eq!(
        value,
        SystemInfoValue::SequentialTracer(SequentialTracer::Disabled)
    );
}

#[test]
fn sequential_tracer_decodes_pid() {
    let pid = Pid::new(atom("peer@127.0.0.1"), 1, 2, 3);
    let reply = Term::Tuple(vec![atom_term("sequential_tracer"), Term::Pid(pid.clone())]);
    let value = parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO)
        .expect("sequential_tracer");
    assert_eq!(
        value,
        SystemInfoValue::SequentialTracer(SequentialTracer::Pid(pid))
    );
}

#[test]
fn sequential_tracer_decodes_port() {
    let port = Port::new(atom("peer@127.0.0.1"), 1, 2);
    let reply = Term::Tuple(vec![
        atom_term("sequential_tracer"),
        Term::Port(port.clone()),
    ]);
    let value = parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO)
        .expect("sequential_tracer");
    assert_eq!(
        value,
        SystemInfoValue::SequentialTracer(SequentialTracer::Port(port))
    );
}

#[test]
fn sequential_tracer_decodes_tracer_module() {
    // seq_trace:set_system_tracer/1 accepts `{Module, State}`; reading the
    // flag back reports the same pair inside the sequential_tracer wrapper.
    let reply = Term::Tuple(vec![
        atom_term("sequential_tracer"),
        Term::Tuple(vec![atom_term("my_tracer"), Term::Integer(7)]),
    ]);
    let value = parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO)
        .expect("tracer-module sequential_tracer");
    assert_eq!(
        value,
        SystemInfoValue::SequentialTracer(SequentialTracer::TracerModule {
            module: atom("my_tracer"),
            state: Term::Integer(7),
        })
    );
}

#[test]
fn sequential_tracer_rejects_non_atom_tracer_module() {
    let reply = Term::Tuple(vec![
        atom_term("sequential_tracer"),
        Term::Tuple(vec![Term::Integer(3), Term::Integer(7)]),
    ]);
    let err =
        parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn sequential_tracer_rejects_wrong_tuple_tag() {
    let reply = Term::Tuple(vec![atom_term("tracer"), atom_term("false")]);
    let err =
        parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn sequential_tracer_rejects_invalid_target() {
    let reply = Term::Tuple(vec![atom_term("sequential_tracer"), atom_term("undefined")]);
    let err =
        parse_system_info_reply(reply, SystemInfoKey::SequentialTracer, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn apply_system_info_value_stores_new_keys() {
    let snifs = vec![Snif {
        module: atom("erlang"),
        function: atom("length"),
        arity: 1,
    }];
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::CompatRel,
        SystemInfoValue::UnsignedInteger(29),
    );
    let os_type = OsType {
        family: OsFamily::Unix,
        name: atom("linux"),
    };
    let os_version = OsVersion {
        major: 6,
        minor: 8,
        release: 0,
    };
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::OsType,
        SystemInfoValue::OsType(os_type.clone()),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::OsVersion,
        SystemInfoValue::OsVersion(os_version),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::Endian,
        SystemInfoValue::Endianness(Endianness::Little),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::BreakIgnored,
        SystemInfoValue::Boolean(false),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::EtsReallocMoves,
        SystemInfoValue::Boolean(true),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::EtsAlwaysCompress,
        SystemInfoValue::Boolean(false),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::Snifs,
        SystemInfoValue::Snifs(snifs.clone()),
    );
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::SequentialTracer,
        SystemInfoValue::SequentialTracer(SequentialTracer::Disabled),
    );
    assert_eq!(info.compat_rel, Some(29));
    assert_eq!(info.os_type, Some(os_type));
    assert_eq!(info.os_version, Some(os_version));
    assert_eq!(info.endianness, Some(Endianness::Little));
    assert_eq!(info.break_ignored, Some(false));
    assert_eq!(info.ets_realloc_moves, Some(true));
    assert_eq!(info.ets_always_compress, Some(false));
    assert_eq!(info.snifs, Some(snifs));
    assert_eq!(info.sequential_tracer, Some(SequentialTracer::Disabled));
}

// ---------------------------------------------------------------------------
// system_info: string keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_otp_release_string_binary() {
    let reply = Term::Binary(b"28".to_vec());
    let val = parse_system_info_reply(reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap();
    assert!(matches!(val, erly_inspect::system_info::SystemInfoValue::String(s) if s == "28"));
}

#[test]
fn system_info_otp_release_malformed() {
    let reply = atom_term("not_a_string");
    let err = parse_system_info_reply(reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

// ---------------------------------------------------------------------------
// system_info: unsigned integer keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_process_count_integer() {
    let reply = uint(42);
    let val = parse_system_info_reply(reply, SystemInfoKey::ProcessCount, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::UnsignedInteger(42)
    ));
}

#[test]
fn system_info_compat_rel_integer() {
    let val = parse_system_info_reply(uint(29), SystemInfoKey::CompatRel, SYSTEM_INFO).unwrap();
    assert_eq!(val, SystemInfoValue::UnsignedInteger(29));
}

#[test]
fn system_info_compat_rel_malformed() {
    let err = parse_system_info_reply(atom_term("current"), SystemInfoKey::CompatRel, SYSTEM_INFO)
        .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_process_count_malformed() {
    let reply = atom_term("nope");
    let err = parse_system_info_reply(reply, SystemInfoKey::ProcessCount, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: operating system and native byte order
// ---------------------------------------------------------------------------

#[test]
fn system_info_os_type_decodes_unix() {
    let reply = Term::Tuple(vec![atom_term("unix"), atom_term("linux")]);
    let value = parse_system_info_reply(reply, SystemInfoKey::OsType, SYSTEM_INFO).unwrap();
    assert_eq!(
        value,
        SystemInfoValue::OsType(OsType {
            family: OsFamily::Unix,
            name: atom("linux"),
        })
    );
}

#[test]
fn system_info_os_type_decodes_win32() {
    let reply = Term::Tuple(vec![atom_term("win32"), atom_term("nt")]);
    let value = parse_system_info_reply(reply, SystemInfoKey::OsType, SYSTEM_INFO).unwrap();
    assert_eq!(
        value,
        SystemInfoValue::OsType(OsType {
            family: OsFamily::Win32,
            name: atom("nt"),
        })
    );
}

#[test]
fn system_info_os_type_rejects_unknown_family() {
    let reply = Term::Tuple(vec![atom_term("plan9"), atom_term("plan9")]);
    let error = parse_system_info_reply(reply, SystemInfoKey::OsType, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_os_type_rejects_non_atom_name() {
    let reply = Term::Tuple(vec![atom_term("unix"), Term::Binary(b"linux".to_vec())]);
    let error = parse_system_info_reply(reply, SystemInfoKey::OsType, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_os_type_rejects_wrong_tuple_arity() {
    let reply = Term::Tuple(vec![atom_term("unix")]);
    let error = parse_system_info_reply(reply, SystemInfoKey::OsType, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_os_version_decodes_three_components() {
    let reply = Term::Tuple(vec![uint(6), uint(8), uint(12)]);
    let value = parse_system_info_reply(reply, SystemInfoKey::OsVersion, SYSTEM_INFO).unwrap();
    assert_eq!(
        value,
        SystemInfoValue::OsVersion(OsVersion {
            major: 6,
            minor: 8,
            release: 12,
        })
    );
}

#[test]
fn system_info_os_version_rejects_negative_component() {
    let reply = Term::Tuple(vec![uint(6), Term::Integer(-1), uint(12)]);
    let error = parse_system_info_reply(reply, SystemInfoKey::OsVersion, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_os_version_rejects_wrong_tuple_arity() {
    let reply = Term::Tuple(vec![uint(6), uint(8)]);
    let error = parse_system_info_reply(reply, SystemInfoKey::OsVersion, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_endian_decodes_both_atoms() {
    assert_eq!(
        parse_system_info_reply(atom_term("big"), SystemInfoKey::Endian, SYSTEM_INFO).unwrap(),
        SystemInfoValue::Endianness(Endianness::Big)
    );
    assert_eq!(
        parse_system_info_reply(atom_term("little"), SystemInfoKey::Endian, SYSTEM_INFO).unwrap(),
        SystemInfoValue::Endianness(Endianness::Little)
    );
}

#[test]
fn system_info_endian_rejects_unknown_atom() {
    let error = parse_system_info_reply(atom_term("middle"), SystemInfoKey::Endian, SYSTEM_INFO)
        .unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: boolean keys
// ---------------------------------------------------------------------------

#[test]
fn system_info_smp_support_true() {
    let val =
        parse_system_info_reply(atom_term("true"), SystemInfoKey::SmpSupport, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::Boolean(true)
    ));
}

#[test]
fn system_info_smp_support_false() {
    let val = parse_system_info_reply(atom_term("false"), SystemInfoKey::SmpSupport, SYSTEM_INFO)
        .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::Boolean(false)
    ));
}

#[test]
fn system_info_bool_malformed() {
    let err = parse_system_info_reply(uint(1), SystemInfoKey::SmpSupport, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_break_ignored_decodes_boolean() {
    let value =
        parse_system_info_reply(atom_term("false"), SystemInfoKey::BreakIgnored, SYSTEM_INFO)
            .unwrap();
    assert_eq!(value, SystemInfoValue::Boolean(false));
}

#[test]
fn system_info_break_ignored_rejects_non_boolean() {
    let error =
        parse_system_info_reply(uint(0), SystemInfoKey::BreakIgnored, SYSTEM_INFO).unwrap_err();
    assert!(matches!(error, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: emu_flavor
// ---------------------------------------------------------------------------

#[test]
fn system_info_emu_flavor_jit() {
    let val =
        parse_system_info_reply(atom_term("jit"), SystemInfoKey::EmuFlavor, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::EmuFlavor(EmuFlavor::Jit)
    ));
}

#[test]
fn system_info_emu_flavor_emu() {
    let val =
        parse_system_info_reply(atom_term("emu"), SystemInfoKey::EmuFlavor, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::EmuFlavor(EmuFlavor::Emu)
    ));
}

#[test]
fn system_info_emu_flavor_unknown_atom() {
    let err = parse_system_info_reply(
        atom_term("warp_core"),
        SystemInfoKey::EmuFlavor,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_info_atom_scalars_report_the_requested_key_on_type_errors() {
    let keys = [
        SystemInfoKey::EmuFlavor,
        SystemInfoKey::EmuType,
        SystemInfoKey::BuildType,
        SystemInfoKey::TimeOffset,
        SystemInfoKey::TimeWarpMode,
        SystemInfoKey::DynamicTrace,
        SystemInfoKey::MultiScheduling,
        SystemInfoKey::TolerantTimeofday,
        SystemInfoKey::UpdateCpuInfo,
    ];

    for key in keys {
        let expected = key.clone();
        let err = parse_system_info_reply(uint(7), key, SYSTEM_INFO).unwrap_err();
        assert!(matches!(
            err,
            SystemInfoError::DecodeKey {
                key: erly_inspect::system_info::ErrorKey::SystemInfo(actual),
                ..
            } if actual == expected
        ));
    }
}

// ---------------------------------------------------------------------------
// system_info: build_type / emu_type
// ---------------------------------------------------------------------------

#[test]
fn system_info_build_type_opt() {
    let val =
        parse_system_info_reply(atom_term("opt"), SystemInfoKey::BuildType, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::BuildKind(BuildKind::Opt)
    ));
}

#[test]
fn system_info_emu_type_debug() {
    let val =
        parse_system_info_reply(atom_term("debug"), SystemInfoKey::EmuType, SYSTEM_INFO).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::BuildKind(BuildKind::Debug)
    ));
}

#[test]
fn system_info_build_type_asan() {
    let val =
        parse_system_info_reply(atom_term("asan"), SystemInfoKey::BuildType, SYSTEM_INFO).unwrap();
    assert_eq!(val, SystemInfoValue::BuildKind(BuildKind::Asan));
}

#[test]
fn system_info_emu_type_asan() {
    let val =
        parse_system_info_reply(atom_term("asan"), SystemInfoKey::EmuType, SYSTEM_INFO).unwrap();
    assert_eq!(val, SystemInfoValue::BuildKind(BuildKind::Asan));
}

#[test]
fn system_info_build_type_malformed() {
    let err = parse_system_info_reply(
        atom_term("warp_drive"),
        SystemInfoKey::BuildType,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: logical_processors (unknown | integer)
// ---------------------------------------------------------------------------

#[test]
fn system_info_logical_processors_known() {
    let val =
        parse_system_info_reply(uint(8), SystemInfoKey::LogicalProcessors, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::LogicalProcessors(Some(8))
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_logical_processors_unknown() {
    let val = parse_system_info_reply(
        atom_term("unknown"),
        SystemInfoKey::LogicalProcessors,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::LogicalProcessors(None)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_integer_scalars_report_the_requested_key_on_type_errors() {
    let keys = [
        SystemInfoKey::LogicalProcessors,
        SystemInfoKey::LogicalProcessorsOnline,
        SystemInfoKey::LogicalProcessorsAvailable,
        SystemInfoKey::CpuQuota,
    ];

    for key in keys {
        let expected = key.clone();
        let err =
            parse_system_info_reply(atom_term("not_an_integer"), key, SYSTEM_INFO).unwrap_err();
        assert!(matches!(
            err,
            SystemInfoError::DecodeKey {
                key: erly_inspect::system_info::ErrorKey::SystemInfo(actual),
                ..
            } if actual == expected
        ));
    }
}

// ---------------------------------------------------------------------------
// system_info: time_offset
// ---------------------------------------------------------------------------

#[test]
fn system_info_time_offset_preliminary() {
    let val = parse_system_info_reply(
        atom_term("preliminary"),
        SystemInfoKey::TimeOffset,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeOffset(TimeOffset::Preliminary)
    ));
}

#[test]
fn system_info_time_offset_final() {
    let val = parse_system_info_reply(atom_term("final"), SystemInfoKey::TimeOffset, SYSTEM_INFO)
        .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeOffset(TimeOffset::Final)
    ));
}

#[test]
fn system_info_time_offset_volatile() {
    let val = parse_system_info_reply(
        atom_term("volatile"),
        SystemInfoKey::TimeOffset,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeOffset(TimeOffset::Volatile)
    ));
}

#[test]
fn system_info_time_offset_malformed() {
    let err = parse_system_info_reply(
        atom_term("sporadic"),
        SystemInfoKey::TimeOffset,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: time_warp_mode
// ---------------------------------------------------------------------------

#[test]
fn system_info_time_warp_mode_no_time_warp() {
    let val = parse_system_info_reply(
        atom_term("no_time_warp"),
        SystemInfoKey::TimeWarpMode,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::NoTimeWarp)
    ));
}

#[test]
fn system_info_time_warp_mode_single() {
    let val = parse_system_info_reply(
        atom_term("single_time_warp"),
        SystemInfoKey::TimeWarpMode,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::SingleTimeWarp)
    ));
}

#[test]
fn system_info_time_warp_mode_multi() {
    let val = parse_system_info_reply(
        atom_term("multi_time_warp"),
        SystemInfoKey::TimeWarpMode,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::SystemInfoValue::TimeWarpMode(TimeWarpMode::MultiTimeWarp)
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
    let val = parse_system_info_reply(reply, SystemInfoKey::HeapSizes, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::HeapSizes(v) if v == &vec![233, 610, 1597]),
        "{val:?}"
    );
}

#[test]
fn system_info_heap_sizes_bad_element_reports_heap_sizes_key() {
    let reply = Term::List {
        elements: vec![uint(233), atom_term("not_a_size")],
        tail: Box::new(Term::Nil),
    };
    let err = parse_system_info_reply(reply, SystemInfoKey::HeapSizes, SYSTEM_INFO).unwrap_err();
    assert!(matches!(
        err,
        SystemInfoError::DecodeKey {
            key: erly_inspect::system_info::ErrorKey::SystemInfo(SystemInfoKey::HeapSizes),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// statistics: integer
// ---------------------------------------------------------------------------

#[test]
fn statistics_run_queue_integer() {
    let val = parse_statistics_reply(uint(3), StatisticsKey::RunQueue, STATISTICS).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::StatisticsValue::Integer(3)
    ));
}

#[test]
fn statistics_run_queue_malformed() {
    let err =
        parse_statistics_reply(atom_term("nope"), StatisticsKey::RunQueue, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// statistics: pair
// ---------------------------------------------------------------------------

#[test]
fn statistics_runtime_pair() {
    let reply = Term::Tuple(vec![uint(1000), uint(500)]);
    let val = parse_statistics_reply(reply, StatisticsKey::Runtime, STATISTICS).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::StatisticsValue::Pair(1000, 500)
    ));
}

#[test]
fn statistics_pair_malformed() {
    let reply = uint(42); // not a tuple
    let err = parse_statistics_reply(reply, StatisticsKey::Runtime, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// statistics: garbage_collection 3-tuple
// ---------------------------------------------------------------------------

#[test]
fn statistics_gc_triple() {
    let reply = Term::Tuple(vec![uint(50), uint(1_000_000), uint(0)]);
    let val = parse_statistics_reply(reply, StatisticsKey::GarbageCollection, STATISTICS).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::StatisticsValue::GarbageCollection {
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
    let val = parse_statistics_reply(reply, StatisticsKey::Io, STATISTICS).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::StatisticsValue::Io {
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
    let val = parse_statistics_reply(reply, StatisticsKey::RunQueueLengths, STATISTICS).unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::StatisticsValue::IntegerList(v) if *v == vec![1u64, 2, 3]),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// statistics: scheduler_wall_time list or undefined
// ---------------------------------------------------------------------------

#[test]
fn statistics_scheduler_wall_time_undefined() {
    let val = parse_statistics_reply(
        atom_term("undefined"),
        StatisticsKey::SchedulerWallTime,
        STATISTICS,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::StatisticsValue::SchedulerWallTime(None)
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
    let val = parse_statistics_reply(reply, StatisticsKey::SchedulerWallTime, STATISTICS).unwrap();
    match val {
        erly_inspect::system_info::StatisticsValue::SchedulerWallTime(Some(v)) => {
            assert_eq!(v.len(), 1);
            assert_eq!(v[0].scheduler_id, 1);
            assert_eq!(v[0].active_time, 500);
            assert_eq!(v[0].total_time, 1000);
        }
        other => panic!("expected Some scheduler wall time, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// statistics: wall_clock pair
// ---------------------------------------------------------------------------

#[test]
fn statistics_wall_clock_pair() {
    // `erlang:statistics(wall_clock)` returns `{TotalWallclockTime, WallclockTimeSinceLastCall}`
    // -- the same 2-tuple Pair shape as `runtime` and `context_switches`.
    // WallClock had no decode test; Runtime used the same code path but the
    // coverage did not extend to this key.
    let reply = Term::Tuple(vec![uint(5_000), uint(1_200)]);
    let val = parse_statistics_reply(reply, StatisticsKey::WallClock, STATISTICS).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::StatisticsValue::Pair(5_000, 1_200)
        ),
        "expected Pair(5000, 1200), got {val:?}"
    );
}

#[test]
fn statistics_wall_clock_malformed() {
    // Not a 2-tuple: decode must fail with DecodeKey.
    let reply = uint(42);
    let err = parse_statistics_reply(reply, StatisticsKey::WallClock, STATISTICS).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::DecodeKey { .. }),
        "expected DecodeKey on malformed WallClock reply, got {err:?}"
    );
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
    let snap = parse_memory_reply(reply, MEMORY).unwrap();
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
    let snap = parse_memory_reply(reply, MEMORY).unwrap();
    assert_eq!(snap.total, Some(42));
}

#[test]
fn memory_proplist_ignores_unknown_key_with_non_integer_value() {
    let reply = Term::List {
        elements: vec![
            Term::Tuple(vec![atom_term("total"), uint(42)]),
            Term::Tuple(vec![atom_term("future_key"), atom_term("not_a_number")]),
        ],
        tail: Box::new(Term::Nil),
    };
    let snap = parse_memory_reply(reply, MEMORY).unwrap();
    assert_eq!(snap.total, Some(42));
}

#[test]
fn memory_proplist_rejects_known_key_with_non_integer_value() {
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("total"), atom_term("lots")])],
        tail: Box::new(Term::Nil),
    };
    let err = parse_memory_reply(reply, MEMORY).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn memory_proplist_first_occurrence_wins_on_repeated_category() {
    // OTP's proplist lookup convention selects the first matching property:
    // a repeated category's value is skipped before decoding, so a later
    // malformed duplicate cannot fail a reply whose slot was already filled.
    let reply = Term::List {
        elements: vec![
            Term::Tuple(vec![atom_term("total"), uint(42)]),
            Term::Tuple(vec![atom_term("total"), atom_term("not_a_number")]),
            Term::Tuple(vec![atom_term("ets"), uint(15)]),
            Term::Tuple(vec![atom_term("ets"), uint(99)]),
        ],
        tail: Box::new(Term::Nil),
    };
    let snap = parse_memory_reply(reply, MEMORY).unwrap();
    assert_eq!(snap.total, Some(42));
    assert_eq!(snap.ets, Some(15));
}

#[test]
fn statistics_context_switches_requires_zero_reserved_slot() {
    let ok = Term::Tuple(vec![uint(1523), uint(0)]);
    let val = parse_statistics_reply(ok, StatisticsKey::ContextSwitches, STATISTICS).unwrap();
    assert!(matches!(
        val,
        erly_inspect::system_info::StatisticsValue::Pair(1523, 0)
    ));
    let bad = Term::Tuple(vec![uint(1523), uint(7)]);
    let err = parse_statistics_reply(bad, StatisticsKey::ContextSwitches, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn statistics_gc_rejects_nonzero_reserved_field() {
    let bad = Term::Tuple(vec![uint(50), uint(1_000), uint(3)]);
    let err =
        parse_statistics_reply(bad, StatisticsKey::GarbageCollection, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn statistics_io_rejects_wrong_labels() {
    let swapped = Term::Tuple(vec![
        Term::Tuple(vec![atom_term("output"), uint(1)]),
        Term::Tuple(vec![atom_term("input"), uint(2)]),
    ]);
    let err = parse_statistics_reply(swapped, StatisticsKey::Io, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
    let unlabeled = Term::Tuple(vec![
        Term::Tuple(vec![uint(0), uint(1)]),
        Term::Tuple(vec![atom_term("output"), uint(2)]),
    ]);
    let err = parse_statistics_reply(unlabeled, StatisticsKey::Io, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
    // Valid input label, wrong output label: exercises the second check.
    let bad_output = Term::Tuple(vec![
        Term::Tuple(vec![atom_term("input"), uint(1)]),
        Term::Tuple(vec![atom_term("input"), uint(2)]),
    ]);
    let err = parse_statistics_reply(bad_output, StatisticsKey::Io, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn statistics_scheduler_wall_time_rejects_active_above_total() {
    for key in [
        StatisticsKey::SchedulerWallTime,
        StatisticsKey::SchedulerWallTimeAll,
    ] {
        let reply = Term::List {
            elements: vec![Term::Tuple(vec![uint(1), uint(11), uint(10)])],
            tail: Box::new(Term::Nil),
        };
        let err = parse_statistics_reply(reply, key, STATISTICS).unwrap_err();
        assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
    }
}

#[test]
fn statistics_reserved_zero_reports_the_rejected_value() {
    // Larger than i64::MAX: must be reported as itself, not saturated.
    let huge = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80],
    });
    let reply = Term::Tuple(vec![uint(1), huge.clone()]);
    let err =
        parse_statistics_reply(reply, StatisticsKey::ContextSwitches, STATISTICS).unwrap_err();
    match err {
        SystemInfoError::DecodeKey { got, .. } => {
            assert_eq!(got, erly_etf::describe_term(&huge));
        }
        other => panic!("expected DecodeKey, got {other:?}"),
    }
}

#[test]
fn statistics_scheduler_wall_time_rejects_zero_scheduler_id() {
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![uint(0), uint(5), uint(10)])],
        tail: Box::new(Term::Nil),
    };
    let err =
        parse_statistics_reply(reply, StatisticsKey::SchedulerWallTime, STATISTICS).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn statistics_microstate_accounting_rejects_non_list() {
    let err = parse_statistics_reply(
        atom_term("enabled"),
        StatisticsKey::MicrostateAccounting,
        STATISTICS,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn memory_proplist_bad_key_unexpected_reply_carries_full_entry() {
    // Regression: when a proplist entry's key position is not an atom,
    // UnexpectedReply.term should carry the full {Key, Value} entry, not
    // just the bad key term. Otherwise the diagnostic loses context.
    let bad_key = uint(42); // integer where an atom was expected
    let bad_entry = Term::Tuple(vec![bad_key.clone(), uint(123)]);
    let reply = Term::List {
        elements: vec![bad_entry.clone()],
        tail: Box::new(Term::Nil),
    };
    let err = parse_memory_reply(reply, MEMORY).unwrap_err();
    match err {
        SystemInfoError::UnexpectedReply { term, .. } => {
            assert_eq!(*term, bad_entry, "should carry full entry, not just key");
        }
        other => panic!("expected UnexpectedReply, got {other:?}"),
    }
}

#[test]
fn memory_non_list_is_unexpected() {
    // A bare-atom reply for `erlang:memory/0` is not a proplist; the decoder
    // surfaces `UnexpectedReply` rather than recursing into per-key decoding.
    let err = parse_memory_reply(atom_term("garbage"), MEMORY).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::UnexpectedReply { .. }),
        "{err:?}"
    );
}

#[test]
fn memory_one_returns_u64() {
    let val = parse_memory_one_reply(uint(12345), MemoryType::Total, MEMORY).unwrap();
    assert_eq!(val, 12345);
}

#[test]
fn memory_one_malformed() {
    let err = parse_memory_one_reply(atom_term("nope"), MemoryType::Total, MEMORY).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// nodes: list parsing
// ---------------------------------------------------------------------------

#[test]
fn nodes_empty_list() {
    let names = parse_nodes_reply(Term::Nil, NODES).unwrap();
    assert!(names.is_empty());
}

#[test]
fn nodes_non_list_is_unexpected() {
    let err = parse_nodes_reply(atom_term("garbage"), NODES).unwrap_err();
    assert!(matches!(err, SystemInfoError::UnexpectedReply { .. }));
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
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: true,
            node_type: false,
        },
        NODES,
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
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::This,
        &NodesInfoOptions {
            connection_id: true,
            node_type: false,
        },
        NODES,
    )
    .unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].connection_id, Some(None));
}

#[test]
fn nodes_with_info_connection_id_bigint_within_i64() {
    // The decoder deliberately accepts any integer that fits i64: a
    // superset of what the pinned producers emit and of OTP's public
    // `integer()` spec, so non-OTP or forward-compatible peers still
    // decode. 2_147_483_648 (above i32::MAX) arrives as BigInt on the
    // wire; the decoder must accept it without narrowing the domain.
    let big = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x80], // 0x80000000 = 2_147_483_648
    };
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("connection_id", Term::BigInt(big))],
    )]);
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: true,
            node_type: false,
        },
        NODES,
    )
    .unwrap();
    assert_eq!(infos[0].connection_id, Some(Some(2_147_483_648_i64)));
}

#[test]
fn nodes_with_info_requested_connection_id_key_absent_is_an_error() {
    // The pinned producers insert every requested key into every row.
    // A requested-but-absent key is a malformed reply, not OTP's
    // explicit `undefined` value, so it surfaces as a decode error.
    let reply = nodes_with_info_reply(vec![("peer@127.0.0.1", vec![])]);
    let err = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: true,
            node_type: false,
        },
        NODES,
    )
    .expect_err("requested connection_id must be present");
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn nodes_with_info_unrequested_connection_id_absent_still_decodes() {
    // Without the request flag, projection ignores the map entirely.
    let reply = nodes_with_info_reply(vec![("peer@127.0.0.1", vec![])]);
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: false,
            node_type: false,
        },
        NODES,
    )
    .unwrap();
    assert_eq!(infos[0].connection_id, None);
    assert_eq!(infos[0].node_type, None);
}

#[test]
fn nodes_with_info_requested_node_type_key_absent_is_an_error() {
    let reply = nodes_with_info_reply(vec![("peer@127.0.0.1", vec![])]);
    let err = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: false,
            node_type: true,
        },
        NODES,
    )
    .expect_err("requested node_type must be present");
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn nodes_with_info_requested_node_type_non_atom_is_an_error() {
    let reply = nodes_with_info_reply(vec![("peer@127.0.0.1", vec![("node_type", uint(3))])]);
    let err = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: false,
            node_type: true,
        },
        NODES,
    )
    .expect_err("requested node_type must be an atom");
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn nodes_with_info_non_map_metadata_slot_is_an_error() {
    // OTP's map-option route always builds the metadata slot as a map,
    // even when no fields were requested. A non-map carrier is a
    // malformed reply and must be rejected before projection.
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("peer@127.0.0.1"),
            atom_term("not_a_map"),
        ])],
        tail: Box::new(Term::Nil),
    };
    for opts in [
        NodesInfoOptions::default(),
        NodesInfoOptions {
            connection_id: true,
            node_type: true,
        },
    ] {
        let err = parse_nodes_with_info_reply(reply.clone(), &NodeFilter::Connected, &opts, NODES)
            .expect_err("non-map metadata slot");
        assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
    }
}

#[test]
fn nodes_reply_with_improper_tail_is_unexpected() {
    let reply = Term::List {
        elements: vec![atom_term("peer@127.0.0.1")],
        tail: Box::new(atom_term("improper_tail")),
    };
    let err = parse_nodes_reply(reply.clone(), NODES).expect_err("improper nodes tail");
    let SystemInfoError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    // The error carries the malformed reply as received, tail included.
    assert_eq!(*term, reply);
}

#[test]
fn nodes_with_info_reply_with_improper_tail_is_unexpected() {
    let mut reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("connection_id", uint(13_892_108))],
    )]);
    let Term::List { tail, .. } = &mut reply else {
        panic!("expected list reply");
    };
    **tail = atom_term("improper_tail");
    let err = parse_nodes_with_info_reply(
        reply.clone(),
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: true,
            node_type: false,
        },
        NODES,
    )
    .expect_err("improper nodes-with-info tail");
    let SystemInfoError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    assert_eq!(*term, reply);
}

#[test]
fn nodes_with_info_node_type_visible() {
    let reply = nodes_with_info_reply(vec![(
        "peer@127.0.0.1",
        vec![("node_type", atom_term("visible"))],
    )]);
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: false,
            node_type: true,
        },
        NODES,
    )
    .unwrap();
    assert_eq!(
        infos[0].node_type,
        Some(erly_inspect::system_info::NodeTypeInfo::Visible)
    );
}

#[test]
fn nodes_with_info_node_type_each_variant() {
    use erly_inspect::system_info::NodeTypeInfo;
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
        let infos = parse_nodes_with_info_reply(
            reply,
            &NodeFilter::Connected,
            &NodesInfoOptions {
                connection_id: false,
                node_type: true,
            },
            NODES,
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
    let err = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: false,
            node_type: true,
        },
        NODES,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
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
    let infos = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions {
            connection_id: true,
            node_type: true,
        },
        NODES,
    )
    .unwrap();
    assert_eq!(infos[0].connection_id, Some(Some(42)));
    assert_eq!(
        infos[0].node_type,
        Some(erly_inspect::system_info::NodeTypeInfo::Hidden)
    );
}

#[test]
fn nodes_with_info_moves_malformed_entry_into_error() {
    let payload = vec![1, 2, 3, 4];
    let payload_ptr = payload.as_ptr();
    let reply = proper_list(vec![Term::Binary(payload)]);

    let err = parse_nodes_with_info_reply(
        reply,
        &NodeFilter::Connected,
        &NodesInfoOptions::default(),
        NODES,
    )
    .expect_err("non-tuple entry");
    let SystemInfoError::UnexpectedReply { term, .. } = err else {
        panic!("expected UnexpectedReply");
    };
    let Term::Binary(payload) = term.as_ref() else {
        panic!("expected binary malformed entry");
    };

    assert_eq!(payload.as_ptr(), payload_ptr);
}

// ---------------------------------------------------------------------------
// system_flag: previous value decoding
// ---------------------------------------------------------------------------

#[test]
fn system_flag_previous_unsigned_integer() {
    let flag = SystemFlag::BacktraceDepth(20);
    let prev = parse_system_flag_reply(uint(10), &flag, SYSTEM_FLAG).unwrap();
    assert!(
        matches!(
            prev,
            erly_inspect::system_info::SystemFlagPrevious::UnsignedInteger(10)
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_unsigned_integer_above_u32_max() {
    use erly_etf::{BigInt, Sign};

    let value = u32::MAX as u64 + 1;
    let reply = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: {
            let mut digits = Vec::new();
            let mut rest = value;
            while rest > 0 {
                digits.push((rest & 0xff) as u8);
                rest >>= 8;
            }
            digits
        },
    });
    let flag = SystemFlag::BacktraceDepth(20);
    let prev = parse_system_flag_reply(reply, &flag, SYSTEM_FLAG).unwrap();
    assert_eq!(
        prev,
        erly_inspect::system_info::SystemFlagPrevious::UnsignedInteger(value)
    );
}

#[test]
fn system_flag_previous_boolean() {
    let flag = SystemFlag::SchedulerWallTime(true);
    let prev = parse_system_flag_reply(atom_term("false"), &flag, SYSTEM_FLAG).unwrap();
    assert!(
        matches!(
            prev,
            erly_inspect::system_info::SystemFlagPrevious::Boolean(false)
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_multi_scheduling_enabled() {
    let flag =
        SystemFlag::MultiScheduling(erly_inspect::system_info::MultiSchedulingBlockState::Block);
    let prev = parse_system_flag_reply(atom_term("enabled"), &flag, SYSTEM_FLAG).unwrap();
    assert!(
        matches!(
            prev,
            erly_inspect::system_info::SystemFlagPrevious::MultiSchedulingState(
                erly_inspect::system_info::MultiSchedulingState::Enabled
            )
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_multi_scheduling_blocked_normal() {
    // OTP's bif.c returns `am_blocked_normal` when normal scheduling is
    // already blocked on entry to system_flag(multi_scheduling, block_normal).
    // The spec at erlang.erl:9944 is narrower than the C runtime; the wire
    // bytes from bif.c:4980-4986 and :5431 are authoritative.
    let flag = SystemFlag::MultiScheduling(
        erly_inspect::system_info::MultiSchedulingBlockState::BlockNormal,
    );
    let prev = parse_system_flag_reply(atom_term("blocked_normal"), &flag, SYSTEM_FLAG).unwrap();
    assert!(
        matches!(
            prev,
            erly_inspect::system_info::SystemFlagPrevious::MultiSchedulingState(
                erly_inspect::system_info::MultiSchedulingState::BlockedNormal
            )
        ),
        "{prev:?}"
    );
}

#[test]
fn system_flag_previous_malformed() {
    let flag = SystemFlag::BacktraceDepth(20);
    let err = parse_system_flag_reply(atom_term("not_an_int"), &flag, SYSTEM_FLAG).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_flag_previous_max_heap_size_map() {
    let reply = Term::Map(vec![
        (atom_term("size"), uint(10_000)),
        (atom_term("kill"), atom_term("true")),
        (atom_term("error_logger"), atom_term("false")),
        (atom_term("include_shared_binaries"), atom_term("true")),
    ]);
    let flag = SystemFlag::MaxHeapSize(MaxHeapSize::Options(MaxHeapSizeOptions::new(20_000)));
    let prev = parse_system_flag_reply(reply, &flag, SYSTEM_FLAG).unwrap();
    assert_eq!(
        prev,
        SystemFlagPrevious::MaxHeapSize(MaxHeapSizeSettings {
            size: 10_000,
            kill: true,
            error_logger: false,
            include_shared_binaries: true,
        })
    );
}

#[test]
fn system_flag_previous_max_heap_size_rejects_non_map() {
    let flag = SystemFlag::MaxHeapSize(MaxHeapSize::Size(0));
    let err = parse_system_flag_reply(uint(10), &flag, SYSTEM_FLAG).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_flag_previous_max_heap_size_requires_normalized_fields() {
    let flag = SystemFlag::MaxHeapSize(MaxHeapSize::Size(0));
    let missing = Term::Map(vec![
        (atom_term("size"), uint(10_000)),
        (atom_term("kill"), atom_term("true")),
        (atom_term("error_logger"), atom_term("false")),
    ]);
    let err = parse_system_flag_reply(missing, &flag, SYSTEM_FLAG).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));

    let wrong_bool = Term::Map(vec![
        (atom_term("size"), uint(10_000)),
        (atom_term("kill"), atom_term("sometimes")),
        (atom_term("error_logger"), atom_term("false")),
        (atom_term("include_shared_binaries"), atom_term("true")),
    ]);
    let err = parse_system_flag_reply(wrong_bool, &flag, SYSTEM_FLAG).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn system_flag_previous_time_offset_states() {
    for (atom, expected) in [
        ("preliminary", TimeOffset::Preliminary),
        ("final", TimeOffset::Final),
        ("volatile", TimeOffset::Volatile),
    ] {
        let prev = parse_system_flag_reply(
            atom_term(atom),
            &SystemFlag::TimeOffsetFinalize,
            SYSTEM_FLAG,
        )
        .unwrap();
        assert_eq!(prev, SystemFlagPrevious::TimeOffset(expected));
    }
}

#[test]
fn system_flag_previous_time_offset_rejects_unknown_atom() {
    let err = parse_system_flag_reply(
        atom_term("unstable"),
        &SystemFlag::TimeOffsetFinalize,
        SYSTEM_FLAG,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

#[test]
fn new_integer_system_flags_decode_previous_values() {
    for flag in [
        SystemFlag::MinHeapSize(233),
        SystemFlag::MinBinVHeapSize(46422),
        SystemFlag::TraceControlWord(u32::MAX),
    ] {
        let prev = parse_system_flag_reply(uint(42), &flag, SYSTEM_FLAG).unwrap();
        assert_eq!(prev, SystemFlagPrevious::UnsignedInteger(42));
    }
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- OpaqueTerm pass-through
// ---------------------------------------------------------------------------

#[test]
fn system_info_allocated_areas_opaque() {
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("sys_misc"), uint(1024)])],
        tail: Box::new(Term::Nil),
    };
    let val =
        parse_system_info_reply(reply.clone(), SystemInfoKey::AllocatedAreas, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
        "{val:?}"
    );
}

#[test]
fn system_info_cpu_topology_opaque() {
    // cpu_topology returns a complex nested term; verify it passes through as OpaqueTerm.
    let reply = atom_term("undefined");
    let val =
        parse_system_info_reply(reply.clone(), SystemInfoKey::CpuTopology, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
        "{val:?}"
    );
}

#[test]
fn system_info_dist_opaque() {
    let reply = Term::Binary(b"dist_state".to_vec());
    let val = parse_system_info_reply(reply.clone(), SystemInfoKey::Dist, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- cpu_quota (pos_integer() | unknown)
// ---------------------------------------------------------------------------

#[test]
fn system_info_cpu_quota_known() {
    let val = parse_system_info_reply(uint(4), SystemInfoKey::CpuQuota, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::CpuQuota(Some(4))
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_cpu_quota_unknown() {
    let val = parse_system_info_reply(atom_term("unknown"), SystemInfoKey::CpuQuota, SYSTEM_INFO)
        .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::CpuQuota(None)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- delayed_node_table_gc (infinity | non_neg_integer())
// ---------------------------------------------------------------------------

#[test]
fn system_info_delayed_node_table_gc_integer() {
    let val =
        parse_system_info_reply(uint(10), SystemInfoKey::DelayedNodeTableGc, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::DelayedNodeTableGc(Some(10))
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_delayed_node_table_gc_infinity() {
    let val = parse_system_info_reply(
        atom_term("infinity"),
        SystemInfoKey::DelayedNodeTableGc,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::DelayedNodeTableGc(None)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- dist_buf_busy_limit (non_neg_integer())
// ---------------------------------------------------------------------------

#[test]
fn system_info_dist_buf_busy_limit() {
    let val =
        parse_system_info_reply(uint(1024), SystemInfoKey::DistBufBusyLimit, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(1024)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- dynamic_trace (none | dtrace | systemtap)
// ---------------------------------------------------------------------------

#[test]
fn system_info_dynamic_trace_none() {
    let val = parse_system_info_reply(atom_term("none"), SystemInfoKey::DynamicTrace, SYSTEM_INFO)
        .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::DynamicTrace(DynamicTrace::None)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_dynamic_trace_dtrace() {
    let val = parse_system_info_reply(
        atom_term("dtrace"),
        SystemInfoKey::DynamicTrace,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::DynamicTrace(DynamicTrace::DTrace)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_dynamic_trace_systemtap() {
    let val = parse_system_info_reply(
        atom_term("systemtap"),
        SystemInfoKey::DynamicTrace,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::DynamicTrace(DynamicTrace::SystemTap)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_dynamic_trace_malformed() {
    let err = parse_system_info_reply(
        atom_term("bpftrace"),
        SystemInfoKey::DynamicTrace,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- simple booleans
// ---------------------------------------------------------------------------

#[test]
fn system_info_dynamic_trace_probes_true() {
    let val = parse_system_info_reply(
        atom_term("true"),
        SystemInfoKey::DynamicTraceProbes,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::Boolean(true)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_eager_check_io_false() {
    let val = parse_system_info_reply(atom_term("false"), SystemInfoKey::EagerCheckIo, SYSTEM_INFO)
        .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::Boolean(false)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_port_parallelism_true() {
    let val = parse_system_info_reply(
        atom_term("true"),
        SystemInfoKey::PortParallelism,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::Boolean(true)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_threads_true() {
    let val =
        parse_system_info_reply(atom_term("true"), SystemInfoKey::Threads, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::Boolean(true)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- halt_flush_timeout (non_neg_integer() | infinity)
// ---------------------------------------------------------------------------

#[test]
fn system_info_halt_flush_timeout_integer() {
    let val =
        parse_system_info_reply(uint(5000), SystemInfoKey::HaltFlushTimeout, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::HaltFlushTimeout(Some(5000))
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_halt_flush_timeout_infinity() {
    let val = parse_system_info_reply(
        atom_term("infinity"),
        SystemInfoKey::HaltFlushTimeout,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::HaltFlushTimeout(None)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- multi_scheduling
// ---------------------------------------------------------------------------

#[test]
fn system_info_multi_scheduling_enabled() {
    let val = parse_system_info_reply(
        atom_term("enabled"),
        SystemInfoKey::MultiScheduling,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::MultiScheduling(
                MultiSchedulingStatus::Enabled
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_multi_scheduling_blocked() {
    let val = parse_system_info_reply(
        atom_term("blocked"),
        SystemInfoKey::MultiScheduling,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::MultiScheduling(
                MultiSchedulingStatus::Blocked
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_multi_scheduling_blocked_normal() {
    let val = parse_system_info_reply(
        atom_term("blocked_normal"),
        SystemInfoKey::MultiScheduling,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::MultiScheduling(
                MultiSchedulingStatus::BlockedNormal
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_multi_scheduling_disabled() {
    let val = parse_system_info_reply(
        atom_term("disabled"),
        SystemInfoKey::MultiScheduling,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::MultiScheduling(
                MultiSchedulingStatus::Disabled
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_multi_scheduling_malformed() {
    let err = parse_system_info_reply(
        atom_term("supercharged"),
        SystemInfoKey::MultiScheduling,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- outstanding_system_requests_limit / scheduler_id / trace_control_word
// ---------------------------------------------------------------------------

#[test]
fn system_info_outstanding_system_requests_limit_integer() {
    let val = parse_system_info_reply(
        uint(65536),
        SystemInfoKey::OutstandingSystemRequestsLimit,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(65536)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_scheduler_id_integer() {
    let val = parse_system_info_reply(uint(3), SystemInfoKey::SchedulerId, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(3)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_trace_control_word_integer() {
    let val =
        parse_system_info_reply(uint(0), SystemInfoKey::TraceControlWord, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(0)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- system_logger
// ---------------------------------------------------------------------------

#[test]
fn system_info_system_logger_logger_atom() {
    let val = parse_system_info_reply(
        atom_term("logger"),
        SystemInfoKey::SystemLogger,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::SystemLogger(
                erly_inspect::system_info::SystemLogger::Logger
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_system_logger_undefined() {
    let val = parse_system_info_reply(
        atom_term("undefined"),
        SystemInfoKey::SystemLogger,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::SystemLogger(
                erly_inspect::system_info::SystemLogger::Undefined
            )
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_system_logger_malformed() {
    let err =
        parse_system_info_reply(uint(42), SystemInfoKey::SystemLogger, SYSTEM_INFO).unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// system_info: widened keys -- tolerant_timeofday / update_cpu_info
// ---------------------------------------------------------------------------

#[test]
fn system_info_tolerant_timeofday_enabled() {
    let val = parse_system_info_reply(
        atom_term("enabled"),
        SystemInfoKey::TolerantTimeofday,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::TolerantTimeofday(true)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_tolerant_timeofday_disabled() {
    let val = parse_system_info_reply(
        atom_term("disabled"),
        SystemInfoKey::TolerantTimeofday,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::TolerantTimeofday(false)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_tolerant_timeofday_malformed() {
    let err = parse_system_info_reply(
        atom_term("maybe"),
        SystemInfoKey::TolerantTimeofday,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// apply_system_info_value: accumulator tests
//
// These verify the primary consumer-facing API for the multi-call
// system_info_many pattern. Without these tests, a mis-keyed variant in the
// match would silently discard decoded values and the caller's SystemInfo
// struct would remain unpopulated.
// ---------------------------------------------------------------------------

#[test]
fn apply_system_info_value_string_otp_release() {
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::OtpRelease,
        SystemInfoValue::String("28".to_owned()),
    );
    assert_eq!(info.otp_release.as_deref(), Some("28"));
}

#[test]
fn apply_system_info_value_unsigned_integer_schedulers() {
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::Schedulers,
        SystemInfoValue::UnsignedInteger(8),
    );
    assert_eq!(info.schedulers, Some(8));
}

#[test]
fn apply_system_info_value_boolean_smp_support() {
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::SmpSupport,
        SystemInfoValue::Boolean(true),
    );
    assert_eq!(info.smp_support, Some(true));
}

#[test]
fn apply_system_info_value_logical_processors() {
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::LogicalProcessors,
        SystemInfoValue::LogicalProcessors(Some(4)),
    );
    assert_eq!(info.logical_processors, Some(Some(4)));
}

#[test]
fn apply_system_info_value_wrong_variant_is_noop() {
    // Passing a value whose variant does not match the key leaves the field unset.
    // This documents the opt-in accumulation contract: mismatched variant = no update.
    let mut info = SystemInfo::default();
    apply_system_info_value(
        &mut info,
        &SystemInfoKey::Schedulers,
        SystemInfoValue::Boolean(true),
    );
    assert_eq!(info.schedulers, None);
}

#[test]
fn apply_system_info_value_borrows_parameterized_key() {
    let key = SystemInfoKey::AllocatorInfo(atom("binary_alloc"));
    let mut info = SystemInfo::default();

    apply_system_info_value(&mut info, &key, SystemInfoValue::OpaqueTerm(Term::Nil));

    assert!(matches!(
        key,
        SystemInfoKey::AllocatorInfo(ref allocator) if allocator.as_str() == "binary_alloc"
    ));
}

// ---------------------------------------------------------------------------
// Decoder u64->u32 overflow guard
//
// OTP returns non_neg_integer() for logical_processors, which can in theory
// be > u32::MAX. Without the bounds check the decoder would silently truncate,
// producing a wildly wrong value. The guard must surface DecodeKey.
// ---------------------------------------------------------------------------

#[test]
fn logical_processors_u64_overflow_is_rejected() {
    // u32::MAX + 1 cannot fit in u32 and must not silently wrap.
    let overflow = u32::MAX as u64 + 1;
    // The value cannot fit in i32; build a BigInt instead.
    use erly_etf::{BigInt, Sign};
    let reply = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: {
            let mut v = Vec::new();
            let mut r = overflow;
            while r > 0 {
                v.push((r & 0xff) as u8);
                r >>= 8;
            }
            v
        },
    });
    let err =
        parse_system_info_reply(reply, SystemInfoKey::LogicalProcessors, SYSTEM_INFO).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::DecodeKey { .. }),
        "expected DecodeKey for overflowing value, got {err:?}"
    );
}

/// `1 << 63` exceeds `i64::MAX`, so a diagnostic that renders the decoded
/// `u64` through an `i64` cast would show a wrong-sign value. The
/// descriptor must fall to `OtherShape` instead.
fn wide_positive_bigint() -> Term {
    use erly_etf::{BigInt, Sign};
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
    })
}

fn assert_diagnostic_is_other_shape(err: SystemInfoError) {
    let SystemInfoError::DecodeKey { got, .. } = err else {
        panic!("expected DecodeKey");
    };
    assert!(
        matches!(got, erly_inspect::system_info::TermDescription::OtherShape),
        "a magnitude above i64::MAX must describe as OtherShape, got {got}"
    );
}

#[test]
fn logical_processors_wide_value_diagnostic_has_no_wrong_sign() {
    let err = parse_system_info_reply(
        wide_positive_bigint(),
        SystemInfoKey::LogicalProcessors,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert_diagnostic_is_other_shape(err);
}

#[test]
fn cpu_quota_wide_value_diagnostic_has_no_wrong_sign() {
    let err = parse_system_info_reply(wide_positive_bigint(), SystemInfoKey::CpuQuota, SYSTEM_INFO)
        .unwrap_err();
    assert_diagnostic_is_other_shape(err);
}

#[test]
fn cpu_quota_u64_overflow_is_rejected() {
    use erly_etf::{BigInt, Sign};
    let overflow = u32::MAX as u64 + 1;
    let reply = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: {
            let mut v = Vec::new();
            let mut r = overflow;
            while r > 0 {
                v.push((r & 0xff) as u8);
                r >>= 8;
            }
            v
        },
    });
    let err = parse_system_info_reply(reply, SystemInfoKey::CpuQuota, SYSTEM_INFO).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::DecodeKey { .. }),
        "expected DecodeKey for overflowing cpu_quota value, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// decode_string: non-integer charlist element surfaces as DecodeKey
//
// The silent `_ => {}` drop allowed malformed charlists to produce truncated
// strings. A charlist element that is neither SmallInteger nor Integer
// indicates an OTP version mismatch and must surface as an error.
// ---------------------------------------------------------------------------

#[test]
fn decode_string_charlist_atom_element_is_rejected() {
    // A charlist like [$a, bad_atom, $c] -- the atom element must error, not be dropped.
    let reply = Term::List {
        elements: vec![
            Term::SmallInteger(b'a'),
            atom_term("bad_atom"),
            Term::SmallInteger(b'c'),
        ],
        tail: Box::new(Term::Nil),
    };
    let err = parse_system_info_reply(reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::DecodeKey { .. }),
        "expected DecodeKey for non-integer charlist element, got {err:?}"
    );
}

#[test]
fn decode_string_charlist_binary_element_is_rejected() {
    // A binary inside a charlist is also an invalid shape.
    let reply = Term::List {
        elements: vec![Term::Binary(b"28".to_vec())],
        tail: Box::new(Term::Nil),
    };
    let err = parse_system_info_reply(reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap_err();
    assert!(
        matches!(err, SystemInfoError::DecodeKey { .. }),
        "expected DecodeKey for binary charlist element, got {err:?}"
    );
}

#[test]
fn decode_string_valid_charlist_succeeds() {
    // Sanity: a charlist of valid codepoints still decodes correctly after the fix.
    let reply = Term::List {
        elements: vec![Term::SmallInteger(b'h'), Term::SmallInteger(b'i')],
        tail: Box::new(Term::Nil),
    };
    let val = parse_system_info_reply(reply, SystemInfoKey::OtpRelease, SYSTEM_INFO).unwrap();
    assert!(
        matches!(&val, SystemInfoValue::String(s) if s == "hi"),
        "expected String(\"hi\"), got {val:?}"
    );
}

#[test]
fn system_info_update_cpu_info_changed() {
    let val = parse_system_info_reply(
        atom_term("changed"),
        SystemInfoKey::UpdateCpuInfo,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UpdateCpuInfo(true)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_update_cpu_info_unchanged() {
    let val = parse_system_info_reply(
        atom_term("unchanged"),
        SystemInfoKey::UpdateCpuInfo,
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UpdateCpuInfo(false)
        ),
        "{val:?}"
    );
}

// ---------------------------------------------------------------------------
// system_info: parameterized tuple-form keys (F-0003)
//
// WordsizeInternal and WordsizeExternal return 4|8 (typed integer).
// AllocatorInfo / AllocatorSizes / CpuTopologyVariant return OpaqueTerm
// (typed reply decoder deferred; the allocator sub-shape is rich).
//
// Reference: erlang.erl:10419-10510; erl_bif_info.c:2508-2545.
// ---------------------------------------------------------------------------

#[test]
fn system_info_wordsize_internal_decodes_as_integer() {
    // system_info({wordsize, internal}) returns 4 or 8 (internal word size).
    // Decoder returns UnsignedInteger matching the atom-only Wordsize key.
    let val =
        parse_system_info_reply(uint(8), SystemInfoKey::WordsizeInternal, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(8)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_wordsize_external_decodes_as_integer() {
    // system_info({wordsize, external}) returns 4 or 8 (external word size).
    let val =
        parse_system_info_reply(uint(4), SystemInfoKey::WordsizeExternal, SYSTEM_INFO).unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::SystemInfoValue::UnsignedInteger(4)
        ),
        "{val:?}"
    );
}

#[test]
fn system_info_wordsize_internal_malformed() {
    let err = parse_system_info_reply(
        atom_term("big"),
        SystemInfoKey::WordsizeInternal,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn system_info_wordsize_rejects_out_of_domain_value() {
    // OTP declares wordsize() = 4 | 8 (erlang.erl:10505); an integer
    // outside that domain is a malformed reply, not a word size.
    for key in [
        SystemInfoKey::Wordsize,
        SystemInfoKey::WordsizeInternal,
        SystemInfoKey::WordsizeExternal,
    ] {
        let err = parse_system_info_reply(uint(7), key.clone(), SYSTEM_INFO).unwrap_err();
        assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
    }
}

#[test]
fn system_info_creation_rejects_negative_and_accepts_positive() {
    // The producer builds creation from the unsigned epmd creation
    // (erl_bif_info.c), so a negative reply is malformed.
    let err = parse_system_info_reply(Term::Integer(-3), SystemInfoKey::Creation, SYSTEM_INFO)
        .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
    let val = parse_system_info_reply(uint(2), SystemInfoKey::Creation, SYSTEM_INFO).unwrap();
    assert_eq!(val, SystemInfoValue::Integer(2));
}

#[test]
fn system_info_positive_count_keys_reject_zero() {
    // logical_processors / cpu_quota / scheduler_id /
    // outstanding_system_requests_limit are declared pos_integer() (or
    // `unknown`); zero is a malformed reply. trace_control_word is a bit
    // word and admits zero.
    for key in [
        SystemInfoKey::LogicalProcessors,
        SystemInfoKey::LogicalProcessorsOnline,
        SystemInfoKey::LogicalProcessorsAvailable,
        SystemInfoKey::CpuQuota,
        SystemInfoKey::SchedulerId,
        SystemInfoKey::OutstandingSystemRequestsLimit,
    ] {
        let err = parse_system_info_reply(uint(0), key.clone(), SYSTEM_INFO).unwrap_err();
        assert!(
            matches!(err, SystemInfoError::DecodeKey { .. }),
            "{key:?}: {err:?}"
        );
    }
    let val =
        parse_system_info_reply(uint(0), SystemInfoKey::TraceControlWord, SYSTEM_INFO).unwrap();
    assert_eq!(val, SystemInfoValue::UnsignedInteger(0));
}

#[test]
fn system_info_wordsize_external_malformed() {
    let err = parse_system_info_reply(
        atom_term("huge"),
        SystemInfoKey::WordsizeExternal,
        SYSTEM_INFO,
    )
    .unwrap_err();
    assert!(matches!(err, SystemInfoError::DecodeKey { .. }), "{err:?}");
}

#[test]
fn system_info_allocator_info_passthrough_as_opaque() {
    // {allocator, binary_alloc} reply is a complex nested term; decoder
    // returns OpaqueTerm (typed reply decoder deferred -- allocator sub-shape
    // is rich and consumer-specific). This is the same deferral pattern as
    // the atom-only Allocator key.
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![
            atom_term("vsn"),
            Term::List {
                elements: vec![uint(1), uint(2), uint(3)],
                tail: Box::new(Term::Nil),
            },
        ])],
        tail: Box::new(Term::Nil),
    };
    let val = parse_system_info_reply(
        reply.clone(),
        SystemInfoKey::AllocatorInfo(erly_symbols::Atom::from_utf8(b"binary_alloc").unwrap()),
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
        "{val:?}"
    );
}

#[test]
fn system_info_allocator_sizes_passthrough_as_opaque() {
    // {allocator_sizes, binary_alloc} -- no atom-only equivalent exists.
    // Decoder returns OpaqueTerm (typed reply decoder deferred).
    let reply = Term::List {
        elements: vec![Term::Tuple(vec![atom_term("mbcs"), uint(1024)])],
        tail: Box::new(Term::Nil),
    };
    let val = parse_system_info_reply(
        reply.clone(),
        SystemInfoKey::AllocatorSizes(erly_symbols::Atom::from_utf8(b"binary_alloc").unwrap()),
        SYSTEM_INFO,
    )
    .unwrap();
    assert!(
        matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
        "{val:?}"
    );
}

#[test]
fn system_info_cpu_topology_variant_passthrough_as_opaque() {
    // {cpu_topology, defined|detected|used} returns a complex topology term.
    // Decoder returns OpaqueTerm for all three variants.
    for variant in [
        CpuTopologyVariant::Defined,
        CpuTopologyVariant::Detected,
        CpuTopologyVariant::Used,
    ] {
        let reply = atom_term("undefined");
        let val = parse_system_info_reply(
            reply.clone(),
            SystemInfoKey::CpuTopologyVariant(variant),
            SYSTEM_INFO,
        )
        .unwrap();
        assert!(
            matches!(&val, erly_inspect::system_info::SystemInfoValue::OpaqueTerm(t) if *t == reply),
            "variant {variant:?}: {val:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// statistics: microstate_accounting
// ---------------------------------------------------------------------------

#[test]
fn statistics_microstate_accounting_undefined() {
    let val = parse_statistics_reply(
        atom_term("undefined"),
        StatisticsKey::MicrostateAccounting,
        STATISTICS,
    )
    .unwrap();
    assert!(
        matches!(
            val,
            erly_inspect::system_info::StatisticsValue::MicrostateAccounting(None)
        ),
        "{val:?}"
    );
}

#[test]
fn statistics_microstate_accounting_list_of_maps_passthrough() {
    // Build a minimal `[#{type => scheduler, id => 1, counters => #{}}]`.
    let counters_map = Term::Map(vec![]);
    let thread_map = Term::Map(vec![
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), uint(1)),
        (atom_term("counters"), counters_map),
    ]);
    let reply = Term::List {
        elements: vec![thread_map.clone()],
        tail: Box::new(Term::Nil),
    };
    let val = parse_statistics_reply(
        reply.clone(),
        StatisticsKey::MicrostateAccounting,
        STATISTICS,
    )
    .unwrap();
    match val {
        erly_inspect::system_info::StatisticsValue::MicrostateAccounting(Some(inner)) => {
            assert_eq!(inner, reply);
        }
        other => panic!("expected MicrostateAccounting(Some(_)), got {other:?}"),
    }
}

// ===========================================================================
// badrpc detection across all parse_*_reply entry points
// ===========================================================================

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn binary_reason() -> (Term, *const u8) {
    let bytes = vec![1, 2, 3, 4];
    let allocation = bytes.as_ptr();
    (Term::Binary(bytes), allocation)
}

fn assert_binary_reason_moved(error: SystemInfoError, call: &'static str, allocation: *const u8) {
    let SystemInfoError::BadRpc {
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
fn system_info_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_system_info_reply(
        badrpc(atom_term("nodedown")),
        SystemInfoKey::OtpRelease,
        SYSTEM_INFO,
    )
    .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:system_info",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn system_info_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_system_info_reply(badrpc(reason), SystemInfoKey::ProcessCount, SYSTEM_INFO)
        .expect_err("badrpc");
    assert_binary_reason_moved(err, SYSTEM_INFO, allocation);
}

#[test]
fn statistics_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_statistics_reply(
        badrpc(atom_term("nodedown")),
        StatisticsKey::RunQueue,
        STATISTICS,
    )
    .expect_err("badrpc should fail");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:statistics",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn statistics_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_statistics_reply(badrpc(reason), StatisticsKey::Reductions, STATISTICS)
        .expect_err("badrpc");
    assert_binary_reason_moved(err, STATISTICS, allocation);
}

#[test]
fn memory_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_memory_reply(badrpc(atom_term("nodedown")), MEMORY).expect_err("badrpc");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:memory",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn memory_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_memory_reply(badrpc(reason), MEMORY).expect_err("badrpc");
    assert_binary_reason_moved(err, MEMORY, allocation);
}

#[test]
fn memory_one_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_memory_one_reply(badrpc(atom_term("nodedown")), MemoryType::Total, MEMORY)
        .expect_err("badrpc");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:memory",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn memory_one_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err =
        parse_memory_one_reply(badrpc(reason), MemoryType::Processes, MEMORY).expect_err("badrpc");
    assert_binary_reason_moved(err, MEMORY, allocation);
}

#[test]
fn nodes_badrpc_nodedown_returns_bad_rpc() {
    let err = parse_nodes_reply(badrpc(atom_term("nodedown")), NODES).expect_err("badrpc");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:nodes",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn nodes_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let err = parse_nodes_reply(badrpc(reason), NODES).expect_err("badrpc");
    assert_binary_reason_moved(err, NODES, allocation);
}

#[test]
fn nodes_with_info_badrpc_nodedown_returns_bad_rpc() {
    let filter = NodeFilter::Visible;
    let opts = NodesInfoOptions::default();
    let err = parse_nodes_with_info_reply(badrpc(atom_term("nodedown")), &filter, &opts, NODES)
        .expect_err("badrpc");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:nodes",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn nodes_with_info_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let filter = NodeFilter::Visible;
    let opts = NodesInfoOptions::default();
    let err =
        parse_nodes_with_info_reply(badrpc(reason), &filter, &opts, NODES).expect_err("badrpc");
    assert_binary_reason_moved(err, NODES, allocation);
}

#[test]
fn system_flag_badrpc_nodedown_returns_bad_rpc() {
    let flag = SystemFlag::BacktraceDepth(8);
    let err = parse_system_flag_reply(badrpc(atom_term("nodedown")), &flag, "erlang:system_flag")
        .expect_err("badrpc");
    assert!(
        matches!(
            err,
            SystemInfoError::BadRpc {
                call: "erlang:system_flag",
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn system_flag_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let flag = SystemFlag::SchedulersOnline(4);
    let err =
        parse_system_flag_reply(badrpc(reason), &flag, "erlang:system_flag").expect_err("badrpc");
    assert_binary_reason_moved(err, "erlang:system_flag", allocation);
}
