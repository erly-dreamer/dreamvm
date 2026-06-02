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
// G1b: pending live-endpoint assertions.
// ---------------------------------------------------------------------------
//
// These are `#[ignore]`d with a reason, NOT faked. Phases 1-6.2 closed since
// the original block-note was written:
//   - Phase 1: file:* / prim_file:* via the erly-file-host seam.
//   - Phases 2-4: OTP C-BIF gap-fill (lists/maps/binary/erlang/ets/unicode/...).
//   - Phase 5: `phase5_phoenix_boot.rs` boots
//     `application:ensure_all_started(dream_acceptance)` to `{ok, [...]}` in
//     the regular preflight gate -- the whole OTP + Elixir + Phoenix supervision
//     tree comes up end-to-end against the provisioned ebins.
//   - Phase 6.1: daemon-spawned Phoenix endpoint binds plain HTTP.
//   - Phase 6.2: daemon-spawned Phoenix endpoint binds HTTPS;
//     `g1a_endpoint_listens_on_each_node` proves the TLS handshake completes
//     against each daemon. `crypto:supports/{0,1}` + `ssl:sockname/1` shimmed;
//     `ssl:listen/2` nested-block_on + `tls_listener_accept` deadlock fixed.
//
// What G1b needs NEXT is the request/response layer ABOVE the TLS stream: HTTP
// routing, Plug pipeline, WebSocket upgrade to /live, plus pg-backed PubSub
// delivery for the cross-node assertions. The TLS handshake is in hand.

/// G1b: LiveView mounts over HTTPS.
///
/// Spawns the three-node acceptance cluster, then for each node:
/// - issues `GET /` over HTTPS and asserts a `200 OK` carrying LiveView mount
///   markup (the rendered `<div id="counter">0</div>` from `PageLive.render/1`),
/// - upgrades `/live/websocket` to a WebSocket, sends the Phoenix channel
///   `phx_join` for the `lv:<topic>` channel, and asserts the server replies
///   `phx_reply` with `status: "ok"` -- the on-the-wire proof of a successful
///   `Phoenix.LiveView.Channel.mount/3`.
///
/// Phase 6.3 iters 1-7 closed the GET / leg end to end **in process** at
/// `crates/dreamvm/tests/phase6_3_liveview_mount.rs` (returns 200 OK with
/// the rendered `<div id="counter">0</div>` markup). The 3-daemon cluster
/// path here still returns 0 bytes because the LiveView mount calls
/// `Phoenix.Presence.list/1`, which routes through
/// `Phoenix.Tracker.Shard:list/2` -> `GenServer.call(name, ...)`. In the
/// daemon path, `Process.whereis(name)` returns `nil` -- the
/// Tracker.Shard child has not registered its name on the node by the
/// time the first request arrives, so the `GenServer.call` exits with
/// `:noproc` and Bandit's connection handler returns no response. The
/// in-process probe sidesteps this by mounting after `ensure_all_started`
/// has settled; the daemon path needs either a `register_name` wait or a
/// retry seam in the harness. Tracked at backlog.md *Phase 6.3 substrate*.
#[test]
#[ignore = "Phase 6.3 in-flight: in-process probe returns 200 OK with the \
            LiveView mount; the 3-daemon cluster path hits a \
            Phoenix.Tracker.Shard name-registration race during \
            Presence.list/1 from the LiveView mount. Next: harness retry \
            seam or a startup-settle wait before the first GET."]
