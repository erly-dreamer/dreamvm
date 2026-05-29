//! v0.5 G1 acceptance test: a 3-node DREAM cluster over TLS distribution,
//! formed from three real `dreamvm-cli daemon` OS processes against a real
//! `epmd`.
//!
//! ## Gating
//!
//! The whole file is behind `#![cfg(acceptance)]`. The default `cargo test`
//! sweep does NOT compile or run it -- it spawns OS processes (a private `epmd`
//! on an ephemeral port + three daemons), unsuitable for the per-commit `cargo
//! test` gate. The `just acceptance` recipe builds the release `dreamvm-cli` and
//! runs this file with `RUSTFLAGS=--cfg acceptance` (a separate / nightly CI
//! stage, per the plan: G1 is a gated stage, not the default test run).
//!
//! Note: the daemons now register with a PRIVATE EPMD on an ephemeral port
//! (passed via `--epmd-address`, #53), so this suite no longer contends for the
//! well-known 4369 with sibling dist tests or a developer's system epmd.
//!
//! ## What is proven now (G1a)
//!
//! - **Cluster formation (over TLS dist).** Three daemons boot, each configured
//!   with `[dist]` mutual-TLS material (the banner shows `+tls`), bind a
//!   TLS-dist listener, and register with EPMD. `formation` asserts EPMD lists
//!   all three nodes (the `nodes/0`-visible set) and the three processes are
//!   alive: three live, EPMD-registered, `-proto_dist inet_tls` dist nodes.
//! - **Crash handling.** `kill -9` one daemon; assert the dead node drops out
//!   of EPMD and its dist port stops accepting TCP, while the surviving two
//!   stay alive, EPMD-registered, and accepting. This is C4's nodedown
//!   criterion end to end across real OS processes (the *internal* `{nodedown,
//!   Node}` signal delivery to a `monitor_nodes` subscriber is proven
//!   separately by `dreamvm-node`'s `nodedown_fanout` integration test; the
//!   daemon exposes no control-plane RPC to observe it from outside yet).
//! - **TLS dist handshake into the daemon.** `tls_dist_handshake_into_daemon`
//!   (un-ignored after the C8 off-tick-handshake fix) dials each daemon as a
//!   real DREAM mTLS initiator and completes the full `port_please -> TLS ->
//!   dist` handshake into the running process.
//!
//! The full dist-link MESH (each node's `nodes/0` listing the other two over the
//! wire + `{nodedown, Node}` at the net_kernel level) is proven by the
//! in-process `tls_mesh` oracle, which can read a `DreamNode`'s pool directly --
//! the spawned daemons here expose no control-plane RPC for that yet.
//!
//! ## What is pending (G1b -- blocked on B1b application boot)
//!
//! LiveView mount over HTTPS, cross-node PubSub broadcast, cross-node Presence
//! diff, and rolling hot reload with no dropped session all require the Phoenix
//! app to BOOT (`application:start/2` -> endpoint supervisor), which is the
//! in-flight B1b chunk. The `g1b_*` tests below are `#[ignore]`d with that
//! reason and the harness is pre-wired (HTTPS cert minted, client helper ready)
//! so flipping them on is a small change once B1b lands.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::epmd_names::{self, short_name};
use harness::probe;
use harness::tls_client;
use harness::{NODE_NAMES, dream_cli_bin, start_cluster};

/// Cluster-formation: all three nodes EPMD-registered + TLS-dist live.
#[test]
fn formation_three_tls_nodes_register_and_serve() {
    let Some(cluster) = start_cluster() else {
        // start_cluster printed the SKIP reason (no epmd / no release binary).
        return;
    };

    // All three nodes register with EPMD -- the nodes/0-visible set. Each
    // daemon booted with `[dist]` TLS material (the banner shows `+tls`), bound
    // a TLS-dist listener, and registered: three live `-proto_dist inet_tls`
    // nodes visible to the cluster. EPMD registration is the reliable
    // formation evidence; the TLS *handshake* into a daemon is now asserted
    // separately (see `tls_dist_handshake_into_daemon`, un-ignored after the C8
    // off-tick-handshake fix), and the full dist-link MESH (nodes/0 + nodedown
    // over the wire) by the in-process `tls_mesh` oracle.
    let observed =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));
    for node in NODE_NAMES {
        let sn = short_name(node);
        assert!(
            observed.contains(sn),
            "node {node} (short {sn}) must be registered with EPMD; observed {observed:?}"
        );
    }
    // The daemons are still alive (their EPMD registration would drop if they
    // had exited): a positive liveness signal for "the cluster formed and stays
    // up", complementing the crash test's negative signal.
    for daemon in &cluster.daemons {
        assert!(
            daemon.pid().is_some(),
            "daemon {} must still be running after formation",
            daemon.node
        );
    }
}

