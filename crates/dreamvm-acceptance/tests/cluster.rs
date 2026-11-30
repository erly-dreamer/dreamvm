//! Three-node release acceptance over TLS distribution and Phoenix LiveView.
//!
//! The suite starts three real `dreamvm daemon` processes and a private EPMD on
//! an ephemeral port. Each node uses mutual TLS for distribution and HTTPS for
//! its Phoenix endpoint.
//!
//! ## What it checks
//!
//! - all three daemons register with EPMD and complete mutual-TLS distribution
//!   handshakes;
//! - killing one daemon removes its registration and listener without stopping
//!   the survivors;
//! - every Phoenix endpoint accepts HTTPS and mounts a LiveView channel;
//! - PubSub and Presence updates cross the distribution mesh; and
//! - loading updated code on each node leaves existing LiveView sessions usable.
//!
//! EPMD registration is not used as proof of a connected distribution mesh.
//! The in-process `tls_mesh` tests cover `nodes/0` membership and node-down
//! delivery through inspectable `DreamNode` instances.
//!
//! ## Running the suite
//!
//! This file is compiled only with `cfg(acceptance)` because it starts release
//! binaries, binds ports, and requires provisioned OTP and Elixir code. Run it
//! through `just acceptance`; the strict wrapper treats missing prerequisites
//! and skipped scenarios as failures.
#![cfg(acceptance)]

use std::time::Duration;

mod harness;

use harness::epmd_names::{self, short_name};
use harness::probe;
use harness::tls_client;
use harness::{
    NO_DIST_LABEL, NODE_NAMES, SINGLE_NODE_NAME, dream_cli_bin, start_cluster,
    start_cluster_with_acceptance_app, start_single_daemon_no_dist_with_acceptance_app,
    start_single_daemon_with_acceptance_app,
};
use std::path::Path;