fn g1b_liveview_mounts_over_https() {
    let Some(cluster) = start_cluster_with_acceptance_app() else {
        return;
    };
    let _ =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (cert, key) = cluster.https_cert();
    let ca_pem = cluster.pki.ca_pem.clone();

    for daemon in &cluster.daemons {
        let port = daemon
            .endpoint_port
            .expect("acceptance-app daemons allocate an endpoint port");

        // First the bind / TLS handshake (sharper failure than a 4xx if the
        // endpoint never came up).
        assert!(
            harness::tcp_connectable(port, Duration::from_secs(30)),
            "G1b: node {}'s endpoint port {port} must be TCP-connectable",
            daemon.node,
        );

        // Settle: Phoenix.Tracker.Shard registers its name asynchronously
        // after Presence supervisor:start_link returns. The first request
        // can race that registration and exit with :noproc inside
        // Presence.list/1. A few-second settle window before the first GET
        // covers the registration delay; subsequent requests are fast.
        std::thread::sleep(Duration::from_secs(3));

        // 1. HTTP GET /: a 200 carrying the LiveView mount markup.
        let resp = rt
            .block_on(tls_client::https_get(port, "/", &ca_pem, cert, key))
            .unwrap_or_else(|e| {
                panic!(
                    "G1b: node {} GET / over HTTPS must succeed once the endpoint is \
                     serving: {e}",
                    daemon.node
                )
            });
        assert_eq!(
            resp.status,
            200,
            "G1b: node {} GET / must return 200, got {}: body {:?}",
            daemon.node,
            resp.status,
            resp.body_string()
        );
        let body = resp.body_string();
        // The render template emits `<div id="counter">0</div>` (Phoenix HEEx
        // tag inflates `{@count}` to the integer 0 at mount). The literal
        // `id="counter"` is the load-bearing mount marker -- the LiveView's
        // root container is present in the rendered page.
        assert!(
            body.contains("id=\"counter\""),
            "G1b: node {}'s GET / body must contain the LiveView mount marker \
             id=\"counter\"; got: {body}",
            daemon.node,
        );

        // 2. WebSocket upgrade to /live/websocket: the Phoenix LiveView socket
        //    accepts the upgrade and we then phx_join the lv:<topic> channel.
        //    Phoenix wraps the WS messages in its channel protocol: the join
        //    message is a 5-tuple [join_ref, ref, topic, "phx_join", payload].
        let mut ws = rt
            .block_on(tls_client::ws_connect(
                port,
                "/live/websocket",
                "vsn=2.0.0",
                &ca_pem,
                cert,
                key,
            ))
            .unwrap_or_else(|e| {
                panic!(
                    "G1b: node {} WS upgrade to /live/websocket must succeed: {e}",
                    daemon.node
                )
            });

        // Phoenix LiveView channel join. The `lv:` prefix is the LiveView
        // topic namespace; we use a fixed reference token (`lvref`) as the
        // join_ref. The payload carries an empty session/static -- Phoenix
        // accepts an unsigned mount when the LiveView is reachable via the
        // router and there is no signed session blob, but the live_view
        // signing_salt is configured so a signed mount path is also valid.
        // We probe the `phx_reply` framing only (status is "ok" on success,
        // "error" on failure) to keep the harness independent of the LV
        // session encoder's exact shape across LV versions.
        let join_msg = r#"["lvref","1","lv:phx-acceptance","phx_join",{"url":"https://localhost/","params":{"_csrf_token":"acceptance"},"session":"","static":""}]"#;
        rt.block_on(ws.send_text(join_msg)).unwrap_or_else(|e| {
            panic!(
                "G1b: node {} WS phx_join send must succeed: {e}",
                daemon.node
            )
        });

        // Read frames until we see the phx_reply for our ref ("1"). LiveView
        // may push presence_diff / other frames first.
        let mut joined_ok = false;
        let mut saw_reply = false;
        for _ in 0..16 {
            let frame = match rt.block_on(ws.read_frame(Duration::from_secs(15))) {
                Ok(f) => f,
                Err(e) => {
                    panic!(
                        "G1b: node {} WS read frame failed before phx_reply: {e}",
                        daemon.node
                    )
                }
            };
            let text = frame.text();
            if text.contains("\"phx_reply\"") {
                saw_reply = true;
                // The reply payload shape is `{"status":"ok"|"error", ...}`.
                if text.contains("\"status\":\"ok\"") {
                    joined_ok = true;
                    break;
                }
                panic!(
                    "G1b: node {} LiveView phx_join did not return ok: {text}",
                    daemon.node
                );
            }
        }
        assert!(
            saw_reply,
            "G1b: node {} LiveView channel did not phx_reply within the budget",
            daemon.node,
        );
        assert!(
            joined_ok,
            "G1b: node {} LiveView phx_join must succeed",
            daemon.node,
        );
        let _ = rt.block_on(ws.close());
    }
}

