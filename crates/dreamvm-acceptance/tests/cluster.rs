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
//! ## What is also proven now (G1a Phase 6.1 endpoint-listens)
//!
//! `g1a_endpoint_listens_on_each_node` spawns the cluster via
//! `start_cluster_with_acceptance_app`: each daemon ingests a per-node
//! `sys.config` overriding the endpoint env (`server: true` + plain HTTP
//! on a per-node port) and a `[boot] start_apps = ["dream_acceptance"]`
//! directive so the daemon runs `application:ensure_all_started/1` after
//! dist/EPMD come up. The test asserts each node's endpoint port is
//! TCP-connectable -- proof the Phoenix.Endpoint.Supervisor tree drove
//! the Bandit listener child end to end.
//!
//! ## What is pending (G1b -- blocked on the crypto-BIF expansion)
//!
//! LiveView mount over HTTPS, cross-node PubSub broadcast, cross-node Presence
//! diff, and rolling hot reload with no dropped session all require the Phoenix
//! app to serve over **TLS**. DREAM's `dreamvm-bif-crypto` ships hash + HMAC +
//! CSPRNG only; the OTP `ssl` application's start_link transitively needs
//! `crypto:supports/0` + `crypto:supports/1` + AES-GCM / ChaCha20 / ECDH /
//! ECDSA / HKDF + X.509 / `public_key` -- substantial substrate work routed
//! to backlog. Until that lands, the daemon binds plain HTTP (proven by G1a
//! above); HTTPS goes online in Phase 6.2. The `g1b_*` tests below stay
//! `#[ignore]`d with that reason; the harness HTTPS seam
//! (`tls_client::https_connect`) and the provisioning recipe
//! (`just acceptance-fixtures`) remain ready.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::epmd_names::{self, short_name};
use harness::probe;
use harness::tls_client;
use harness::{NODE_NAMES, dream_cli_bin, start_cluster, start_cluster_with_acceptance_app};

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

/// G1a endpoint-listens (Phase 6.2): each daemon's Phoenix endpoint
/// binds its per-node HTTPS port and completes a TLS handshake after
/// the `--start dream_acceptance` boot sequence completes.
///
/// Uses [`start_cluster_with_acceptance_app`], which writes per-node
/// code paths + a `sys.config` override that flips
/// `server: false -> true` + injects an `https:` block on a per-node
/// ephemeral port, pointing at the shared cluster HTTPS leaf cert/key.
/// The acceptance is a TLS handshake against that port using the
/// cluster's CA as the single trust anchor: a live Bandit HTTPS
/// listener completes the handshake; a daemon that failed to boot the
/// endpoint, or whose `ssl` application's start_link tripped on the
/// crypto-BIF surface, will not.
///
/// Phase 6.2 closes the load-bearing crypto-BIF gap
/// (`crypto:supports/{0,1}` + `ssl:sockname/1`) that previously blocked
/// HTTPS; the load-bearing acceptance for HTTPS is the TLS handshake,
/// not just a TCP connect.
#[test]
fn g1a_endpoint_listens_on_each_node() {
    let Some(cluster) = start_cluster_with_acceptance_app() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));

    // The endpoint comes up after the daemon's `start_apps` boot sequence
    // runs (after EPMD registration, after dist listen). Allow generous slack:
    // provisioning OTP + Elixir + Phoenix supervision is a multi-second tree
    // on a debug build, and TLS handshake adds the ssl-app boot on top.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for G1a HTTPS probe");
    let (cert, key) = cluster.https_cert();
    let ca_pem = cluster.pki.ca_pem.clone();

    for daemon in &cluster.daemons {
        let port = daemon
            .endpoint_port
            .expect("acceptance-app daemons allocate an endpoint port");

        // First: the port has to be TCP-connectable at all. This rules out
        // "daemon never bound" before the TLS handshake adds its own failure
        // modes; a sharper error message when the bind itself was the gap.
        assert!(
            harness::tcp_connectable(port, Duration::from_secs(30)),
            "G1a: node {}'s endpoint port {port} must accept a TCP connection \
             after the daemon's start_apps boot sequence runs",
            daemon.node,
        );

        // Then: a real TLS handshake against the bound port must complete.
        // This is the load-bearing crypto-BIF / ssl-application gate.
        let result = rt.block_on(tls_client::https_connect(port, &ca_pem, cert, key));
        assert!(
            result.is_ok(),
            "G1a: node {}'s endpoint must complete a TLS handshake on port {port} \
             once the ssl application is running: {result:?}",
            daemon.node,
        );
    }
}

