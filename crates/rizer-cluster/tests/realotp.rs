//! Real-OTP integration tests for `rizer-cluster`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-cluster --test realotp --features blocking -- --ignored
//!
//! Requires the `blocking` feature to be enabled (it gates the
//! `impl Adapter for DistConnection` used here).
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per ADR 0008's adapter-crate carve-out: adapters do not commit oracle
//! files. The live-differential surface is this test.

// This test file only compiles when the `blocking` feature is enabled.
// Without it, `DistConnection: Adapter` is not implemented and the
// Session ergonomics layer cannot be driven.
#![cfg(feature = "blocking")]

use std::time::Duration;

use rizer_cluster::{
    Session,
    app::SupervisorRef,
    ets::{EtsInfoKeys, EtsTableRef},
    process::ProcessInfoKeys,
    system::{StatisticsKey, SystemInfoKey},
};
use rizer_erldist_blocking::connect;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
}

/// Walk every v0.1 cluster verb against a real OTP node.
///
/// Asserts structural shape of each result (non-empty lists, expected atoms
/// in known-present results, expected counts). Does not assert specific
/// runtime values that would vary between OTP versions or machines.
#[test]
#[ignore]
fn cluster_verbs_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clustertest")) {
        Some(f) => f,
        None => return,
    };

    let local = fixture.local_identity("rizer");
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = match connect(&local, &peer, fixture.cookie(), &opts) {
        Ok(c) => c,
        Err(e) => panic!("connect failed: {e}"),
    };

    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller).expect("Rpc::new");
    let timeout = Duration::from_secs(5);
    let mut session = Session::new(&mut rpc, &mut conn);

    // -----------------------------------------------------------------------
    // process::list -- the OTP node always has processes.
    // -----------------------------------------------------------------------
    let pids = session.process_list(timeout).expect("process_list");
    assert!(!pids.is_empty(), "process list should be non-empty");
    let self_pid = pids[0].clone();

    // -----------------------------------------------------------------------
    // process::info -- structural shape on first pid.
    // -----------------------------------------------------------------------
    let info = session
        .process_info(self_pid.clone(), ProcessInfoKeys::default_set(), timeout)
        .expect("process_info");
    // The process should be alive (the BIF returns `Some(info)` for live
    // processes; `None` only when the pid has exited).
    assert!(info.is_some(), "first pid should be alive");

    // -----------------------------------------------------------------------
    // process::registered -- `init` and `kernel_sup` are always registered.
    // -----------------------------------------------------------------------
    let reg = session.registered(timeout).expect("registered");
    let names: Vec<&str> = reg.iter().map(|e| e.name.as_str()).collect();
    assert!(
        names.contains(&"init"),
        "expected `init` in registered names, got: {names:?}"
    );
    assert!(
        names.contains(&"kernel_sup"),
        "expected `kernel_sup` in registered names, got: {names:?}"
    );

    // -----------------------------------------------------------------------
    // process::whereis -- `init` is always registered.
    // -----------------------------------------------------------------------
    let init_pid = session
        .whereis(atom("init"), timeout)
        .expect("whereis init");
    assert!(init_pid.is_some(), "init should be a registered process");

    // -----------------------------------------------------------------------
    // process::is_alive -- the first pid should be alive.
    // -----------------------------------------------------------------------
    let alive = session
        .is_alive(self_pid.clone(), timeout)
        .expect("is_alive");
    assert!(alive, "first process should be alive");

    // -----------------------------------------------------------------------
    // app::which_applications -- `kernel` and `stdlib` are always running.
    // -----------------------------------------------------------------------
    let apps = session
        .which_applications(timeout)
        .expect("which_applications");
    let app_names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    assert!(
        app_names.contains(&"kernel"),
        "expected `kernel` in which_applications, got: {app_names:?}"
    );
    assert!(
        app_names.contains(&"stdlib"),
        "expected `stdlib` in which_applications, got: {app_names:?}"
    );

    // -----------------------------------------------------------------------
    // app::loaded_applications -- `kernel` is always loaded.
    // -----------------------------------------------------------------------
    let loaded = session
        .loaded_applications(timeout)
        .expect("loaded_applications");
    let loaded_names: Vec<&str> = loaded.iter().map(|a| a.name.as_str()).collect();
    assert!(
        loaded_names.contains(&"kernel"),
        "expected `kernel` in loaded_applications, got: {loaded_names:?}"
    );

    // -----------------------------------------------------------------------
    // ets::all -- an OTP node always has ETS tables.
    // -----------------------------------------------------------------------
    let tables = session.ets_all(timeout).expect("ets:all");
    assert!(
        !tables.is_empty(),
        "ets:all should return at least one table"
    );

    // -----------------------------------------------------------------------
    // ets::info -- use the first table.
    // -----------------------------------------------------------------------
    let first_table: EtsTableRef = tables[0].clone().into();
    let ets_info = session
        .ets_info(first_table, EtsInfoKeys::all(), timeout)
        .expect("ets:info");
    // At minimum memory should be available.
    assert!(ets_info.memory.is_some(), "ets:info should return memory");

    // -----------------------------------------------------------------------
    // system::system_info -- otp_release should be non-empty.
    // -----------------------------------------------------------------------
    let otp_release_val = session
        .system_info_one(SystemInfoKey::OtpRelease, timeout)
        .expect("system_info otp_release");
    if let rizer_cluster::system::SystemInfoValue::String(ref s) = otp_release_val {
        assert!(!s.is_empty(), "otp_release should be non-empty");
    } else {
        panic!("otp_release should be a string, got: {otp_release_val:?}");
    }

    // -----------------------------------------------------------------------
    // system::memory -- total should be non-zero.
    // -----------------------------------------------------------------------
    let mem = session.memory(timeout).expect("memory");
    assert!(
        mem.total.is_some_and(|t| t > 0),
        "memory total should be non-zero, got: {:?}",
        mem.total
    );

    // -----------------------------------------------------------------------
    // system::statistics -- run_queue should be a non-negative integer.
    // -----------------------------------------------------------------------
    let run_queue = session
        .statistics(StatisticsKey::RunQueue, timeout)
        .expect("statistics");
    assert!(
        matches!(
            run_queue,
            rizer_cluster::system::StatisticsValue::Integer(_)
        ),
        "run_queue should be an integer, got: {run_queue:?}"
    );

    // -----------------------------------------------------------------------
    // system::schedulers_online -- at least 1.
    // -----------------------------------------------------------------------
    let sched = session
        .schedulers_online(timeout)
        .expect("schedulers_online");
    assert!(sched >= 1, "schedulers_online should be >= 1, got: {sched}");

    // -----------------------------------------------------------------------
    // system::nodes -- returns a list (may be empty or contain the rizer
    // test node if it connected). We only assert the call succeeds.
    // -----------------------------------------------------------------------
    let _peers = session.nodes(timeout).expect("nodes");

    // -----------------------------------------------------------------------
    // app::supervision_tree -- kernel_sup should have at least one child.
    // -----------------------------------------------------------------------
    let tree = session
        .supervision_tree(SupervisorRef::Name(atom("kernel_sup")), timeout)
        .expect("supervision_tree kernel_sup");
    assert!(
        !tree.children.is_empty(),
        "kernel_sup should have at least one child"
    );
}
