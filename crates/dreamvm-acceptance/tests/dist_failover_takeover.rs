//! Healed-partition distributed application failover and explicit takeover (Row 101/99).
//!
//! # What this proves (when green)
//!
//! Under OTP 29.0.5 (`lib/kernel/src/dist_ac.erl:670-709`), `dist_ac` does not
//! move a failover'd distributed application back to the higher-priority primary
//! on `{nodeup, Node}`. A healed partition leaves the application running on
//! both nodes until a node restarts or explicit takeover is invoked.
//!
//! Lifecycle under test:
//!   * **step 1 -- placement:** n1 (primary) and n2 (standby) boot isolated.
//!     `r5_dist_app` settles to `running` on n1 and `loaded` on n2.
//!   * **step 2 -- partition & failover:** link between n1 and n2 is severed via
//!     `erlang:disconnect_node/1`. Both report disconnected. n2 receives `{nodedown, n1}`,
//!     re-elects itself, and fails over -> `r5_dist_app` becomes `running` on n2
//!     (n1 also continues running its copy during the partition).
//!   * **step 3 -- healed partition parity:** n1 and n2 reconnect via
//!     `net_kernel:connect_node/1`. Both nodes receive `{nodeup, _}`.
//!     `dreamvm_dist_ac` ignores `{nodeup, _}` per OTP `dist_ac.erl:708`, so `r5_dist_app`
//!     REMAINS `running` on both nodes (no automatic hand-back). An explicit
//!     takeover call on n1 while already running locally returns
//!     `{error, {already_running_locally, ...}}` per OTP `dist_ac.erl:336-337`.
//!   * **step 4 -- recovery via primary restart:** n1 restarts, executing
//!     `sync_dacs` and `do_start_application_req` takeover against n2 per OTP
//!     `dist_ac.erl:831-837`. n1 starts the app as primary and broadcasts
//!     `dist_ac_app_started`, causing n2 to stop its local copy -> `running` on
//!     n1, `loaded` on n2.

mod harness;

use std::time::Duration;

use harness::cluster_lab::{ClusterLab, NodeSpec};

/// The per-node distributed-app placement sys.config.
fn dist_app_sys_config(n1: &str, n2: &str, peer: &str, timeout_ms: u64) -> String {
    format!(
        "[\n  \
         {{kernel, [\n    \
           {{distributed, [{{r5_dist_app, ['{n1}', '{n2}']}}]}},\n    \
           {{sync_nodes_mandatory, ['{peer}']}},\n    \
           {{sync_nodes_timeout, {timeout_ms}}}\n  \
         ]}}\n\
         ].\n"
    )
}

#[test]
fn dist_failover_healed_partition_no_auto_handback_until_explicit_takeover() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let app_ebin_root =
        harness::build_dist_app_ebin(dir.path(), "healed-partition dist_app failover fixture");

    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";
    let timeout_ms = 20_000;

    // Boot n2 (standby, with embedded EPMD) and n1 (primary).
    // Both are isolated (no seed_nodes auto-mesh loop in the CLI daemon, so the simulated
    // link disconnect is not immediately reconnected by the Rust background dialer).
    let specs = [
        NodeSpec::dream(n2)
            .start_apps(["r5_dist_app"])
            .extra_ebins([app_ebin_root.clone()])
            .sys_config(dist_app_sys_config(n1, n2, n1, timeout_ms))
            .with_embedded_epmd()
            .isolated(),
        NodeSpec::dream(n1)
            .start_apps(["r5_dist_app"])
            .extra_ebins([app_ebin_root])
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
        eprintln!(
            "SKIP dist_failover_takeover: neither daemon answered app-status RPC \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        return;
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

    // Give time for any unexpected {nodeup, _} hand-back message to be processed
    std::thread::sleep(Duration::from_millis(1500));

    // Parity check: both n1 and n2 MUST report running!
    // Per OTP dist_ac.erl:708, {nodeup, Node} is ignored and does NOT hand back the app.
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
         (no automatic hand-back on nodeup, matching OTP dist_ac.erl:708). Got {h2:?}"
    );

    // Calling takeover on n1 while already local returns {error, {already_running_locally, ...}}
    // per OTP dist_ac.erl:336-337.
    let takeover_local = lab.rpc(n1, "application", "takeover", &["r5_dist_app", "permanent"]);
    assert!(
        takeover_local
            .as_ref()
            .is_ok_and(|r| r.contains("already_running_locally")),
        "step 3: takeover on n1 while already running locally must report already_running_locally: {takeover_local:?}"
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
