//! Multi-peer unified-pool integration test (v0.5 C3).
//!
//! # What this proves
//!
//! The C3 headline: DREAM maintains N simultaneous peers in ONE unified pool,
//! mixing inbound-accepted and outbound-dialed connections, and drives them all
//! in a single step. Against a real private `epmd` (from the `mise.toml`-pinned
//! OTP) over localhost this asserts:
//!
//! 1. DREAM listens (EPMD-registered, visible) and `accept_loop` folds TWO
//!    inbound erly initiators into the pool, each tagged `PeerDirection::Inbound`.
//! 2. DREAM `connect`s OUT to a third erly peer (an erly acceptor registered in
//!    the same private EPMD), tagged `PeerDirection::Outbound`.
//! 3. The pool holds all THREE simultaneously; `nodes_connected()` lists all
//!    three; `nodes()` lists exactly the peers that negotiated `DFLAG_PUBLISHED`.
//! 4. Each inbound peer routes a SEND into a local DREAM mailbox via one
//!    `poll_all` drive-all step; DREAM routes a SEND out to the outbound peer.
//!
//! Self-skips when `epmd` is absent on PATH (headless CI convention). Run:
//!   cargo test -p dreamvm-node --test multi_peer_pool
//!
//! # OTP reference
//!
//! A node maintains a *set* of connections (`lib/kernel/src/net_kernel.erl`, the
//! `connections` table); `nodes/0` vs `nodes(connected)` enumerate visible vs
//! all. The continuous acceptor loop mirrors `inet_tcp_dist.erl` `accept_loop/2`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::{DreamNode, PeerDirection};
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;
use erly_erldist_tokio::{
    AcceptOptions, AsyncAdapter, ConnectOptions, DFlag, DFlags, DistMessage, HandshakeIdentity,
    HandshakeRole, bind, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

use common::{EpmdGuard, epmd_available, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c3poolcookie";

/// An initiator identity that *also* advertises `DFLAG_PUBLISHED`, so the
/// negotiated flags include `Published` and the peer shows up in `nodes/0`.
fn published_initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = DFlags::from_bits(initiator_dflags().bits() | DFlag::Published.bits());
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, dflags)
}

fn hidden_initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
}