// ---------------------------------------------------------------------------
// G1b: pending Phoenix-boot assertions.
// ---------------------------------------------------------------------------
//
// These are `#[ignore]`d with a reason, NOT faked. Phases 1-5 closed since the
// original block-note was written:
//   - Phase 1: file:* / prim_file:* via the erly-file-host seam.
//   - Phases 2-4: OTP C-BIF gap-fill (lists/maps/binary/erlang/ets/unicode/...).
//   - Phase 5: `phase5_phoenix_boot.rs` boots
//     `application:ensure_all_started(dream_acceptance)` to `{ok, [...]}` in
//     the regular preflight gate -- the whole OTP + Elixir + Phoenix supervision
//     tree comes up end-to-end against the provisioned ebins.
//
// What G1b needs NEXT is the OUT-OF-PROCESS daemon boot of the same app: each
// `dreamvm-cli daemon` process must boot the Phoenix app at startup (today the
// daemon only stands up the cluster substrate -- EPMD + node + TLS mesh -- and
// does not run application:ensure_all_started). Concretely, each G1b test below
// needs:
//   - the daemon's startup to read dream.toml / the acceptance app's .app
//     resource and run the in-process Phase-5 boot at daemon launch (not just
//     in the test-harness Scheduler);
//   - the bandit HTTPS endpoint to actually listen on the per-node port
//     declared in dream_acceptance's endpoint config;
//   - the test to connect to that real port over TLS and exercise the live
//     surface (LiveView mount, PubSub broadcast, Presence diff, code reload).
// Un-ignoring any of these today makes them FAIL because the daemon does not
// boot the app. They stay ignored until the daemon wires the Phase-5 boot at
// startup. The harness HTTPS seam (`tls_client::https_connect`) and the
// provisioning recipe (`just acceptance-fixtures`) remain ready.

/// G1b: LiveView mounts over HTTPS. Blocked on the daemon booting the Phoenix
/// app at startup; the in-process Phase-5 boot is green
/// (`phase5_phoenix_boot.rs`) but each `dreamvm-cli daemon` does not yet
/// `application:ensure_all_started(dream_acceptance)` at launch.
#[test]
#[ignore = "G1b blocked: dreamvm-cli daemon does not yet boot the Phoenix app at \
            startup. Phase 5 closed the in-process boot; Phase 6 wires the \
            same boot into the daemon. See bottom-of-file note."]
fn g1b_liveview_mounts_over_https() {
    let Some(cluster) = start_cluster() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));

    // Pre-wired seam: once the daemon boots the endpoint with the https: block
    // filled, assert a TLS connection to the client-facing port succeeds and an
    // HTTP upgrade to the LiveView socket ("/live") mounts. Today the app cannot
    // boot (see bottom-of-file note), so nothing listens -- never faked.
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
        "G1b: LiveView HTTPS endpoint must accept a TLS connection once the daemon \
         boots the Phoenix app: {result:?}"
    );
    // TODO(G1b): issue GET / and assert a 200 with the LiveView mount markup,
    // then upgrade /live to a WebSocket and assert the counter mount.
}

/// G1b: a PubSub broadcast on one node is observed on another. BLOCKED on the
/// Phoenix app booting (PubSub server + a mounted LiveView). The cross-node mesh
/// it would ride IS green (G1a / tls_mesh); the blocker is the app boot itself.
#[test]
#[ignore = "G1b blocked: dreamvm-cli daemon does not yet boot the Phoenix app \
            at startup (Phase 5 closed the in-process boot; Phase 6 wires the \
            daemon path). See bottom-of-file note."]
fn g1b_pubsub_broadcast_crosses_nodes() {
    // Pre-wired: spawn the cluster, mount a LiveView on n1 over its HTTPS port,
    // broadcast on n2, assert n1's socket receives the message. Blocked on the
    // booted endpoint (no app boot -> no PubSub server / LiveView).
}

/// G1b: a Presence join on one node appears in another node's presence_diff.
/// BLOCKED on the Phoenix app booting (Presence + the LiveViews that track). The
/// cross-node mesh the CRDT rides IS green; the blocker is the app boot itself.
#[test]
#[ignore = "G1b blocked: dreamvm-cli daemon does not yet boot the Phoenix app \
            at startup (Phase 5 closed the in-process boot; Phase 6 wires the \
            daemon path). See bottom-of-file note."]
