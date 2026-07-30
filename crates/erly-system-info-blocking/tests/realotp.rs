//! Real-OTP integration tests for `erly-system-info-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-system-info-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `system_info(OtpRelease)` -> assert string starts with `"28"`.
//! - `schedulers_online()` -> assert >= 1.
//! - `memory()` -> assert `total` is `Some` and non-zero.
//! - `nodes()` -> Ok; entries (if any) decode as well-formed `NodeName`.
//!   The test client connects with `DFLAG_PUBLISHED` so the BEAM sees us
//!   as a visible peer; the list is not necessarily empty.
//! - `nodes_filtered(This)` -> contains the fixture node.
//! - `system_flag(BacktraceDepth(8))` -> assert `UnsignedInteger(_)`.
//!   (`SchedulerWallTime` has a `kernel_refc` gen_server trap whose
//!   reply shape diverges from the spec; the unsigned-integer flags
//!   are direct and stable.)
//! - `statistics(RunQueue)` -> assert `Integer(_)`.

use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, expected_otp_release};
use erly_system_info_blocking::{
    Endianness, MaxHeapSize, MaxHeapSizeOptions, MemoryType, NodeFilter, NodesInfoOptions,
    OsFamily, StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfoClient,
    SystemInfoClientError, SystemInfoKey, SystemInfoValue, TimeOffset,
};

fn connect_to_fixture(fixture: &OtpFixture) -> SystemInfoClient {
    fixture
        .connect_live_with_retry(
            "sysinfo_client",
            std::time::Duration::from_secs(10),
            |local, peer, cookie, opts| SystemInfoClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.schedulers_online() {
                Ok(_) => SentinelStep::Ready,
                Err(SystemInfoClientError::NodeDown { .. })
                | Err(SystemInfoClientError::RpcTimeout { .. })
                | Err(SystemInfoClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("schedulers_online sentinel: {e:?}")),
            },
        )
        .expect("warmed SystemInfoClient within 10s")
}

/// Connect, exercise every public method per the DoD.
#[test]
fn system_info_blocking_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfotest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- system_info(OtpRelease) --
    let otp_release = live
        .system_info(SystemInfoKey::OtpRelease)
        .expect("system_info(OtpRelease)");
    match &otp_release {
        SystemInfoValue::String(s) => {
            eprintln!("otp_release: {s}");
            let expected = expected_otp_release();
            assert!(
                s.starts_with(&expected),
                "expected OTP release starting with '{}', got: {s}",
                expected
            );
        }
        other => panic!("expected String for OtpRelease, got {other:?}"),
    }

    // -- schedulers_online --
    let schedulers = live.schedulers_online().expect("schedulers_online");
    eprintln!("schedulers_online: {schedulers}");
    assert!(schedulers >= 1, "expected at least one scheduler");

    // -- memory --
    let mem = live.memory().expect("memory");
    eprintln!("memory total: {:?}", mem.total);
    assert!(mem.total.is_some(), "memory() should populate 'total'");
    assert!(mem.total.unwrap() > 0, "memory total should be non-zero");

    // -- nodes (the BEAM sees our test client as a visible peer because we
    //    connect with DFLAG_PUBLISHED; assert the call succeeds and any
    //    returned entries decode as well-formed NodeName values rather
    //    than asserting cardinality, which is environment-dependent).
    let nodes = live.nodes().expect("nodes");
    eprintln!("nodes: {nodes:?}");

    // -- nodes_filtered(This) -> contains this node --
    let this_nodes = live
        .nodes_filtered(NodeFilter::This)
        .expect("nodes_filtered(This)");
    eprintln!("nodes_filtered(This): {:?}", this_nodes);
    let fixture_name = fixture.peer_node_name();
    assert!(
        this_nodes.contains(&fixture_name),
        "nodes_filtered(This) should contain the fixture node {fixture_name:?}"
    );

    // -- nodes_with_info(This, {connection_id, node_type}) -- exercises
    //    the map-encoded InfoOpts path; a proplist-encoded InfoOpts would
    //    surface as badarg from the BIF, so this catches BLOCKER-1
    //    regressions in CI (in addition to the encoding unit test).
    let infos = live
        .nodes_with_info(
            NodeFilter::This,
            NodesInfoOptions {
                connection_id: true,
                node_type: true,
            },
        )
        .expect("nodes_with_info(This, full opts)");
    eprintln!("nodes_with_info(This): {infos:?}");
    assert!(!infos.is_empty(), "This filter should return self");
    let self_info = &infos[0];
    assert!(
        self_info.connection_id.is_some(),
        "connection_id requested -> Some"
    );
    assert!(self_info.node_type.is_some(), "node_type requested -> Some");

    // -- system_flag(BacktraceDepth(8)) -> previous unsigned int --
    //
    // We avoid `SchedulerWallTime` here because the BIF traps through the
    // `kernel_refc` gen_server (see `bif.c:5164` and
    // `kernel_refc:scheduler_wall_time/1` in OTP), whose reply shape
    // diverges from the documented `boolean()` return spec. Reporting that
    // upstream is `Open question 4` in the scope doc; the
    // unsigned-integer flags fire directly and exercise the round-trip
    // happy path the same way.
    let prev = live
        .system_flag(SystemFlag::BacktraceDepth(8))
        .expect("system_flag(BacktraceDepth(8))");
    eprintln!("system_flag previous: {prev:?}");
    assert!(
        matches!(prev, SystemFlagPrevious::UnsignedInteger(_)),
        "expected UnsignedInteger previous value for BacktraceDepth, got {prev:?}"
    );

    // -- statistics(RunQueue) --
    let run_queue = live
        .statistics(StatisticsKey::RunQueue)
        .expect("statistics(RunQueue)");
    eprintln!("statistics(RunQueue): {run_queue:?}");
    assert!(
        matches!(run_queue, StatisticsValue::Integer(_)),
        "expected Integer for RunQueue statistics, got {run_queue:?}"
    );

    live.close();
}

