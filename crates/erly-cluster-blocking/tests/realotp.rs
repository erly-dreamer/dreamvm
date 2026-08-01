//! Real-OTP integration tests for `erly-cluster-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-cluster-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully (live-by-default per `docs/stewardship/test-discipline.md`).
//!
//! Per the scope doc DoD:
//! - Spins up `epmd` + an OTP node via `OtpFixture`.
//! - Uses `OtpFixture::connect_live_with_retry` with `ClusterClient::probe`
//!   as the readiness sentinel.
//! - Exercises every v0.1 verb against the live peer, asserting a sane
//!   structural shape per call.

use std::time::Duration;

use erly_cluster_blocking::{
    ClusterClient, ClusterClientError, EtsFixation, EtsInfoKeys, EtsTableId, NetTicktime,
    NodeFilter, ProcessInfoKeys, SessionError, StartedKind, StatisticsKey, StatisticsValue,
    SupervisorRef, SystemFlag, SystemFlagPrevious, SystemInfoKey, SystemInfoValue,
};
use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_symbols::Atom;

/// Establish a warmed [`ClusterClient`] against `fixture` using `probe` as the
/// readiness sentinel.
///
/// Absorbs the fresh-connection `NodeDown` race: under load, BEAM's
/// `net_kernel` accepts handshakes a beat before the dist control plane is
/// fully stable; the first RPC can see `Status::Unknown`.
/// `connect_live_with_retry` retries the whole `connect + probe` sequence
/// until probe returns `Ready`.
fn connect_to_fixture(fixture: &OtpFixture, local_short: &str) -> ClusterClient {
    fixture
        .connect_live_with_retry(
            local_short,
            Duration::from_secs(15),
            |local, peer, cookie, opts| ClusterClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.probe() {
                Ok(_) => SentinelStep::Ready,
                Err(ClusterClientError::NodeDown { .. })
                | Err(ClusterClientError::RpcTimeout { .. })
                | Err(ClusterClientError::Cluster {
                    source: SessionError::NodeDown { .. } | SessionError::Timeout,
                    ..
                }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
            },
        )
        .expect("warmed ClusterClient within 15s")
}

/// Walk every v0.1 cluster verb against a real OTP node.
///
/// Asserts structural shape of each result. Does not assert specific runtime
/// values that vary between OTP versions or machines.
#[test]
fn cluster_live_verbs_against_real_otp() {
    let spec = OtpNodeSpec::new("clivtest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // Wait out the application_controller boot race before exercising
    // application BIFs (which_applications, supervision_tree).
    assert!(
        fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(5)),
        "kernel and stdlib did not register as running within 5s"
    );

    let mut live = connect_to_fixture(&fixture, "clivclient");

    eprintln!("--- probe ---");
    let node_atom = live.probe().expect("probe");
    let peer_name = fixture.peer_node_name();
    assert_eq!(
        node_atom.as_str(),
        peer_name.as_str(),
        "probe() should return the peer node name"
    );

    eprintln!("--- process_list ---");
    let pids = live.process_list().expect("process_list");
    assert!(!pids.is_empty(), "process_list should be non-empty");
    let self_pid = pids[0].clone();

    eprintln!("--- process_info ---");
    let info = live
        .process_info(self_pid.clone(), ProcessInfoKeys::default_set())
        .expect("process_info");
    assert!(info.is_some(), "first pid should be alive");

    eprintln!("--- registered ---");
    let reg = live.registered().expect("registered");
    let names: Vec<&str> = reg.iter().map(|e| e.name.as_str()).collect();
    assert!(
        names.contains(&"init"),
        "expected `init` in registered names, got: {names:?}"
    );
    assert!(
        names.contains(&"kernel_sup"),
        "expected `kernel_sup` in registered names, got: {names:?}"
    );

    eprintln!("--- whereis ---");
    let init_target = live.whereis(Atom::known("init")).expect("whereis init");
    assert!(init_target.is_some(), "init should be a registered process");

    eprintln!("--- is_alive ---");
    let alive = live.is_alive(self_pid.clone()).expect("is_alive");
    assert!(alive, "first process should be alive");

    eprintln!("--- which_applications ---");
    let apps = live.which_applications().expect("which_applications");
    let app_names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    assert!(
        app_names.contains(&"kernel"),
        "expected `kernel` in which_applications, got: {app_names:?}"
    );

    eprintln!("--- loaded_applications ---");
    let loaded = live.loaded_applications().expect("loaded_applications");
    let loaded_names: Vec<&str> = loaded.iter().map(|a| a.name.as_str()).collect();
    assert!(
        loaded_names.contains(&"kernel"),
        "expected `kernel` in loaded_applications, got: {loaded_names:?}"
    );

    eprintln!("--- supervision_tree ---");
    let tree = live
        .supervision_tree(SupervisorRef::Name(Atom::known("kernel_sup")))
        .expect("supervision_tree kernel_sup");
    assert!(
        !tree.children.is_empty(),
        "kernel_sup should have at least one child"
    );

    eprintln!("--- application_master ---");
    let master = live
        .application_master(Atom::known("kernel"))
        .expect("application_master kernel")
        .expect("kernel should have an application master");

    eprintln!("--- application_master_child ---");
    let master_child = live
        .application_master_child(master)
        .expect("application_master_child kernel master");
    assert!(
        master_child.is_some(),
        "kernel application master should have a child"
    );

    eprintln!("--- count_children ---");
    let child_counts = live
        .count_children(SupervisorRef::Name(Atom::known("kernel_sup")))
        .expect("count_children kernel_sup");
    assert!(
        child_counts.specs > 0,
        "kernel_sup should have child specs, got: {child_counts:?}"
    );

    eprintln!("--- ets_all ---");
    let tables = live.ets_all().expect("ets_all");
    assert!(
        !tables.is_empty(),
        "ets:all should return at least one table"
    );

    eprintln!("--- ets_info ---");
    let first_table = tables[0].clone();
    let ets_info = live
        .ets_info(first_table.clone(), EtsInfoKeys::all())
        .expect("ets_info")
        .expect("table returned by ets_all must still exist");
    assert!(ets_info.memory.is_some(), "ets:info should return memory");

    eprintln!("--- ets_fixed ---");
    let ac_tab = EtsTableId::Name(Atom::known("ac_tab"));
    let fixed = live.ets_fixed(ac_tab.clone()).expect("ets_fixed");
    assert_eq!(fixed, Some(false), "ac_tab should not be fixed");

    eprintln!("--- ets_fixation ---");
    let fixation = live.ets_fixation(ac_tab.clone()).expect("ets_fixation");
    assert_eq!(
        fixation,
        Some(EtsFixation::NotFixed),
        "ac_tab fixation should be NotFixed"
    );

    eprintln!("--- system_info_one ---");
    let otp_release_val = live
        .system_info_one(SystemInfoKey::OtpRelease)
        .expect("system_info otp_release");
    if let SystemInfoValue::String(ref s) = otp_release_val {
        assert!(!s.is_empty(), "otp_release should be non-empty");
        eprintln!("OTP release: {s}");
    } else {
        panic!("otp_release should be a string, got: {otp_release_val:?}");
    }

    eprintln!("--- system_info ---");
    let sys_info = live
        .system_info(&[SystemInfoKey::OtpRelease, SystemInfoKey::Version])
        .expect("system_info multi-key");
    assert!(
        sys_info.otp_release.is_some(),
        "system_info otp_release should be set"
    );

    eprintln!("--- memory ---");
    let mem = live.memory().expect("memory");
    assert!(
        mem.total.is_some_and(|t| t > 0),
        "memory total should be non-zero, got: {:?}",
        mem.total
    );

    eprintln!("--- statistics ---");
    let run_queue = live
        .statistics(StatisticsKey::RunQueue)
        .expect("statistics run_queue");
    assert!(
        matches!(run_queue, StatisticsValue::Integer(_)),
        "run_queue should be Integer, got: {run_queue:?}"
    );

    eprintln!("--- schedulers_online ---");
    let sched = live.schedulers_online().expect("schedulers_online");
    assert!(sched >= 1, "schedulers_online should be >= 1, got: {sched}");

    eprintln!("--- system_flag ---");
    let previous_backtrace = live
        .system_flag(SystemFlag::BacktraceDepth(8))
        .expect("system_flag backtrace_depth");
    match previous_backtrace {
        SystemFlagPrevious::UnsignedInteger(previous) => {
            let previous = u32::try_from(previous)
                .expect("current OTP backtrace_depth previous value fits u32");
            let _ = live
                .system_flag(SystemFlag::BacktraceDepth(previous))
                .expect("restore system_flag backtrace_depth");
        }
        other => panic!("backtrace_depth previous value should be integer, got: {other:?}"),
    }

    eprintln!("--- nodes ---");
    let _peers = live.nodes().expect("nodes");

    eprintln!("--- nodes_connected ---");
    let connected = live.nodes_connected().expect("nodes_connected");

    eprintln!("--- nodes_filtered ---");
    let filtered = live
        .nodes_filtered(NodeFilter::Connected)
        .expect("nodes_filtered connected");
    assert_eq!(
        filtered, connected,
        "nodes_filtered(connected) should match nodes_connected"
    );

    eprintln!("--- net_kernel_state ---");
    let state = live.net_kernel_state().expect("net_kernel_state");
    assert_ne!(
        state.started,
        StartedKind::No,
        "dist should be started for our fixture node"
    );
    assert_eq!(
        state.started,
        StartedKind::Static,
        "fixture started with -sname -> Static, got: {:?}",
        state.started
    );

    eprintln!("--- peer_node_name ---");
    let node_name_result = live.peer_node_name().expect("peer_node_name");
    let node_name_atom = match node_name_result {
        erly_net_kernel::NodenameOutcome::Named(a) => a,
        erly_net_kernel::NodenameOutcome::Ignored => {
            panic!("peer_node_name returned Ignored for a running fixture node")
        }
    };
    assert!(
        node_name_atom.as_str().contains('@'),
        "node name should contain '@', got: {}",
        node_name_atom.as_str()
    );
    assert_eq!(
        node_name_atom.as_str(),
        peer_name.as_str(),
        "peer_node_name should match the fixture peer"
    );

    eprintln!("--- net_ticktime ---");
    let ticktime = live.net_ticktime().expect("net_ticktime");
    assert!(
        matches!(
            ticktime,
            NetTicktime::Seconds(_) | NetTicktime::ChangingTo(_)
        ),
        "ticktime should be Seconds or ChangingTo, got: {ticktime:?}"
    );
    if let NetTicktime::Seconds(n) = ticktime {
        assert!(n > 0, "net tick time should be positive; got {n}");
        eprintln!("net tick time: {n}s");
    }

    eprintln!("--- globally_registered_names ---");
    let _names = live
        .globally_registered_names()
        .expect("globally_registered_names");

    eprintln!("--- whereis_globally ---");
    let _pid = live
        .whereis_globally(Term::Atom(Atom::known("init")))
        .expect("whereis_globally init");

    live.close();
}

/// Test `ets_first_keys` without the companion loaded.
///
/// Without `erly_companion` on the peer, `Session::probe_companion` returns
/// `Err(SessionError::Cluster(CompanionRequired { .. }))`, which maps to
/// `ClusterClientError::Cluster { source: SessionError::Cluster(
/// CompanionRequired { .. }), .. }`.
///
/// The companion-loaded path (happy path) is covered by
/// `erly-cluster::tests::realotp::ets_first_keys_against_real_otp_with_companion`,
/// which owns the `code:load_binary/3` machinery for loading the companion
/// BEAM into a raw session.
#[test]
fn ets_first_keys_returns_companion_required_without_anchor() {
    let spec = OtpNodeSpec::new("clivcompanion");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture, "clivcmpanion");

    let table = EtsTableId::Name(Atom::known("ac_tab"));
    let result = live.ets_first_keys(table, 5);

    // Without `erly_companion` loaded, probe_companion returns
    // Err(SessionError::Cluster(CompanionRequired { .. })).
    match result {
        Err(ClusterClientError::Cluster {
            source:
                SessionError::Cluster(erly_cluster_blocking::ClusterError::CompanionRequired { .. }),
            ..
        }) => {
            eprintln!("ets_first_keys correctly returned CompanionRequired without companion");
        }
        other => panic!("expected CompanionRequired error, got: {other:?}"),
    }

    live.close();
}