/// Extract a quoted attribute value from the rendered LiveView HTML.
/// `marker` is the literal needle that precedes the value (e.g.
/// `data-phx-session="`); the value is read up to the next `"`.
fn extract_phx_attr(body: &str, marker: &str) -> Option<String> {
    let start = body.find(marker)? + marker.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Extract the LiveView main element id (`id="phx-XXX"`). Phoenix
/// emits this on the live-rendered root element along with the
/// `data-phx-main` marker; the channel join topic is `lv:<id>`.
fn extract_phx_id(body: &str) -> Option<String> {
    // The `data-phx-main` marker only appears on the main LV root; we
    // search for `<div id="phx-...` immediately preceding it.
    let main_idx = body.find("data-phx-main")?;
    let preceding = &body[..main_idx];
    let id_marker = "id=\"phx-";
    let id_start = preceding.rfind(id_marker)? + "id=\"".len();
    let rest = &body[id_start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Issue a single `GET /` against a freshly-booted daemon endpoint and
/// return the response.
///
/// The readiness check waits for the endpoint port, then the function issues
/// exactly one HTTPS request. There is no settle delay or retry: endpoint
/// readiness must be sufficient for the first request to reach the LiveView
/// supervision tree. Cold module loading is covered by the request budget.
async fn get_once(
    port: u16,
    ca_pem: &Path,
    cert: &Path,
    key: &Path,
    node: &str,
) -> tls_client::HttpResponse {
    // The daemon binds HTTPS after its configured applications have started.
    // This connection check is the only wait before the request.
    assert!(
        harness::tcp_connectable(port, Duration::from_secs(30)),
        "node {node}: endpoint port {port} must accept a TCP connection \
         after the daemon's start_apps boot sequence runs",
    );
    match tls_client::https_get(port, "/", ca_pem, cert, key).await {
        Ok(resp) => resp,
        Err(e) => panic!(
            "node {node}: first GET / failed (no retry -- this is the \
             Tracker.Shard registration race if it regressed): {e}"
        ),
    }
}

/// Cluster-formation: all three nodes EPMD-registered + TLS-dist live.
#[test]
fn formation_three_tls_nodes_register_and_serve() {
    let Some(cluster) = start_cluster() else {
        // start_cluster printed the SKIP reason (no epmd / no release binary).
        return;
    };

    // All three nodes register with EPMD. Each
    // daemon booted with `[dist]` TLS material (the banner shows `+tls`), bound
    // a TLS-dist listener, and registered: three live `-proto_dist inet_tls`
    // nodes. The TLS handshake is checked separately below; the in-process
    // `tls_mesh` tests cover connected membership and node-down delivery.
    let observed =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));
    for node in NODE_NAMES {
        let sn = short_name(node);
        assert!(
            observed.contains(sn),
            "node {node} (short {sn}) must be registered with EPMD; observed {observed:?}"
        );
    }
    // Each registration must advertise the port its daemon actually listens on.
    for daemon in &cluster.daemons {
        assert_eq!(
            observed.port(short_name(&daemon.node)),
            Some(daemon.dist_port),
            "{} must be registered under its dist listener port; observed {observed:?}",
            daemon.node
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

/// A real DREAM TLS initiator dials each
/// daemon over mutual TLS and completes the full `port_please -> TLS -> dist`
/// handshake into the running process.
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
    for daemon in &cluster.daemons {
        assert_eq!(
            observed.port(short_name(&daemon.node)),
            Some(daemon.dist_port),
            "precondition: {} must be registered under its dist listener port; \
             observed {observed:?}",
            daemon.node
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
        let registered_port = after.port(short_name(&daemon.node));
        assert_eq!(
            registered_port,
            Some(daemon.dist_port),
            "survivor {} must remain EPMD-registered under its listener port after the \
             crash; observed {after:?}",
            daemon.node
        );
        assert!(
            harness::tcp_connectable(registered_port.unwrap_or_default(), Duration::from_secs(5)),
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
/// and prints an explicit `pang`, so a prober that failed to run or printed nothing
/// cannot pass as a negative answer.
#[test]
fn plaintext_prober_against_tls_daemon_is_pang() {
    let Some(cluster) = start_cluster() else {
        return;
    };
    let registered =
        epmd_names::wait_all_registered(&NODE_NAMES, cluster.epmd_port, Duration::from_secs(15));
    let bin = dream_cli_bin();

    // The prober is given the private EPMD, so it finds the target's
    // registration and reaches the dial: the plaintext handshake against a
    // TLS-only listener is what must fail, not a registry miss. The real
    // TLS-dist proof is `tls_dist_handshake_into_daemon`.
    let target = cluster.node(0);
    assert!(
        registered.contains(short_name(target)),
        "{target} must be registered before it is probed; observed {registered:?}"
    );
    let result = probe::ping(
        &bin,
        target,
        harness::COOKIE,
        &format!("127.0.0.1:{}", cluster.epmd_port),
    );
    assert_eq!(
        result,
        probe::Pong::Unreachable,
        "a plaintext `cluster ping` against a TLS-only daemon must print `pang` and exit 1"
    );
}

/// Each daemon's Phoenix endpoint binds its HTTPS port and completes a TLS
/// handshake after the `--start dream_acceptance` boot sequence.
///
/// Uses [`start_cluster_with_acceptance_app`], which writes per-node
/// code paths + a `sys.config` override that flips
/// `server: false -> true` + injects an `https:` block on a per-node
/// ephemeral port, pointing at the shared cluster HTTPS leaf cert/key.
/// The acceptance is a TLS handshake against that port using the
/// cluster's CA as the single trust anchor. Checking both the TCP listener and
/// the TLS handshake keeps bind failures distinct from certificate, crypto, or
/// SSL-application failures.
#[test]
fn endpoint_listens_on_each_node() {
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
        .expect("tokio runtime for HTTPS endpoint probe");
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
            "node {}'s endpoint port {port} must accept a TCP connection \
             after the daemon's start_apps boot sequence runs",
            daemon.node,
        );

        // Then require a real TLS handshake against the bound port.
        let result = rt.block_on(tls_client::https_connect(port, &ca_pem, cert, key));
        assert!(
            result.is_ok(),
            "node {}'s endpoint must complete a TLS handshake on port {port} \
             once the ssl application is running: {result:?}",
            daemon.node,
        );
    }
}

/// Start one Phoenix daemon without distribution and issue one HTTPS request.
///
/// The paired distributed test helps locate failures that depend on node
/// services rather than the daemon, Phoenix, or TLS path itself.
#[test]
fn single_daemon_no_dist_get_returns_liveview_html() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (cert, key) = single.https_cert();
    let ca_pem = single.pki.ca_pem.clone();
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    let resp = rt.block_on(get_once(port, &ca_pem, cert, key, NO_DIST_LABEL));
    assert_eq!(
        resp.status,
        200,
        "no-dist daemon: GET / must return 200, got {}: body {:?}",
        resp.status,
        resp.body_string(),
    );
    let body = resp.body_string();
    assert!(
        body.contains("id=\"counter\""),
        "no-dist daemon: GET / body must contain the LiveView mount marker \
         id=\"counter\"; got: {body}",
    );
}

#[test]
fn single_daemon_get_returns_liveview_html() {
    let Some(single) = start_single_daemon_with_acceptance_app() else {
        return;
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (cert, key) = single.https_cert();
    let ca_pem = single.pki.ca_pem.clone();
    let port = single
        .daemon
        .endpoint_port
        .expect("single daemon allocates an endpoint port");

    let resp = rt.block_on(get_once(port, &ca_pem, cert, key, SINGLE_NODE_NAME));
    assert_eq!(
        resp.status,
        200,
        "single-daemon: GET / must return 200, got {}: body {:?}",
        resp.status,
        resp.body_string(),
    );
    let body = resp.body_string();
    assert!(
        body.contains("id=\"counter\""),
        "single-daemon: GET / body must contain the LiveView mount marker \
         id=\"counter\"; got: {body}",
    );
}

/// LiveView mounts over HTTPS on every cluster member.
///
/// Spawns the three-node acceptance cluster, then for each node:
/// - issues `GET /` over HTTPS and asserts a `200 OK` carrying LiveView mount
///   markup (the rendered `<div id="counter">0</div>` from `PageLive.render/1`),
/// - upgrades `/live/websocket` to a WebSocket, sends the Phoenix channel
///   `phx_join` for the `lv:<topic>` channel, and asserts the server replies
///   `phx_reply` with `status: "ok"`, proving a successful
///   `Phoenix.LiveView.Channel.mount/3`.
#[test]
fn liveview_mounts_over_https() {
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

        // First fetch the server-rendered LiveView markup. `get_once` checks
        // endpoint readiness and issues one request without a settle delay.
        let resp = rt.block_on(get_once(port, &ca_pem, cert, key, &daemon.node));
        assert_eq!(
            resp.status,
            200,
            "node {} GET / must return 200, got {}: body {:?}",
            daemon.node,
            resp.status,
            resp.body_string()
        );
        let body = resp.body_string();
        // The counter element proves that the LiveView rendered, rather than a
        // generic Phoenix response or error page.
        assert!(
            body.contains("id=\"counter\""),
            "node {}'s GET / body must contain the LiveView mount marker \
             id=\"counter\"; got: {body}",
            daemon.node,
        );

        // 2. WebSocket upgrade to /live/websocket: the Phoenix LiveView socket
        //    accepts the upgrade and we then phx_join the lv:<topic> channel.
        //    Phoenix wraps the WS messages in its channel protocol: the join
        //    message is a 5-tuple [join_ref, ref, topic, "phx_join", payload].
        //
        // The LiveView channel verifies the session and static tokens
        // signed at static-render time; we extract both from the rendered
        // HTML (data-phx-session, data-phx-static, id="phx-...") and pass
        // them in the phx_join payload. Without a valid token the channel
        // mount returns {:error, reason} and closes the WS, which the
        // harness would observe as an early-EOF.
        let phx_id = extract_phx_id(&body).unwrap_or_else(|| {
            panic!(
                "node {}: GET / response missing the LiveView id; body: {body}",
                daemon.node
            )
        });
        let phx_session = extract_phx_attr(&body, "data-phx-session=\"").unwrap_or_else(|| {
            panic!(
                "node {}: GET / response missing data-phx-session",
                daemon.node
            )
        });
        let phx_static = extract_phx_attr(&body, "data-phx-static=\"").unwrap_or_else(|| {
            panic!(
                "node {}: GET / response missing data-phx-static",
                daemon.node
            )
        });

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
                    "node {} WS upgrade to /live/websocket must succeed: {e}",
                    daemon.node
                )
            });

        // Phoenix LiveView channel join. Topic is `lv:<phx_id>` (the
        // LiveView's unique container id from data-phx-main). Payload
        // carries the session and static tokens extracted above, plus
        // the URL the LiveView was originally rendered at -- this is
        // the canonical mount path. We probe the `phx_reply` framing
        // only (status is "ok" on success, "error" on failure).
        let join_topic = format!("lv:{phx_id}");
        let join_msg = format!(
            r#"["lvref","1","{join_topic}","phx_join",{{"url":"https://localhost/","params":{{"_csrf_token":"acceptance"}},"session":"{phx_session}","static":"{phx_static}"}}]"#
        );
        rt.block_on(ws.send_text(&join_msg))
            .unwrap_or_else(|e| panic!("node {} WS phx_join send must succeed: {e}", daemon.node));

        // Read frames until we see the phx_reply for our ref ("1"). LiveView
        // may push presence_diff / other frames first.
        let mut joined_ok = false;
        let mut saw_reply = false;
        for _ in 0..16 {
            let frame = match rt.block_on(ws.read_frame(Duration::from_secs(15))) {
                Ok(f) => f,
                Err(e) => {
                    panic!(
                        "node {} WS read frame failed before phx_reply: {e}",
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
                    "node {} LiveView phx_join did not return ok: {text}",
                    daemon.node
                );
            }
        }
        assert!(
            saw_reply,
            "node {} LiveView channel did not phx_reply within the budget",
            daemon.node,
        );
        assert!(
            joined_ok,
            "node {} LiveView phx_join must succeed",
            daemon.node,
        );
        let _ = rt.block_on(ws.close());
    }
}

/// Mount a LiveView on `daemon`'s HTTPS endpoint and complete the
/// phx_join handshake. Returns the open `WsClient` (channel joined,
/// ready to receive PubSub-driven diffs) along with the
/// `join_ref`/`channel_ref`/`lv:<phx_id>` topic so the caller can
/// send further phx_event messages and correlate replies.
///
/// Mirrors the body of `liveview_mounts_over_https`: GET / for the
/// rendered HTML (extracts data-phx-session / data-phx-static / id) +
/// WS upgrade + phx_join. Used by the cross-node PubSub /
/// Presence tests where two LiveViews must be mounted simultaneously.
///
/// `join_ref` is the first element of the Phoenix channel V2 message
/// 5-tuple; it correlates the per-channel session across reconnects and
/// MUST be present on every later phx_event the test sends.
struct MountedLv {
    ws: tls_client::WsClient,
    join_ref: String,
    topic: String,
}

async fn mount_lv(
    daemon: &harness::DaemonGuard,
    ca_pem: &Path,
    cert: &Path,
    key: &Path,
    join_ref: &str,
) -> MountedLv {
    let port = daemon
        .endpoint_port
        .expect("acceptance-app daemons allocate an endpoint port");
    let resp = get_once(port, ca_pem, cert, key, &daemon.node).await;
    assert_eq!(
        resp.status,
        200,
        "node {} GET / must return 200, got {}: body {:?}",
        daemon.node,
        resp.status,
        resp.body_string()
    );
    let body = resp.body_string();
    let phx_id = extract_phx_id(&body)
        .unwrap_or_else(|| panic!("node {}: GET / missing the LV id", daemon.node));
    let phx_session = extract_phx_attr(&body, "data-phx-session=\"")
        .unwrap_or_else(|| panic!("node {}: GET / missing data-phx-session", daemon.node));
    let phx_static = extract_phx_attr(&body, "data-phx-static=\"")
        .unwrap_or_else(|| panic!("node {}: GET / missing data-phx-static", daemon.node));

    let mut ws = tls_client::ws_connect(port, "/live/websocket", "vsn=2.0.0", ca_pem, cert, key)
        .await
        .unwrap_or_else(|e| panic!("node {} WS upgrade failed: {e}", daemon.node));

    let channel_ref = "1".to_string();
    let topic = format!("lv:{phx_id}");
    let join_msg = format!(
        r#"["{join_ref}","{channel_ref}","{topic}","phx_join",{{"url":"https://localhost/","params":{{"_csrf_token":"acceptance"}},"session":"{phx_session}","static":"{phx_static}"}}]"#
    );
    ws.send_text(&join_msg)
        .await
        .unwrap_or_else(|e| panic!("node {} WS phx_join send failed: {e}", daemon.node));

    // Read frames until phx_reply with status: "ok" lands.
    let mut joined = false;
    for _ in 0..16 {
        let frame = ws
            .read_frame(Duration::from_secs(15))
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "node {} WS read frame failed before phx_reply: {e}",
                    daemon.node
                )
            });
        let text = frame.text();
        if text.contains("\"phx_reply\"") && text.contains(&format!("\"{channel_ref}\"")) {
            if text.contains("\"status\":\"ok\"") {
                joined = true;
                break;
            }
            panic!("node {} LV phx_join did not return ok: {text}", daemon.node);
        }
    }
    assert!(
        joined,
        "node {} LV channel did not phx_reply within the budget",
        daemon.node
    );

    MountedLv {
        ws,
        join_ref: join_ref.to_string(),
        topic,
    }
}