/// The "over TLS dist" handshake proof: a real DREAM TLS initiator dials each
/// daemon over mutual TLS and completes the full `port_please -> TLS -> dist`
/// handshake into the running process.
///
/// Un-ignored after the C8 fix. The Z1 daemon previously budgeted a 1ms window
/// per 50ms tick for the *entire* inbound handshake (`accept_loop(Some(1),
/// Some(1ms))`), so a multi-round-trip TLS handshake never finished inside it
/// and the initiator saw a TLS EOF. The daemon now drives each inbound
/// handshake OFF the tick budget on its own task (`DreamNode::detach_acceptor` +
/// `InboundAcceptor::accept`, the single-scheduler-friendly take on
/// `erly-node-tokio`'s `accept_handshake`/`complete` split), so a TLS handshake
/// runs to completion. This 3-process variant now proves it end to end into the
/// spawned daemon, complementing C5's in-crate `tls_mutual_auth_roundtrip`.
#[test]
fn tls_dist_handshake_into_daemon() {
    let Some(cluster) = start_cluster() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        for (idx, daemon) in cluster.daemons.iter().enumerate() {
            let leaf = &cluster.pki.node_dist[idx];
            let ok = tls_client::dist_tls_handshake_ok(
                &daemon.node,
                cluster.epmd_port,
                &cluster.pki.ca_pem,
                &leaf.cert_pem,
                &leaf.key_pem,
            )
            .await;
            assert!(
                ok,
                "node {} must complete a mutual-TLS dist handshake (port_please -> TLS -> dist)",
                daemon.node
            );
        }
    });
}

/// Crash handling: kill -9 one node; survivors stay up, the dead node drops.
#[test]
fn crash_kill9_drops_dead_node_survivors_stay_up() {
    let Some(mut cluster) = start_cluster() else {
        return;
    };

    // Wait for the full cluster to form first.
    let observed =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));
    for node in NODE_NAMES {
        assert!(
            observed.contains(short_name(node)),
            "precondition: {node} must be registered before the crash; observed {observed:?}"
        );
    }

    // kill -9 the middle node (n2). Index 1.
    let victim_idx = 1;
    let victim = cluster.daemons[victim_idx].node.clone();
    let victim_port = cluster.daemons[victim_idx].dist_port;
    cluster.daemons[victim_idx].kill9();

    // 1. The dead node drops out of EPMD (its abrupt death closes the EPMD
    //    connection; EPMD reaps the registration). This is the cluster's view
    //    of nodedown -- the dead node leaves the `nodes/0`-visible set.
    let after = epmd_names::wait_unregistered(&victim, cluster.epmd_port, Duration::from_secs(15));
    assert!(
        !after.contains(short_name(&victim)),
        "the kill -9'd node {victim} must drop out of EPMD; observed {after:?}"
    );

    // 2. The dead node's dist port stops accepting TCP connections (the process
    //    is gone, so the listener socket is closed). A TCP connect is refused.
    assert!(
        !harness::tcp_connectable(victim_port, Duration::from_secs(5)),
        "the killed node {victim}'s dist port {victim_port} must stop accepting connections"
    );

    // 3. The survivors keep running AND stay EPMD-registered: the cluster
    //    survives the crash of one member.
    for idx in [0usize, 2usize] {
        let daemon = &cluster.daemons[idx];
        assert!(
            daemon.pid().is_some(),
            "survivor {} must still be running after the crash",
            daemon.node
        );
        assert!(
            after.contains(short_name(&daemon.node)),
            "survivor {} must remain EPMD-registered after the crash; observed {after:?}",
            daemon.node
        );
        assert!(
            harness::tcp_connectable(daemon.dist_port, Duration::from_secs(5)),
            "survivor {}'s dist port {} must keep accepting connections after the crash",
            daemon.node,
            daemon.dist_port
        );
    }
}