/// `system_info_many` returns a value for each requested key.
///
/// Uses two keys whose values are always present on a live OTP node.
#[test]
fn system_info_many_returns_each_requested_key() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfotest_many")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let keys = &[
        SystemInfoKey::SchedulersOnline,
        SystemInfoKey::CompatRel,
        SystemInfoKey::OsType,
        SystemInfoKey::OsVersion,
        SystemInfoKey::Endian,
        SystemInfoKey::BreakIgnored,
        SystemInfoKey::ProcessCount,
        SystemInfoKey::EtsReallocMoves,
        SystemInfoKey::EtsAlwaysCompress,
        SystemInfoKey::Snifs,
        SystemInfoKey::SequentialTracer,
    ];
    let info = live.system_info_many(keys).expect("system_info_many");

    assert!(
        info.schedulers_online.is_some(),
        "SchedulersOnline should be populated"
    );
    assert!(
        info.process_count.is_some(),
        "ProcessCount should be populated"
    );
    assert!(
        info.compat_rel.is_some_and(|release| release > 0),
        "CompatRel should be populated"
    );
    assert!(
        info.os_type
            .as_ref()
            .is_some_and(|os_type| matches!(os_type.family, OsFamily::Unix | OsFamily::Win32)),
        "OsType should be populated"
    );
    assert!(info.os_version.is_some(), "OsVersion should be populated");
    assert!(
        matches!(info.endianness, Some(Endianness::Big | Endianness::Little)),
        "Endian should be populated"
    );
    assert!(
        info.break_ignored.is_some(),
        "BreakIgnored should be populated"
    );
    assert!(
        info.ets_realloc_moves.is_some(),
        "EtsReallocMoves should be populated"
    );
    assert!(
        info.ets_always_compress.is_some(),
        "EtsAlwaysCompress should be populated"
    );
    assert!(info.snifs.is_some(), "Snifs should be populated");
    assert!(
        info.sequential_tracer.is_some(),
        "SequentialTracer should be populated"
    );

    live.close();
}