/// Active cross-node delivery gate: poll `ws` for a server frame on `topic`
/// whose text contains `needle`, until `deadline`. Returns `true` the moment
/// such a frame arrives, `false` if the deadline passes first.
///
/// This is the deterministic replacement for a fixed propagation settle: it
/// waits for an ACTUAL delivery on the wire rather than guessing how long the
/// cross-node `DreamAcceptance.PubSub` pg mesh needs to converge. Each
/// `read_frame` carries its own short timeout so a quiet socket still rechecks
/// the outer `deadline` and keeps polling.
async fn await_frame_containing(
    ws: &mut tls_client::WsClient,
    topic: &str,
    needle: &str,
    deadline: std::time::Instant,
) -> bool {
    while std::time::Instant::now() < deadline {
        // A read error is the per-read timeout (socket quiet): ignore it and
        // keep polling until the outer `deadline`.
        if let Ok(frame) = ws.read_frame(Duration::from_secs(5)).await {
            let text = frame.text();
            if text.contains(topic) && text.contains(needle) {
                return true;
            }
        }
    }
    false
}

/// A Phoenix.PubSub broadcast on one node reaches a LiveView on another node.
///
/// Shape: mount a LiveView on n1 AND on n2 (each subscribes to the
/// `acceptance:counter` topic at mount). On n2's WS, send the
/// `phx-click="increment"` phx_event -- the LiveView's
/// `handle_event("increment")` calls `Phoenix.PubSub.broadcast/3` on the
/// cluster pubsub server. The broadcast rides the pg cross-node mesh to
/// every subscribed LiveView, including n1's. n1's `handle_info({:bump,
/// 1})` then updates assigns and pushes a diff frame down its WS.
///
/// Because n1 never sends the increment, its updated counter proves the
/// broadcast crossed the distribution mesh rather than staying on n2.
#[test]
fn pubsub_broadcast_crosses_nodes() {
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

    rt.block_on(async {
        let mut n1 = mount_lv(&cluster.daemons[0], &ca_pem, cert, key, "n1ref").await;
        let mut n2 = mount_lv(&cluster.daemons[1], &ca_pem, cert, key, "n2ref").await;

        // Wait for n2's Presence update on n1 before sending the one-shot
        // PubSub broadcast. Both use the same pg mesh, so this observes real
        // convergence instead of guessing a settle delay.
        let gate_deadline = std::time::Instant::now() + Duration::from_secs(45);
        let mesh_live = await_frame_containing(&mut n1.ws, &n1.topic, "n2@", gate_deadline).await;
        assert!(
            mesh_live,
            "cross-node PubSub mesh (n2 -> n1) did not become live within the \
             handshake budget; the following broadcast would be a \
             permanent miss",
        );

        // Send phx_event "increment" on n2's WS. The Phoenix channel V2
        // event message is `[join_ref, ref, topic, "event", {"type":
        // "click", "event": "increment", "value": {}}]`.
        let event_ref = "2";
        let event_msg = format!(
            r#"["{}","{}","{}","event",{{"type":"click","event":"increment","value":{{}}}}]"#,
            n2.join_ref, event_ref, n2.topic
        );
        n2.ws
            .send_text(&event_msg)
            .await
            .expect("n2 phx_event send");

        // n1 must observe a `diff` frame from the server (the LV's
        // re-render triggered by `handle_info({:bump, 1})`). The diff
        // payload carries the new count -- we look for the literal "1"
        // in a diff frame addressed to n1's topic.
        let mut saw_broadcast = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            let frame = match n1.ws.read_frame(Duration::from_secs(15)).await {
                Ok(f) => f,
                Err(e) => panic!("n1 WS read frame failed: {e}"),
            };
            let text = frame.text();
            // Server-pushed events on a LV channel are `diff` messages
            // shaped as `[null, null, topic, "diff", payload]`. The diff
            // payload contains the changed assigns; for our counter the
            // new value `"1"` appears as a JSON string fragment.
            if text.contains(&n1.topic) && text.contains("\"diff\"") && text.contains("\"1\"") {
                saw_broadcast = true;
                break;
            }
        }
        assert!(
            saw_broadcast,
            "n1 must receive the cross-node PubSub broadcast (count=1 diff) \
             within the budget",
        );
        let _ = n1.ws.close().await;
        let _ = n2.ws.close().await;
    });
}