fn g1b_presence_diff_crosses_nodes() {
    // Pre-wired: mount LiveViews on n1 and n3, assert a join on n1 surfaces in
    // n3's presence_diff (the cross-node Presence CRDT, carried over the pg/
    // PubSub mesh). Blocked on the booted endpoint + Presence tracker.
}

/// G1b: a rolling hot reload across the cluster drops no active session.
/// BLOCKED on the daemon booting the app + a live WebSocket session to survive
/// the reload. D2/D3 landed the cluster-reload 2PC + canary/rollback machine,
/// but there is no booted app / session to exercise it end to end yet.
#[test]
#[ignore = "G1b blocked: Phoenix app cannot boot, so there is no live LiveView \
            session to survive a reload. See bottom-of-file note."]
fn g1b_rolling_reload_keeps_sessions() {
    // Pre-wired: D2/D3 landed the cluster-reload 2PC + canary/rollback machine;
    // this asserts it end to end -- a live LiveView WebSocket session on n1
    // survives a rolling `code:load_file`-style reload across n1/n2/n3 with no
    // dropped frame. Blocked on the daemon release boot (need a real session).
    //
    // IMPORTANT for whoever wires this: the brief calls for serializing local
    // `code:load_file` against in-flight cluster prepares (the D2/D3 prepare->
    // commit TOCTOU). That serialization seam does NOT exist yet and must be
    // built alongside the reload assertion.
}

// ---------------------------------------------------------------------------
// G1b blocker note (the honest record of why the four tests above stay ignored)
// ---------------------------------------------------------------------------
//
// History: the earlier G1b blockers are FIXED and merged --
//   - B1b: the application-master boot protocol (real app start/2 parks +
//     resumes via dreamvm_app_master:boot/4).
//   - D1b (#67): on-demand code loading; the daemon CodePath
//     (-pa > -pz > ERL_LIBS > dream.toml); auto-load on
//     cross-module/apply/apply_fun misses.
//   - #68: the TLS-mesh pathological slowness; the 3-node mesh forms in ~0.4s.
//   - Phases 1-5 (the prereqs-first boot-substrate program): file I/O via
//     the erly-file-host seam (Phase 1); the OTP C-BIF gap-fill across
//     lists/maps/binary/erlang/ets/unicode/etc. (Phases 2-4); the
//     :elixir + :logger + Phoenix + bandit OTP boot (Phases 3-5). The
//     in-process probe `phase5_phoenix_boot.rs` boots
//     `application:ensure_all_started(dream_acceptance)` to `{ok, [...]}` on
//     the regular preflight gate. G1a (cluster formation + crash + TLS
//     handshake into the daemon + the in-process dist-link mesh) is GREEN.
//
// The REMAINING blocker is the OUT-OF-PROCESS daemon side: each `dreamvm-cli
// daemon` boot must run the same Phoenix application boot the in-process probe
// already runs, and the bandit HTTPS endpoint must listen on the per-node port.
// Today the daemon stands up only the cluster substrate (EPMD + node + TLS
// mesh) and does not `application:ensure_all_started/1` the acceptance app.
// Closing Phase 6 means:
//
//   1. DAEMON BOOT: `dreamvm-cli daemon`'s startup runs the same Phase-5 boot
//      script the in-process probe runs (or the equivalent `start.boot`
//      walk), so that the spawned process exposes the Phoenix endpoint, the
//      PubSub server, and the Presence tracker on its node.
//   2. ENDPOINT: bandit's transport setup must actually call `listen/accept`
//      against the per-node port declared in
//      `acceptance/phoenix_app/config/runtime.exs`. Phase 5 closed the OTP
//      supervision-tree boot but the listener was not exercised; the band-
//      aids landed during Phase 5 (telemetry no-op, Elixir.Float intercepts,
//      re:import never-match) may surface as real correctness issues here
//      when a TLS client actually connects.
//   3. THE FOUR ASSERTIONS: once the endpoint is live, each G1b test below
//      drops its `#[ignore]` one by one as its surface comes online --
//      LiveView mount, PubSub cross-node, Presence diff CRDT, code-reload
//      session continuity.
//
// The harness HTTPS seam (`tls_client::https_connect`) and the provisioning
// recipe (`just acceptance-fixtures`, builds cleanly) remain ready.
