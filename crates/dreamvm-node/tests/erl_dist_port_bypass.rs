//! ERL_DIST_PORT no-EPMD bypass integration test (task #108).
//!
//! # What this proves
//!
//! When `with_erl_dist_port(Some(port))` is set on both nodes:
//!
//! 1. `listen` binds on the given address WITHOUT registering with EPMD.
//! 2. `connect` dials the peer directly at `peer_host:erl_dist_port`, bypassing
//!    the EPMD `port_please` lookup entirely.
//! 3. Two DREAM nodes connect to each other -- the full round-trip with no
//!    EPMD process running anywhere.
//!
//! Because no EPMD is involved, the main test runs unconditionally (unlike the
//! `epmd_visible_node` tests that skip when `epmd` is absent on PATH).
//!
//! # OTP citation
//!
//! `lib/kernel/src/net_kernel.erl::start_protos_no_epmd/1` (OTP 23+): when
//! `ERL_DIST_PORT` is set in the environment, `net_kernel` calls the dist
//! module's `listen/2` without following up with `erl_epmd:register_node/2`,
//! and `setup_connection/3` uses the pre-computed `{Ip, ErlDistPort}` pair
//! rather than resolving the remote node's port via EPMD.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_resources::DistInbox;

const COOKIE: &str = "erldistportbypass";

/// Two DREAM nodes connect to each other using ERL_DIST_PORT fixed-port mode,
/// with no EPMD process running.
///
/// Node A listens on an OS-assigned ephemeral port (no EPMD registration). We
/// read back the actual bound port from `listen()` and configure Node B to use
/// that same port as its `erl_dist_port`, so B dials A directly without any
/// EPMD lookup.
#[tokio::test]
async fn two_dream_nodes_connect_without_epmd() {
    let atom_table_a = Arc::new(AtomTable::default());
    let atom_table_b = Arc::new(AtomTable::default());

    // ----- Node A: listen on an ephemeral port, no EPMD -----
    // We set erl_dist_port to Some(0) here to activate the no-EPMD bind path;
    // passing port 0 in the listen address lets the OS assign the actual port.
    // IPv4 literal in the node name so the host-in-node-name resolves correctly
    // when Node B connects (the IPv6 gotcha documented in the C2 acceptor tests).
    let mut node_a = DreamNode::with_epmd(
        "dream_a@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table_a),
        // epmd_addr is not used in ERL_DIST_PORT mode; placeholder is fine.
        "127.0.0.1:4369".parse().unwrap(),
    )
    .expect("valid node name")
    .with_visibility(true)
    // Set erl_dist_port to activate the no-EPMD path; the actual port is
    // determined by the OS when we pass 0 in the listen address below.
    .with_erl_dist_port(Some(0));

    // listen on port 0 -> OS assigns an ephemeral port, no EPMD registration.
    let actual_port = node_a
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .expect("node A must bind without EPMD (erl_dist_port mode)");

    assert_ne!(actual_port, 0, "OS must assign a non-zero ephemeral port");

    // ----- Node B: connect to node A directly (no EPMD) -----
    // Node B uses the actual port node A bound on.  In ERL_DIST_PORT mode
    // `connect` resolves `dream_a@127.0.0.1` to `127.0.0.1:actual_port` and
    // calls `connect_peer_at` directly, bypassing the EPMD lookup.
    let mut node_b = DreamNode::with_epmd(
        "dream_b@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table_b),
        "127.0.0.1:4369".parse().unwrap(),
    )
    .expect("valid node name")
    .with_visibility(true)
    .with_erl_dist_port(Some(actual_port));

    // The dist handshake requires both sides to be active simultaneously:
    // B dials while A runs its acceptor handshake.  Run B's connect on a
    // separate task so A can `accept_one` concurrently.
    let b_connect = tokio::spawn(async move {
        node_b
            .connect("dream_a@127.0.0.1")
            .await
            .expect("node B must connect to node A directly without EPMD");
        node_b
    });

    // Node A accepts the inbound connection from B while B is completing its
    // side of the handshake on the spawned task.
    let accepted = node_a
        .accept_one()
        .await
        .expect("node A must accept node B's connection");
    assert_eq!(
        accepted, "dream_b@127.0.0.1",
        "node A must accept exactly node B"
    );

    // Collect node B back from the spawned task.
    let mut node_b = b_connect.await.expect("node B connect task must not panic");

    // Both pools now have one peer.
    assert_eq!(
        node_a.connection_count(),
        1,
        "node A must have one peer (node B)"
    );
    assert_eq!(
        node_b.connection_count(),
        1,
        "node B must have one peer (node A)"
    );

    // Poll once from each side to confirm the connection is alive and no
    // errors surface (the net-tick machinery fires here on a quiet link).
    let (tx, _rx) = DistInbox::new();
    node_a
        .poll_all(&tx)
        .await
        .expect("node A poll_all must not error after ERL_DIST_PORT connection");
    node_b
        .poll_all(&tx)
        .await
        .expect("node B poll_all must not error after ERL_DIST_PORT connection");
}

/// Regression: the EPMD path is not broken when ERL_DIST_PORT is NOT set.
/// Two DreamNodes connect via the standard EPMD path (same as the existing
/// `epmd_visible_node` tests). Self-skips when `epmd` is absent.
#[tokio::test]
async fn epmd_path_not_regressed_without_erl_dist_port() {
    use dreamvm_test_epmd::{EpmdGuard, epmd_available};

    if !epmd_available() {
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };
    let epmd_addr = daemon.addr();

    let atom_table_a = Arc::new(AtomTable::default());
    let atom_table_b = Arc::new(AtomTable::default());

    // Node A: EPMD-registered (standard mode, no with_erl_dist_port call).
    let mut node_a = DreamNode::with_epmd(
        "dream_epmd_reg_a@127.0.0.1",
        "epmdregr",
        Arc::clone(&atom_table_a),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);

    node_a
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .expect("node A must register with EPMD and listen");

    // Node B: also standard; dials A via EPMD.
    let mut node_b = DreamNode::with_epmd(
        "dream_epmd_reg_b@127.0.0.1",
        "epmdregr",
        Arc::clone(&atom_table_b),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);

    let b_connect = tokio::spawn(async move {
        node_b
            .connect("dream_epmd_reg_a@127.0.0.1")
            .await
            .expect("node B must discover A via EPMD and connect");
        node_b
    });

    let accepted = node_a
        .accept_one()
        .await
        .expect("node A must accept B via EPMD path");
    assert_eq!(
        accepted, "dream_epmd_reg_b@127.0.0.1",
        "EPMD path must still work when ERL_DIST_PORT is not set"
    );

    let node_b = b_connect.await.expect("node B connect task must not panic");

    assert_eq!(node_a.connection_count(), 1);
    assert_eq!(node_b.connection_count(), 1);
}