/// A Phoenix.Presence join on one node reaches another node's LiveView.
///
/// Shape: mount LiveViews on n1 and n3 in sequence. Each LV's
/// `mount/3` calls `Presence.track(self(), @topic, user_id, %{...})`
/// when the WS connects. Presence replicates that membership over
/// Phoenix.PubSub (which rides pg cross-node). When n3's LV connects
/// (second), n1's LV -- already subscribed -- receives a `presence_diff`
/// broadcast, re-renders its present-user roster, and the LV channel
/// pushes the diff frame to n1's WS.
///
/// n1's WebSocket must carry a `diff` containing n3's user ID. This proves the
/// Presence CRDT replicated across the mesh and reached n1's LiveView assigns.
/// The LiveView uses
/// `user-#{node()}-#{System.unique_integer/1}` for the user_id so each
/// node's user is distinguishable in the rendered HTML.
#[test]
fn presence_diff_crosses_nodes() {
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

    rt.block_on(async {
        // Mount n1 first so it is subscribed before n3 joins, then mount n3.
        // No fixed propagation settle between the mounts: unlike a
        // fire-and-forget `Phoenix.PubSub.broadcast`, Presence replication is
        // CRDT-synced over `Phoenix.Tracker`; a later sync reconciles a delta
        // emitted before the peers discover one another. Poll the WebSocket
        // for real delivery rather than sleeping for an estimated interval.
        let mut n1 = mount_lv(&cluster.daemons[0], &ca_pem, cert, key, "n1ref").await;
        let mut n3 = mount_lv(&cluster.daemons[2], &ca_pem, cert, key, "n3ref").await;

        // Cross-node Presence propagation surfaces on n1's WS as a LiveView
        // `diff` frame: the PageLive's `handle_info(%Phoenix.Socket.Broadcast{
        // event: "presence_diff"}, ...)` consumes the broadcast, re-renders
        // the present-user roster, and the channel pushes the diff to the WS.
        // The rendered `<li>` for n3's user contains the n3 user_id -- the LV
        // builds `user-#{node()}-#{integer}` so the node name surfaces in the
        // diff. We look for the `n3@` substring in a frame addressed to n1's
        // topic, proving that n3's `Presence.track` reached n1's LiveView.
        //
        // `await_frame_containing` polls the full outer deadline and tolerates
        // a quiet socket (each per-read timeout just rechecks the deadline and
        // keeps polling). That tolerance is what lets the active wait stand in
        // for the old fixed settle: before n3's presence has reconciled, n1's
        // WS can sit silent for longer than a single read window, and a poll
        // that paniced on the first such gap would never reach convergence.
        let deadline = std::time::Instant::now() + Duration::from_secs(45);
        let saw_diff = await_frame_containing(&mut n1.ws, &n1.topic, "n3@", deadline).await;
        assert!(
            saw_diff,
            "n1 must observe a cross-node presence_diff from n3's mount",
        );
        let _ = n1.ws.close().await;
        let _ = n3.ws.close().await;
    });
}

