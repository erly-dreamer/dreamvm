use std::cell::RefCell;
use std::time::Duration;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_etf::Term;
use erly_inspect::cluster::blocking::{
    ClusterClient, ClusterClientError, EtsFixation, EtsInfoKeys, EtsTableId, NetTicktime,
    NodeFilter, ProcessInfoKeys, SessionError, StartedKind, StatisticsKey, StatisticsValue,
    SupervisorRef, SystemFlag, SystemFlagPrevious, SystemInfoKey, SystemInfoValue,
};
use erly_symbols::{Atom, NodeName};

/// Establish a warmed [`ClusterClient`] against `fixture` using `probe` as the
/// readiness sentinel.
///
/// Absorbs the fresh-connection race: under load, BEAM's `net_kernel`
/// accepts handshakes a beat before the dist control plane is fully
/// stable, so the first [`ClusterClient::probe`] can fail with a
/// transient `NodeDown` / timeout error instead of the peer's name.
/// `connect_live_with_retry` retries the whole `connect + probe` sequence
/// until the sentinel reports `Ready`.
fn connect_to_fixture(fixture: &OtpFixture, local_short: &str) -> ClusterClient {
    // The retry helper treats a `None` connect as "try again", so the last
    // connection failure is captured here for the exhaustion diagnostic.
    let last_connect_error: RefCell<Option<String>> = RefCell::new(None);
    let client = fixture.connect_live_with_retry(
        local_short,
        Duration::from_secs(15),
        |local, peer, cookie, opts| match ClusterClient::connect(local, peer, cookie, opts) {
            Ok(live) => Some(live),
            Err(e) => {
                *last_connect_error.borrow_mut() = Some(e.to_string());
                None
            }
        },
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
    );
    client.unwrap_or_else(|| {
        panic!(
            "warmed ClusterClient within 15s (last connect error: {:?})",
            last_connect_error.borrow()
        )
    })
}

/// Walk the core cluster verbs against a real OTP node through the blocking
/// client.
///
/// The companion-dependent `ets_first_keys` paths are covered separately:
/// the companion-free negative path by
/// `ets_first_keys_returns_companion_required_without_anchor` in this file,
/// and the companion-loaded positive path by
/// `cluster::ets_first_keys_against_real_otp_with_companion` in the sibling
/// `cluster` realotp module.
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
    // `init` anchors the lifetime-dependent assertions below: an
    // arbitrary pid from a process listing may exit between listing and
    // the follow-up query, while `init` lives for the node's lifetime.
    let init_target = live.whereis(Atom::known("init")).expect("whereis init");
    let Some(erly_inspect::cluster::process::WhereisTarget::Pid(init_pid)) = init_target else {
        panic!("init should resolve to a process pid");
    };

    eprintln!("--- process_list ---");
    let pids = live.process_list().expect("process_list");
    assert!(!pids.is_empty(), "process_list should be non-empty");
    assert!(
        pids.contains(&init_pid),
        "the enumerated process list should contain init"
    );

    eprintln!("--- process_info ---");
    let info = live
        .process_info(init_pid.clone(), ProcessInfoKeys::default_set())
        .expect("process_info");
    let info = info.expect("init should be alive");
    // The default key set requests `registered_name`, and `init` must be
    // reported under its own name: a pid substituted from another
    // registered process would fail this check.
    assert_eq!(
        info.registered_name.as_ref(),
        Some(&Atom::known("init")),
        "process_info must report the queried process's registered_name, got: {:?}",
        info.registered_name
    );

    eprintln!("--- is_alive ---");
    let alive = live.is_alive(init_pid.clone()).expect("is_alive");
    assert!(alive, "init should be alive");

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
    // `ac_tab` is kernel's application-controller table: its owner lives
    // for the node's lifetime. An arbitrary enumerated table may be owned
    // by a short-lived process and vanish between the two calls.
    let ac_tab = EtsTableId::Name(Atom::known("ac_tab"));
    assert!(
        tables.contains(&ac_tab),
        "ets:all should include the node-lifetime ac_tab table, got: {tables:?}"
    );
    let ets_info = live
        .ets_info(ac_tab.clone(), EtsInfoKeys::all())
        .expect("ets_info")
        .expect("ac_tab must still exist");
    assert!(ets_info.memory.is_some(), "ets:info should return memory");

    eprintln!("--- ets_fixed ---");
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
    assert!(
        sys_info.version.as_ref().is_some_and(|v| !v.is_empty()),
        "system_info version should be populated, got: {sys_info:?}"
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
    // 9 is distinct from the fresh-node default of 8, so the restore
    // assertion below can only pass if the first call actually took effect.
    let previous_backtrace = live
        .system_flag(SystemFlag::BacktraceDepth(9))
        .expect("system_flag backtrace_depth");
    match previous_backtrace {
        SystemFlagPrevious::UnsignedInteger(previous) => {
            let previous = u32::try_from(previous)
                .expect("current OTP backtrace_depth previous value fits u32");
            let restored = live
                .system_flag(SystemFlag::BacktraceDepth(previous))
                .expect("restore system_flag backtrace_depth");
            // The restore call must report the value the first call put in
            // effect, closing the write/read loop.
            assert_eq!(
                restored,
                SystemFlagPrevious::UnsignedInteger(9),
                "restoring backtrace_depth should report the prior call's setting, \
                 got: {restored:?}"
            );
        }
        other => panic!("backtrace_depth previous value should be integer, got: {other:?}"),
    }

    eprintln!("--- nodes ---");
    let _peers = live.nodes().expect("nodes");

    eprintln!("--- nodes_connected ---");
    let connected = live.nodes_connected().expect("nodes_connected");
    // Membership beyond snapshot consistency: the dist client connects as
    // a hidden node, so the peer's connected set must still include it.
    let local = NodeName::parse("clivclient@127.0.0.1").expect("local node name");
    assert!(
        connected.contains(&local),
        "the peer must report the established dist connection, got: {connected:?}"
    );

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
    // The fixture boots with `-sname`, so dist must report the static
    // start (which also excludes `No`).
    assert_eq!(
        state.started,
        StartedKind::Static,
        "fixture started with -sname -> Static, got: {:?}",
        state.started
    );

    eprintln!("--- peer_node_name ---");
    let node_name_result = live.peer_node_name().expect("peer_node_name");
    let node_name_atom = match node_name_result {
        erly_inspect::net_kernel::NodenameOutcome::Named(a) => a,
        erly_inspect::net_kernel::NodenameOutcome::Ignored => {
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
    } else if let NetTicktime::ChangingTo(n) = ticktime {
        // An in-flight transition carries the target value, which must be
        // a usable tick time too.
        assert!(
            n > 0,
            "in-flight tick-time target should be positive; got {n}"
        );
        eprintln!("net tick time: changing to {n}s");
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
/// `cluster::ets_first_keys_against_real_otp_with_companion` in the sibling
/// `cluster` realotp module, which owns the `code:load_binary/3` machinery
/// for loading the companion BEAM into a raw session.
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
                SessionError::Cluster(
                    erly_inspect::cluster::blocking::ClusterError::CompanionRequired { .. },
                ),
            ..
        }) => {
            eprintln!("ets_first_keys correctly returned CompanionRequired without companion");
        }
        other => panic!("expected CompanionRequired error, got: {other:?}"),
    }

    live.close();
}
