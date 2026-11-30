//! Healed-partition distributed application failover and explicit takeover (Row 101/99).
//!
//! # What this proves (when green)
//!
//! In OTP's `dist_ac` (`handle_info/2` in `lib/kernel/src/dist_ac.erl`), the
//! `{nodeup, Node}` messages delivered by `net_kernel:monitor_nodes/1` have no
//! clause of their own and fall through to the generic `handle_info(_, S)`
//! no-op, so a failover'd distributed application is not moved back to the
//! higher-priority primary. This is read from the source, not from a stored
//! oracle; the expectations below are literal. A healed partition leaves the application running on
//! both nodes until a node restarts or explicit takeover is invoked.
//!
//! Lifecycle under test:
//!   * **step 1 -- placement:** n1 (primary) and n2 (standby) boot isolated.
//!     `r5_dist_app` settles to `running` on n1 and `loaded` on n2.
//!   * **step 2 -- partition & failover:** link between n1 and n2 is severed via
//!     `erlang:disconnect_node/1`. Both report disconnected. n2 receives `{nodedown, n1}`,
//!     re-elects itself, and fails over -> `r5_dist_app` becomes `running` on n2
//!     while n1 keeps running its own copy during the partition.
//!   * **step 3 -- healed partition parity:** n1 and n2 reconnect via
//!     `net_kernel:connect_node/1`. Both nodes receive `{nodeup, _}`.
//!     `dreamvm_dist_ac` ignores `{nodeup, _}` like OTP's generic fallthrough clause, so
//!     `r5_dist_app` REMAINS `running` on both nodes (no automatic hand-back).
//!     An explicit takeover call on a node already running the application
//!     locally returns `{error, {already_running_locally, r5_dist_app}}` (the
//!     `takeover_application` clause of OTP's `dist_ac`). Those calls are
//!     synchronous requests to each node's `dist_ac`, so they also mark the point
//!     where its earlier `{nodeup, _}` has been handled.
//!   * **step 4 -- recovery via primary restart:** n1 restarts, executing
//!     `sync_dacs` and `do_start_application_req` takeover against n2 per OTP
//!     `dist_ac.erl:831-837`. n1 starts the app as primary and broadcasts
//!     `dist_ac_app_started`, causing n2 to stop its local copy -> `running` on
//!     n1, `loaded` on n2.

mod harness;

use std::time::Duration;

use harness::cluster_lab::{self, ClusterLab, NodeSpec};
use harness::dist_app_sys_config;