/// Sanity: our daemons are TLS-only, and `dreamvm-cli cluster ping` dials
/// *plaintext* dist (it uses `DreamNode::start`, no `with_tls`), so a plaintext
/// ping is expected to come back `pang`. This documents the prober/daemon
/// transport mismatch explicitly: the plaintext `cluster ping` is NOT the
/// TLS-formation oracle here (EPMD registration is). We assert the prober runs
/// and returns a definite answer rather than hanging.
#[test]
fn plaintext_prober_against_tls_daemon_is_pang() {
    let Some(cluster) = start_cluster() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));
    let bin = dream_cli_bin().expect("release binary present (start_cluster succeeded)");

    // A plaintext `cluster ping` cannot reach a TLS-only daemon registered with a
    // PRIVATE epmd: the prober uses `DreamNode::start` (plaintext, default epmd
    // at 4369), so its `port_please` does not even find the node on the private
    // port -- and even if it did, a plaintext dial cannot complete the TLS
    // handshake. Either way the answer is a definite `pang` (not a hang). The
    // real TLS-dist proof is `tls_dist_handshake_into_daemon`.
    let result = probe::ping(&bin, cluster.node(0), harness::COOKIE);
    assert_eq!(
        result,
        probe::Pong::Unreachable,
        "a plaintext `cluster ping` against a private-epmd TLS-only daemon is expected to be pang"
    );
}

// ---------------------------------------------------------------------------
// G1b: pending Phoenix-boot assertions (blocked on B1b application:start/2).
// ---------------------------------------------------------------------------
//
// These are `#[ignore]`d with a reason, NOT faked. The harness is already
// wired to spawn the daemons and mint a client-facing HTTPS cert; once B1b
// boots the Phoenix app (endpoint supervisor under application:start/2) and the
// acceptance app flips `server: true` with the `https:` cert block filled, each
// test below loses its `#[ignore]` and asserts the real behaviour. The HTTPS
// client helper (`tls_client::https_connect`) is the pre-wired seam.

/// G1b: LiveView mounts over HTTPS. Pending B1b: the endpoint runs
/// `server: false` until the app boots, so nothing listens on the HTTPS port.
#[test]
#[ignore = "G1b: needs B1b application:start/2 (Phoenix endpoint supervisor boot)"]
fn g1b_liveview_mounts_over_https() {
    let Some(cluster) = start_cluster() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));

    // Pre-wired seam: once B1b boots the endpoint with the https: block filled,
    // assert a TLS connection to the client-facing port succeeds and an HTTP
    // upgrade to the LiveView socket ("/live") mounts. Today server:false means
    // the port is closed -- documented pending, never faked.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (cert, key) = cluster.https_cert();
    // The client-facing HTTPS port is per-node config the G1b endpoint sets;
    // the harness will read it from the booted node. Placeholder port 4001
    // matches the acceptance app's commented https: block.
    let https_port = 4001;
    let result = rt.block_on(tls_client::https_connect(
        https_port,
        &cluster.pki.ca_pem,
        cert,
        key,
    ));
    assert!(
        result.is_ok(),
        "G1b: LiveView HTTPS endpoint must accept a TLS connection once B1b boots it: {result:?}"
    );
    // TODO(G1b): issue GET / and assert a 200 with the LiveView mount markup,
    // then upgrade /live to a WebSocket and assert the counter mount.
}

/// G1b: a PubSub broadcast on one node is observed on another. Pending B1b:
/// needs the booted PubSub server + a mounted LiveView to receive the event.
#[test]
#[ignore = "G1b: needs B1b application boot (Phoenix.PubSub server + LiveView)"]
fn g1b_pubsub_broadcast_crosses_nodes() {
    // Pre-wired: spawn the cluster, mount a LiveView on n1 over its HTTPS port,
    // broadcast on n2, assert n1's socket receives the message. Blocked on the
    // booted endpoint (no HTTPS listener until B1b).
}

/// G1b: a Presence join on one node appears in another node's presence_diff.
#[test]
#[ignore = "G1b: needs B1b application boot (Phoenix.Presence + cross-node CRDT sync)"]
fn g1b_presence_diff_crosses_nodes() {
    // Pre-wired: mount LiveViews on n1 and n3, assert a join on n1 surfaces in
    // n3's presence_diff (the cross-node Presence CRDT, carried over the pg/
    // PubSub mesh). Blocked on the booted endpoint + Presence tracker.
}

/// G1b: a rolling hot reload across the cluster drops no active session.
#[test]
#[ignore = "G1b: needs B1b application boot + a live WebSocket session to survive the reload"]
fn g1b_rolling_reload_keeps_sessions() {
    // Pre-wired: D2/D3 landed the cluster-reload 2PC + canary/rollback machine;
    // this asserts it end to end -- a live LiveView WebSocket session on n1
    // survives a rolling `code:load_file`-style reload across n1/n2/n3 with no
    // dropped frame. Blocked on the booted endpoint (need a real session).
}