/// Loading updated code on each node leaves existing LiveView sessions usable.
///
/// This exercises sequential local `code:load_file/1` calls. It does not drive
/// the cluster-wide two-phase code-loading coordinator.
#[test]
fn rolling_reload_keeps_sessions() {
    // The acceptance LiveView's `handle_event("reload_sentinel", ...)` calls
    // `:code.load_file(DreamAcceptance.ReloadSentinel)` on the daemon's node
    // and replies with the sentinel's `version/0` value. The harness mounts a
    // LiveView on n1, drives a rolling sequence of reloads (n1, n2, n3) by
    // sending `reload_sentinel` phx_events to each daemon's LV, and asserts
    // (a) every reload replies `"ok"` and (b) the n1 WS session continues to
    // accept a subsequent "increment" phx_event without disconnect -- proving
    // the LiveView socket survives `code:load_file` on each node in the
    // cluster.
    //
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

    rt.block_on(async {
        // Mount a LV on each node so the rolling reload exercises a real
        // session per node. n1's session is the one we assert survives.
        let mut n1 = mount_lv(&cluster.daemons[0], &ca_pem, cert, key, "n1ref").await;
        let mut n2 = mount_lv(&cluster.daemons[1], &ca_pem, cert, key, "n2ref").await;
        let mut n3 = mount_lv(&cluster.daemons[2], &ca_pem, cert, key, "n3ref").await;

        // Issue `reload_sentinel` phx_event on each node in turn. Each daemon
        // calls `:code.load_file(...)` synchronously in `handle_event` and
        // replies with a `phx_reply` carrying `{reload: "ok", version: ...}`.
        for (idx, lv) in [&mut n1, &mut n2, &mut n3].into_iter().enumerate() {
            let event_ref = format!("reload-{idx}");
            let event_msg = format!(
                r#"["{}","{}","{}","event",{{"type":"click","event":"reload_sentinel","value":{{}}}}]"#,
                lv.join_ref, event_ref, lv.topic
            );
            lv.ws
                .send_text(&event_msg)
                .await
                .expect("rolling reload: phx_event send must succeed");

            let mut reload_ok = false;
            for _ in 0..32 {
                let frame = lv
                    .ws
                    .read_frame(Duration::from_secs(15))
                    .await
                    .unwrap_or_else(|e| {
                        panic!("rolling reload: WS read failed waiting for phx_reply: {e}")
                    });
                let text = frame.text();
                if text.contains("\"phx_reply\"") && text.contains(&event_ref) {
                    assert!(
                        text.contains("\"status\":\"ok\""),
                        "rolling reload: node {} phx_reply must be ok; got: {text}",
                        cluster.daemons[idx].node,
                    );
                    assert!(
                        text.contains("\"reload\":\"ok\""),
                        "rolling reload: node {} reply must carry `reload: ok`; got: {text}",
                        cluster.daemons[idx].node,
                    );
                    reload_ok = true;
                    break;
                }
            }
            assert!(
                reload_ok,
                "rolling reload: node {} did not phx_reply within the budget",
                cluster.daemons[idx].node,
            );
        }

        // Final survival check: n1's WS session must still accept an event +
        // phx_reply after all three rolling reloads. We send "increment" --
        // the increment broadcasts cross-cluster, but for THIS test we only
        // care that n1's WS phx_reply lands ok, proving the WS connection is
        // alive post-reload.
        let event_ref = "post-reload-incr";
        let event_msg = format!(
            r#"["{}","{}","{}","event",{{"type":"click","event":"increment","value":{{}}}}]"#,
            n1.join_ref, event_ref, n1.topic
        );
        n1.ws
            .send_text(&event_msg)
            .await
            .expect("post-reload increment send must succeed");

        let mut saw_reply = false;
        for _ in 0..32 {
            let frame = n1.ws.read_frame(Duration::from_secs(15)).await.unwrap_or_else(|e| {
                panic!("post-reload: n1 WS read failed waiting for phx_reply: {e}")
            });
            let text = frame.text();
            if text.contains("\"phx_reply\"") && text.contains(event_ref) {
                assert!(
                    text.contains("\"status\":\"ok\""),
                    "post-reload: n1 increment phx_reply must be ok; got: {text}",
                );
                saw_reply = true;
                break;
            }
        }
        assert!(
            saw_reply,
            "post-reload: n1 must reply to increment after the rolling reload",
        );

        let _ = n1.ws.close().await;
        let _ = n2.ws.close().await;
        let _ = n3.ws.close().await;
    });
}
