//! Real-OTP integration tests for `erly-system-info`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-system-info --test realotp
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
    NodeFilter, NodesInfoOptions, StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious,
    SystemInfoClient, SystemInfoClientError, SystemInfoKey, SystemInfoValue,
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