#[test]
fn dist_failover_healed_partition_no_auto_handback_until_explicit_takeover() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let app_ebin_root =
        harness::build_dist_app_ebin(dir.path(), "healed-partition dist_app failover fixture");
    let probe_src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dist_failover/dist_ac_probe.erl");
    let Some(probe_ebin) = cluster_lab::compile_fixture(&probe_src, &dir.path().join("probe-ebin"))
    else {
        return;
    };

    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";
    let timeout_ms = 20_000;

    // Boot n2 (standby, with embedded EPMD) and n1 (primary).
    // Both are isolated (no seed_nodes auto-mesh loop in the CLI daemon, so the simulated
    // link disconnect is not immediately reconnected by the Rust background dialer).
    let specs = [
        NodeSpec::dream(n2)
            .start_apps(["r5_dist_app"])
            .extra_ebins([app_ebin_root.clone(), probe_ebin.clone()])
            .sys_config(dist_app_sys_config(n1, n2, n1, timeout_ms))
            .with_embedded_epmd()
            .isolated(),
        NodeSpec::dream(n1)
            .start_apps(["r5_dist_app"])
            .extra_ebins([app_ebin_root, probe_ebin])
            .sys_config(dist_app_sys_config(n1, n2, n2, timeout_ms))
            .isolated()
            .after(Duration::from_millis(750)),
    ];

    let Some(mut lab) = ClusterLab::boot(&specs) else {
        // boot() already printed the skip reason (no mise OTP / no binary).
        return;
    };

    // --- step 1: placement baseline ----------------------------------------
    let s1 = lab.await_app_status("r5_dist_app", n1, "running", Duration::from_secs(20));
    let s2 = lab.await_app_status("r5_dist_app", n2, "loaded", Duration::from_secs(20));

    if s1.is_none() && s2.is_none() {
        panic!("dist_failover_takeover: neither daemon answered app-status RPC");
    }

    assert_eq!(
        s1.as_deref(),
        Some("running"),
        "step 1: r5_dist_app must be RUNNING on n1 (primary). Got {s1:?}"
    );
    assert_eq!(
        s2.as_deref(),
        Some("loaded"),
        "step 1: r5_dist_app must be LOADED on n2 (standby). Got {s2:?}"
    );

    // Ensure mesh is witnessed before severing
    assert!(
        lab.await_peer_mesh(n1, n2, Duration::from_secs(10)),
        "step 1: nodes must report connected mesh before partition"
    );

    // --- step 2: sever link -> failover to n2 -------------------------------
    let disconnected = lab.disconnect_node(n2, n1);
    assert!(disconnected, "disconnect_node(n2, n1) RPC must return true");

    assert!(
        lab.await_peer_disconnected(n1, n2, Duration::from_secs(10)),
        "step 2: nodes must report each other disconnected"
    );

    // n2 must detect {nodedown, n1}, elect itself, and fail over to running
    let f2 = lab.await_app_status("r5_dist_app", n2, "running", Duration::from_secs(15));
    assert_eq!(
        f2.as_deref(),
        Some("running"),
        "step 2: after partition, r5_dist_app must FAIL OVER to n2 (running). Got {f2:?}"
    );

    // The primary keeps its own copy while the cut is in force.
    let p1 = lab.app_status("r5_dist_app", n1);
    assert_eq!(
        p1.as_deref(),
        Some("running"),
        "step 2: during the partition r5_dist_app must keep RUNNING on n1. Got {p1:?}"
    );

    // Trace each node's `dist_ac` receives before the heal, so the `{nodeup, _}`
    // it is about to get is observed rather than assumed.
    for node in [n1, n2] {
        let armed = lab.rpc(node, "dist_ac_probe", "arm", &[]);
        assert_eq!(armed.as_deref(), Ok("armed"), "tracing dist_ac on {node}");
    }

    // --- step 3: heal partition -> verify NO automatic hand-back ------------
    let reconnected = lab.connect_peer(n2, n1);
    assert!(
        reconnected,
        "connect_peer(n2, n1) via net_kernel:connect_node must return true"
    );
    assert!(
        lab.await_peer_mesh(n1, n2, Duration::from_secs(10)),
        "step 3: nodes must reconnect mesh"
    );

    // Wait for each `dist_ac` to receive the `{nodeup, Peer}` of the heal. The
    // mesh poll alone can finish before that message is delivered.
    for (node, peer) in [(n1, n2), (n2, n1)] {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let seen = lab.rpc(node, "dist_ac_probe", "nodeup_seen", &[peer]);
            if seen.as_deref() == Ok("true") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "dist_ac on {node} never received {{nodeup, {peer}}}; last probe {seen:?}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    // A takeover request is a synchronous call to the node's own `dist_ac`,
    // which therefore handles the already-received `{nodeup, _}` before it.
    // Each node already runs the application locally, so each must refuse with
    // the exact error tuple; the status samples below follow that boundary.
    let refused = "{error,{already_running_locally,r5_dist_app}}";
    for node in [n1, n2] {
        let takeover_local = lab.rpc(
            node,
            "application",
            "takeover",
            &["r5_dist_app", "permanent"],
        );
        assert_eq!(
            takeover_local.as_ref().map(String::as_str),
            Ok(refused),
            "step 3: takeover on {node} while already running locally must be refused"
        );
    }

    // Parity check: both n1 and n2 MUST still report running.
    let h1 = lab.app_status("r5_dist_app", n1);
    let h2 = lab.app_status("r5_dist_app", n2);
    assert_eq!(
        h1.as_deref(),
        Some("running"),
        "step 3: after partition heal, r5_dist_app must REMAIN RUNNING on n1. Got {h1:?}"
    );
    assert_eq!(
        h2.as_deref(),
        Some("running"),
        "step 3: after partition heal, r5_dist_app must REMAIN RUNNING on n2 \
         (no automatic hand-back on nodeup). Got {h2:?}"
    );

    // --- step 4: recovery via primary restart -------------------------------
    lab.kill9(n1);
    lab.restart(n1).expect("restart n1");

    let t1 = lab.await_app_status("r5_dist_app", n1, "running", Duration::from_secs(15));
    let t2 = lab.await_app_status("r5_dist_app", n2, "loaded", Duration::from_secs(15));

    assert_eq!(
        t1.as_deref(),
        Some("running"),
        "step 4: after primary restart, r5_dist_app must be RUNNING on n1. Got {t1:?}"
    );
    assert_eq!(
        t2.as_deref(),
        Some("loaded"),
        "step 4: after primary restart, r5_dist_app must be LOADED on n2. Got {t2:?}"
    );
}