#[test]
fn heap_trace_and_time_flags_round_trip_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfoflags")) {
        Some(f) => f,
        None => return,
    };
    let mut live = connect_to_fixture(&fixture);

    let previous_min_heap = live
        .system_flag(SystemFlag::MinHeapSize(233))
        .expect("set min_heap_size");
    let previous_min_bin = live
        .system_flag(SystemFlag::MinBinVHeapSize(46422))
        .expect("set min_bin_vheap_size");
    let previous_max = live
        .system_flag(SystemFlag::MaxHeapSize(MaxHeapSize::Size(0)))
        .expect("set max_heap_size");
    let previous_trace = live
        .system_flag(SystemFlag::TraceControlWord(17))
        .expect("set trace_control_word");
    let previous_time = live
        .system_flag(SystemFlag::TimeOffsetFinalize)
        .expect("finalize time_offset");

    let previous_min_heap_value = match previous_min_heap {
        SystemFlagPrevious::UnsignedInteger(value) => {
            u32::try_from(value).expect("previous min_heap_size fits u32")
        }
        other => panic!("expected previous min_heap_size integer, got {other:?}"),
    };
    let previous_min_bin_value = match previous_min_bin {
        SystemFlagPrevious::UnsignedInteger(value) => {
            u32::try_from(value).expect("previous min_bin_vheap_size fits u32")
        }
        other => panic!("expected previous min_bin_vheap_size integer, got {other:?}"),
    };
    let previous_trace_value = match previous_trace {
        SystemFlagPrevious::UnsignedInteger(value) => {
            u32::try_from(value).expect("previous trace_control_word fits u32")
        }
        other => panic!("expected previous trace_control_word integer, got {other:?}"),
    };
    let previous_max_settings = match previous_max {
        SystemFlagPrevious::MaxHeapSize(settings) => settings,
        other => panic!("expected previous max_heap_size map, got {other:?}"),
    };

    live.system_flag(SystemFlag::MinHeapSize(previous_min_heap_value))
        .expect("restore min_heap_size");
    live.system_flag(SystemFlag::MinBinVHeapSize(previous_min_bin_value))
        .expect("restore min_bin_vheap_size");
    live.system_flag(SystemFlag::MaxHeapSize(MaxHeapSize::Options(
        MaxHeapSizeOptions {
            size: u32::try_from(previous_max_settings.size)
                .expect("previous max_heap_size fits u32"),
            kill: Some(previous_max_settings.kill),
            error_logger: Some(previous_max_settings.error_logger),
            include_shared_binaries: Some(previous_max_settings.include_shared_binaries),
        },
    )))
    .expect("restore max_heap_size");
    live.system_flag(SystemFlag::TraceControlWord(previous_trace_value))
        .expect("restore trace_control_word");

    assert!(matches!(
        previous_time,
        SystemFlagPrevious::TimeOffset(
            TimeOffset::Preliminary | TimeOffset::Final | TimeOffset::Volatile
        )
    ));
    live.close();
}

/// `nodes_with_info_iter` visits at least the fixture node itself when
/// filtering with `NodeFilter::This`.
#[test]
fn nodes_with_info_iter_visits_at_least_self() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfotest_iter")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let opts = NodesInfoOptions {
        connection_id: false,
        node_type: true,
    };
    let items: Vec<_> = live.nodes_with_info_iter(NodeFilter::This, opts).collect();

    eprintln!("nodes_with_info_iter(This): {items:?}");
    assert!(
        !items.is_empty(),
        "nodes_with_info_iter(This) must yield at least the self node"
    );
    for item in &items {
        assert!(
            item.is_ok(),
            "each item should decode cleanly, got {item:?}"
        );
    }

    live.close();
}

/// `memory_one(Total)` returns a non-zero byte count.
#[test]
fn memory_one_returns_subset() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("systeminfotest_mem1")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let total = live
        .memory_one(MemoryType::Total)
        .expect("memory_one(Total)");
    eprintln!("memory_one(Total): {total}");
    assert!(
        total > 0,
        "memory_one(Total) should return a non-zero byte count"
    );

    live.close();
}
