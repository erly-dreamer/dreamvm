//! Drain-listener integration test: `DreamNode::close_dist_listener`.
//!
//! # What this proves
//!
//! `close_dist_listener` is the drain pre-step: it stops accepting new inbound
//! connections (closes the listener + EPMD registration) while keeping existing
//! peer connections in the pool alive.
//!
//! 1. After `listen`, the node is registered with EPMD and `is_listening()`
//!    is true.
//! 2. After `close_dist_listener`:
//!    a. `is_listening()` is false.
//!    b. EPMD deregisters the node (port_please returns NotFound within ~1 s).
//!    c. A new erly initiator attempting to connect fails (EPMD lookup fails).
//! 3. A peer that was accepted BEFORE the drain step stays in the pool --
//!    `nodes_connected()` still lists it.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test drain_listener
//!
//! # OTP correspondence
//!
//! During a node drain the dist acceptor is stopped before the -shutdown_time
//! grace period so new peers cannot connect while existing dist traffic drains.
//! This mirrors `net_kernel:do_terminate/2` -> `stop_dist/1` closing its acceptor
//! process in OTP.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use erly_epmd_tokio::PortResponse;
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_symbols::NodeName;

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "drainlistcookie";

/// After `close_dist_listener`:
/// - `is_listening()` is false and EPMD has deregistered the node.
/// - A new connect attempt errors because EPMD returns NotFound.
/// - A pre-drain peer remains in `nodes_connected()`.
#[tokio::test]
async fn close_dist_listener_refuses_new_connections_existing_pool_intact() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_drain@127.0.0.1";
    let short_name = "dream_drain";

    let mut node = DreamNode::with_epmd(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        atom_table,
        daemon.addr(),
    )
    .expect("valid node name")
    .with_visibility(true);

    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");
    assert!(node.is_listening(), "node is listening after listen()");
    let retained_identity = node.identity_domain().clone();
    let live_identity = retained_identity.wire_identity();
    assert_eq!(live_identity.node().as_str(), node_name);
    assert_ne!(live_identity.creation(), 0);

    // -----------------------------------------------------------------------
    // Establish one peer BEFORE the drain step.
    // -----------------------------------------------------------------------
    // Detach the acceptor so the handshake runs off-task (off-tick C8 pattern).
    let acceptor = node
        .detach_acceptor()
        .expect("acceptor must be present after listen");

    // Spawn the initiator concurrently with the accept.
    let conn_task = tokio::spawn(async move {
        let id = initiator_identity("peer_pre_drain@127.0.0.1");
        let peer = NodeName::parse("dream_drain@127.0.0.1").unwrap();
        let opts = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &opts).await
    });

    // Drive the acceptor to completion (returns the acceptor + result).
    let (acceptor, accept_result) = acceptor.accept().await;
    node.reattach_acceptor(acceptor)
        .expect("acceptor returns to its source node");

    let (peer_name, peer_conn) = accept_result.expect("pre-drain accept must succeed");
    assert_eq!(peer_name.as_str(), "peer_pre_drain@127.0.0.1");

    // Fold the peer into the pool.
    node.register_inbound_peer(peer_name.clone(), peer_conn)
        .await
        .expect("register_inbound_peer must succeed");

    // Both sides connected.
    let _initiator_conn = conn_task.await.expect("initiator task must not panic");

    // Pre-drain: peer is in pool.
    assert!(
        node.nodes_connected()
            .contains(&NodeName::parse("peer_pre_drain@127.0.0.1").unwrap()),
        "pre-drain peer must be in nodes_connected()"
    );

    // -----------------------------------------------------------------------
    // THE DRAIN STEP
    // -----------------------------------------------------------------------
    node.close_dist_listener();

    // -----------------------------------------------------------------------
    // Post-drain assertions
    // -----------------------------------------------------------------------

    // 1. is_listening() is false.
    assert!(
        !node.is_listening(),
        "is_listening() must be false after close_dist_listener()"
    );
    assert_eq!(
        retained_identity.wire_identity(),
        live_identity,
        "listener-only close must not reset the active incarnation"
    );

    // 2. EPMD deregisters the node within ~1 s.
    let client = daemon.client();
    let mut deregistered = false;
    for _ in 0..50 {
        match client.port_please(short_name).await {
            Ok(PortResponse::NotFound { .. }) => {
                deregistered = true;
                break;
            }
            _ => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    assert!(
        deregistered,
        "EPMD must deregister the node after close_dist_listener()"
    );

    // 3. A new connect attempt fails -- EPMD returns NotFound, so the
    //    erly initiator's port_please errors before even reaching our TCP port.
    let epmd_addr2 = daemon.addr();
    let new_connect = tokio::spawn(async move {
        let id = initiator_identity("peer_post_drain@127.0.0.1");
        let peer = NodeName::parse("dream_drain@127.0.0.1").unwrap();
        let opts = ConnectOptions {
            epmd_address: epmd_addr2,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &opts).await
    });
    assert!(
        new_connect.await.expect("task must not panic").is_err(),
        "new connection after close_dist_listener must fail (EPMD returns NotFound)"
    );

    // 4. Pre-drain peer is still in the pool.
    assert!(
        node.nodes_connected()
            .contains(&NodeName::parse("peer_pre_drain@127.0.0.1").unwrap()),
        "pre-drain peer must remain in nodes_connected() after close_dist_listener()"
    );
    assert!(matches!(
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await,
        Err(dreamvm_node::NodeCoordError::ListenerRebindWithActivePeers { connected_peers: 1 })
    ));
    assert_eq!(
        retained_identity.wire_identity(),
        live_identity,
        "a rejected re-listen cannot rebind the live peer incarnation"
    );

    drop(node);
    assert_eq!(
        retained_identity.wire_identity(),
        live_identity,
        "abrupt standalone teardown freezes the final distributed snapshot"
    );
    assert!(matches!(
        retained_identity.begin_distribution_incarnation(),
        Err(dreamvm_term::VmIdentityLifecycleError::Terminal)
    ));
}