/// G1b: a PubSub broadcast on one node is observed on another. Depends on
/// `g1b_liveview_mounts_over_https` succeeding first (need a mounted LiveView
/// with a WS session to receive the broadcast).
#[test]
#[ignore = "Phase 6.3 in-flight: depends on the LiveView WS mount path \
            (g1b_liveview_mounts_over_https). The pg cross-node mesh the \
            broadcast rides is green; the blocker is the WS-mount surface."]
fn g1b_pubsub_broadcast_crosses_nodes() {
    // Pre-wired: spawn the cluster, mount a LiveView on n1 over its HTTPS port,
    // broadcast on n2, assert n1's socket receives the message. Blocked on the
    // booted endpoint (no app boot -> no PubSub server / LiveView).
}

/// G1b: a Presence join on one node appears in another node's presence_diff.
/// Depends on `g1b_liveview_mounts_over_https` succeeding first (need two
/// mounted LiveViews to observe the cross-node presence_diff).
#[test]
#[ignore = "Phase 6.3 in-flight: depends on the LiveView WS mount path \
            (g1b_liveview_mounts_over_https). The cross-node mesh the CRDT \
            rides is green; the blocker is the WS-mount surface."]
fn g1b_presence_diff_crosses_nodes() {
    // Pre-wired: mount LiveViews on n1 and n3, assert a join on n1 surfaces in
    // n3's presence_diff (the cross-node Presence CRDT, carried over the pg/
    // PubSub mesh). Blocked on the booted endpoint + Presence tracker.
}

/// G1b: a rolling hot reload across the cluster drops no active session.
/// Depends on `g1b_liveview_mounts_over_https` succeeding first, plus a new
/// serialization seam that drains in-flight `code:load_file` calls during a
/// cluster prepare.
#[test]
#[ignore = "Phase 6.3 in-flight: depends on the LiveView WS mount path \
            (g1b_liveview_mounts_over_https) AND a new serialization seam \
            for local code:load_file vs cluster-prepare TOCTOU. The D2/D3 \
            cluster-reload 2PC is green; the blockers are the WS-mount \
            surface and the new seam. See backlog.md *Phase 6.3 substrate*."]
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
// History: Phases 1-6.2 closed (file I/O, OTP/Elixir/Phoenix boot, HTTPS
// endpoint bind, TLS handshake). G1a is GREEN; the daemon now runs the
// full Phoenix supervision tree and Bandit's HTTPS listener completes a
// TLS handshake against each node.
//
// Phase 6.3 (this file's gate): make the four G1b assertions above pass
// by closing the REQUEST-HANDLING substrate gap. The in-process probe
// at `crates/dreamvm/tests/phase6_3_liveview_mount.rs` is the fast
// empirical loop -- it boots the same Phoenix tree the daemons run, then
// drives an HTTP GET / against the bound endpoint. Today the probe
// reaches the bandit acceptor pool (~100 ThousandIsland.Acceptor
// processes parked on `ssl:transport_accept/1`); the request path
// beyond that is the open substrate program.
//
// Known landmines for Phase 6.3:
//   - The tokio runtime context must reach the scheduler's BIF traps
//     (`trap_io` requires `Handle::try_current()` to succeed). The
//     daemon side gets this for free via `runtime.block_on(run_node)`;
//     in-process probes need `runtime.handle().enter()` on any thread
//     that drives `sched.run_one()`.
//   - The N-way acceptor pool serialises on a single mutex
//     (`dreamvm-bif-ssl/src/resource.rs::tls_listener_accept`): each
//     parked acceptor's trap holds `inner.lock().await` waiting for
//     the next TCP accept. Phase 6.2 fixed the lock-and-handshake
//     deadlock for accept-time; runtime behaviour under load remains
//     to be characterised.
//   - The telemetry intercepts are still no-op (backlog *BEAM-compat
//     bugs substantial substrate*); a Phoenix handler that needs to
//     fire (e.g. `:bandit, :request, :stop`) silently does not. Watch
//     for this in the trace.
//   - Plug pipeline and the LiveView channel mount are entirely
//     untested today; each will surface its own BIF gap-fill batch.
//
// When `g1b_liveview_mounts_over_https` passes, drop its `#[ignore]`
// and pursue the next three in order (pubsub -> presence -> reload).
// The rolling-reload test additionally needs a serialisation seam for
// local `code:load_file` vs in-flight cluster-prepare; that seam does
// not exist yet and must be built alongside its assertion.
