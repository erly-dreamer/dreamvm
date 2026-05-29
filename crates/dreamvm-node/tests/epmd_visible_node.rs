//! Visible-node EPMD integration test for the node coordinator (v0.5 C2).
//!
//! # What this proves
//!
//! `DreamNode::listen` makes DREAM discoverable: it binds a distribution
//! listener via a `DistServer` acceptor and registers the node name with EPMD
//! (`ALIVE2_REQ`), holding the registration for the node's lifetime. Against a
//! real private `epmd` (from the `mise.toml`-pinned OTP) this asserts:
//!
//! 1. After `listen`, a `port_please` for DREAM's name resolves the registered
//!    listen port (peer discovery works), and `is_published` reflects the
//!    configured visibility.
//! 2. A full peer-discovers-then-connects round-trip: an erly initiator does the
//!    EPMD lookup, connects, and `DreamNode::accept_one` completes the acceptor
//!    handshake -- the coordinator-level "peer pings DREAM and connects" path.
//! 3. `stop_listening` deregisters the node (the held registration drops).
//!
//! Self-skips when `epmd` is absent on PATH. Run directly:
//!   cargo test -p dreamvm-node --test epmd_visible_node
//!
//! # OTP reference
//!
//! EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).
//! Acceptor handshake: `lib/kernel/src/dist_util.erl:202`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use erly_epmd_tokio::PortResponse;
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_symbols::NodeName;

mod common;
use common::{EpmdGuard, epmd_available, free_port, initiator_identity};

const COOKIE: &str = "nodeepmdc2";

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `DreamNode::listen` registers a visible node with EPMD; `port_please`
/// resolves the registered port, and `stop_listening` deregisters it.
#[tokio::test]
async fn listen_registers_visible_node_and_stop_deregisters() {
    if !epmd_available() {
        return;
    }
    let epmd_port = free_port();
    let daemon = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_node_c2@localhost";
    let short_name = "dream_node_c2";

    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, daemon.addr())
        .expect("valid node name")
        .with_visibility(true);
    assert!(
        node.is_published(),
        "with_visibility(true) must set published"
    );
    assert!(!node.is_listening(), "no listener before listen()");

    let port = node
        .listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen + EPMD registration must succeed");
    assert!(node.is_listening());
    assert_eq!(node.listen_port(), Some(port));

    let client = daemon.client();
    match client
        .port_please(short_name)
        .await
        .expect("port_please must not error")
    {
        PortResponse::Found(reg) => {
            assert_eq!(
                reg.port, port,
                "EPMD must return the registered listen port"
            );
            assert_eq!(reg.name, short_name);
        }
        PortResponse::NotFound { .. } => {
            panic!("DREAM must be discoverable via port_please after listen()");
        }
    }

    // stop_listening drops the held registration -> EPMD deregisters.
    node.stop_listening();
    assert!(!node.is_listening());
    let mut gone = false;
    for _ in 0..50 {
        if let Ok(PortResponse::NotFound { .. }) = client.port_please(short_name).await {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "stop_listening must deregister DREAM from EPMD");
}

/// Full round-trip: a peer discovers DREAM via EPMD, connects, and the
/// coordinator's `accept_one` completes the acceptor handshake.
#[tokio::test]
async fn peer_discovers_and_node_accepts() {
    if !epmd_available() {
        return;
    }
    let epmd_port = free_port();
    let daemon = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    // Literal IPv4 host so the initiator's `@host` resolution matches the
    // acceptor's `127.0.0.1` bind (see the distribution test for the IPv6 gotcha).
    let node_name = "dream_node_acc@127.0.0.1";

    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, daemon.addr())
        .expect("valid node name")
        .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_node_c2@127.0.0.1");
        let peer = NodeName::parse("dream_node_acc@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and handshake")
    });

    let node_key = node
        .accept_one()
        .await
        .expect("coordinator accept_one must complete the handshake");
    assert_eq!(node_key, "peer_node_c2@127.0.0.1");

    let peer_conn = initiator.await.expect("initiator task must not panic");
    let _ = peer_conn.close().await;
}

/// v0.5 C4b: `DreamNode::listen` adopts the EPMD-assigned creation, and a peer
/// connecting to DREAM observes it as the acceptor's creation on the wire.
///
/// EPMD hands back a fresh creation in the `ALIVE2_X_RESP` on every
/// registration. erly's `bind` adopts that value into the acceptor's handshake
/// identity, so the creation a peer embeds in pids/refs minted for THIS node
/// reflects the current incarnation (not the `1` placeholder C2 advertised). We
/// assert both the node-side accessor (`node_creation()`) and the wire-observed
/// value (the erly initiator's `peer().creation` after the handshake).
///
/// OTP analogue: `net_kernel:set_node(Node, Creation)` after
/// `erl_epmd:register_node/3` (`lib/kernel/src/net_kernel.erl`); the creation is
/// advertised in `send_challenge` (`lib/kernel/src/dist_util.erl`).
#[tokio::test]
async fn listen_adopts_epmd_creation_observed_by_peer() {
    if !epmd_available() {
        return;
    }
    let epmd_port = free_port();
    let daemon = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_node_c4b@127.0.0.1";

    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, daemon.addr())
        .expect("valid node name")
        .with_visibility(true);

    // Before listen: a non-distributed node reports creation 0 (OTP's
    // nonode@nohost convention).
    assert_eq!(
        node.node_creation(),
        0,
        "node_creation must be 0 before EPMD registration"
    );

    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let assigned = node.node_creation();
    assert_ne!(
        assigned, 0,
        "after listen the node must adopt the EPMD-assigned (non-zero) creation"
    );
    assert_ne!(
        assigned, 1,
        "the adopted creation must not be the C2 placeholder"
    );

    // A peer connecting to DREAM must observe DREAM's adopted creation as the
    // acceptor's creation on the wire -- the value it would stamp into any pid
    // or ref it mints that references this node.
    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_node_c4b@127.0.0.1");
        let peer = NodeName::parse("dream_node_c4b@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and handshake")
    });

    let node_key = node
        .accept_one()
        .await
        .expect("coordinator accept_one must complete the handshake");
    assert_eq!(node_key, "peer_node_c4b@127.0.0.1");

    let peer_conn = initiator.await.expect("initiator task must not panic");
    assert_eq!(
        peer_conn.peer().creation,
        assigned,
        "peer must observe DREAM's EPMD-assigned creation on the wire, \
         not the placeholder"
    );
    let _ = peer_conn.close().await;
}