#[tokio::test]
async fn dream_holds_two_inbound_and_one_outbound_peer_in_one_pool() {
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

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // A local process that will receive the inbound SENDs.
    let local_target = proc_table.spawn(SpawnOpts::default());

    // --- DREAM hub: visible, listening, EPMD-registered. ---
    // Literal IPv4 host so initiator `@host` resolution matches the 127.0.0.1
    // bind (the IPv6 gotcha documented in the C2 acceptor test).
    let mut node = DreamNode::with_epmd(
        "dream_hub@127.0.0.1",
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM hub must listen + register with EPMD");

    // --- Two inbound erly initiators dial DREAM via EPMD discovery. ---
    // One advertises Published (visible in nodes/0), one hidden.
    let inbound_pub = spawn_initiator(
        published_initiator_identity("peer_in_pub@127.0.0.1"),
        "dream_hub@127.0.0.1",
        epmd_addr,
    );
    let inbound_hidden = spawn_initiator(
        hidden_initiator_identity("peer_in_hidden@127.0.0.1"),
        "dream_hub@127.0.0.1",
        epmd_addr,
    );

    // DREAM accepts BOTH inbound peers into the unified pool (loop, not one-shot).
    let accepted = node
        .accept_loop(Some(2), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must fold both inbound peers");
    assert_eq!(accepted.len(), 2, "two inbound peers must be accepted");

    let mut peer_in_pub = inbound_pub.await.expect("inbound pub initiator task");
    let mut peer_in_hidden = inbound_hidden.await.expect("inbound hidden initiator task");

    // Both are in the pool, tagged Inbound.
    assert_eq!(
        node.peer_direction("peer_in_pub@127.0.0.1"),
        Some(PeerDirection::Inbound)
    );
    assert_eq!(
        node.peer_direction("peer_in_hidden@127.0.0.1"),
        Some(PeerDirection::Inbound)
    );

    // --- An erly acceptor that DREAM dials OUT to. ---
    let out_id = HandshakeIdentity::new(
        NodeName::parse("peer_out@127.0.0.1").unwrap(),
        1,
        HandshakeRole::Acceptor,
        // Published so the negotiated flags include it -> visible in nodes/0.
        DFlags::from_bits(initiator_dflags().bits() | DFlag::Published.bits()),
    );
    let mut out_listener = bind(
        &out_id,
        COOKIE,
        "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        AcceptOptions {
            epmd_address: epmd_addr,
            ..AcceptOptions::default()
        },
    )
    .await
    .expect("erly outbound peer must bind + register with EPMD");

    // DREAM dials out; the erly peer accepts concurrently.
    let out_accept = tokio::spawn(async move {
        out_listener
            .accept()
            .await
            .expect("erly outbound peer must accept DREAM's dial")
    });
    node.connect("peer_out@127.0.0.1")
        .await
        .expect("DREAM must dial the outbound peer via EPMD");
    let mut peer_out_conn = out_accept.await.expect("outbound accept task");

    assert_eq!(
        node.peer_direction("peer_out@127.0.0.1"),
        Some(PeerDirection::Outbound)
    );

    // --- All THREE peers are held simultaneously in the unified pool. ---
    assert_eq!(node.connection_count(), 3, "pool holds all three peers");
    let mut all = node.nodes_connected();
    all.sort();
    assert_eq!(
        all,
        vec![
            "peer_in_hidden@127.0.0.1".to_string(),
            "peer_in_pub@127.0.0.1".to_string(),
            "peer_out@127.0.0.1".to_string(),
        ],
        "nodes(connected) must list all three peers regardless of direction/visibility"
    );

    // nodes/0 lists only the published (visible) peers.
    let mut visible = node.nodes();
    visible.sort();
    assert_eq!(
        visible,
        vec![
            "peer_in_pub@127.0.0.1".to_string(),
            "peer_out@127.0.0.1".to_string(),
        ],
        "nodes/0 must list exactly the peers that negotiated DFLAG_PUBLISHED"
    );

    // --- Route a message FROM each inbound peer into a local mailbox. ---
    for peer in [&mut peer_in_pub, &mut peer_in_hidden] {
        peer.send(DistMessage::Send {
            to: local_target.clone(),
            message: EtfTerm::Integer(7),
            trace_token: None,
        })
        .await
        .expect("inbound initiator SEND must flush");
    }

    // One drive-all-peers step routes both inbound SENDs (poll until delivered).
    // Chunk-3b: poll_all pushes to inbox; drain+apply delivers to proc_table.
    let (tx, rx) = DistInbox::new();
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += node
            .poll_all(&tx)
            .await
            .expect("poll_all must drive every peer in the pool");
        apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
        if routed >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        routed, 2,
        "both inbound SENDs must route via the one poll_all"
    );
    assert_eq!(
        proc_table
            .get(&local_target)
            .expect("local target alive")
            .mailbox
            .len(),
        2,
        "both inbound messages must land in the local mailbox"
    );

    // --- Route a message TO the outbound peer and confirm it arrives. ---
    // Routing only keys on the target's node name; the creation word is
    // irrelevant to which pool connection the SEND flushes over.
    let out_target = erly_symbols::Pid::new("peer_out@127.0.0.1".parse().unwrap(), 99, 0, 1);
    node.send(
        &out_target,
        &dreamvm_term::Term(dreamvm_term::Repr::Int(42)),
        None,
        None,
    )
    .await
    .expect("DREAM must send to the outbound peer");

    let mut got_outbound = false;
    for _ in 0..50 {
        for ev in peer_out_conn.poll().await.expect("poll outbound peer") {
            if let erly_erldist_tokio::DistEvent::Message(msg) = ev
                && matches!(msg.as_ref(), DistMessage::Send { .. })
            {
                got_outbound = true;
            }
        }
        if got_outbound {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(got_outbound, "the outbound peer must receive DREAM's SEND");

    // Clean teardown: close both the erly-side connections and DREAM's pool
    // peers, and stop listening, so the sockets are released promptly.
    let _ = peer_in_pub.close().await;
    let _ = peer_in_hidden.close().await;
    let _ = peer_out_conn.close().await;
    node.disconnect("peer_in_pub@127.0.0.1").await;
    node.disconnect("peer_in_hidden@127.0.0.1").await;
    node.disconnect("peer_out@127.0.0.1").await;
    node.stop_listening();
}

/// Spawn an erly initiator that discovers DREAM via EPMD and completes the
/// initiator-side handshake, returning the established connection.
fn spawn_initiator(
    id: HandshakeIdentity,
    target: &str,
    epmd_addr: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
    let target = target.to_string();
    tokio::spawn(async move {
        let peer = NodeName::parse(&target).unwrap();
        let options = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and handshake")
    })
}
