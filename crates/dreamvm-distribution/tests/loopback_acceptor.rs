//! Loopback acceptor integration test (v0.5 C1).
//!
//! # What this proves
//!
//! A real distribution handshake round-trip over localhost where DREAM runs the
//! *receiver* side: `DistServer` binds a listener and completes the acceptor
//! handshake against an initiator (driven via the erly `connect_at` client
//! path, which is the same initiator state machine `DistClient::connect` uses,
//! minus the EPMD port lookup). After the handshake completes, a `DOP_SEND`
//! control message sent by the initiator is routed by `DistServer::poll_all`
//! into a local process mailbox -- proving an accepted peer reuses the exact
//! `router::route_message` inbound path that outbound-initiated peers use.
//!
//! This is the C1 analogue of `live_node.rs`: instead of DREAM dialing OTP, an
//! initiator dials DREAM. Both ends are in-process here (no EPMD, no external
//! `erl`), so the test runs everywhere and is not gated behind an env var.
//!
//! # OTP reference
//!
//! The acceptor handshake mirrors `lib/kernel/src/dist_util.erl:202`
//! (`handshake_other_started/1`): recv_name -> send_status -> send_challenge ->
//! validate the reply digest against the cookie -> send_challenge_ack. A
//! cookie mismatch fails the digest check (`gen_digest`, `dist_util.erl:546`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;
use dreamvm_process::{ProcessTable, SpawnOpts};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DFlag, DistMessage, HandshakeIdentity, HandshakeRole, connect_at,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

const COOKIE: &str = "loopbackcookie";

/// Build the initiator-side identity used by the erly client to dial DREAM.
fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = erly_erldist_tokio::DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::V4Nc.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits(),
    );
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, dflags)
}

/// Full loopback: DREAM accepts an inbound handshake, then routes a SEND.
#[tokio::test]
async fn dream_accepts_inbound_handshake_and_routes_send() {
    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // A live local process to receive the inbound SEND.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // DREAM acceptor: hidden node (C1 default), ephemeral port.
    let mut server = DistServer::new("dream_acc@localhost", COOKIE, Arc::clone(&atom_table))
        .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.listen_port())
        .parse()
        .unwrap();

    // Drive the initiator concurrently with the acceptor handshake.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer@localhost");
        let peer = NodeName::parse("dream_acc@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");

    assert!(
        server.is_connected(&node_key),
        "server must hold the accepted peer connection"
    );
    assert_eq!(server.connection_count(), 1);

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // The initiator sends a SEND control message addressed to the local pid.
    peer_conn
        .send(DistMessage::Send {
            to: target_pid.clone(),
            message: EtfTerm::Integer(4242),
            trace_token: None,
        })
        .await
        .expect("initiator SEND must flush");

    // Poll the accepted peer until the SEND is routed (TCP delivery is async).
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(routed, 1, "the inbound SEND must route exactly once");
    let proc = proc_table
        .get(&target_pid)
        .expect("target process still alive");
    assert_eq!(
        proc.mailbox.len(),
        1,
        "the routed SEND must land in the target mailbox"
    );

    let _ = peer_conn.close().await;
}

/// A peer presenting the wrong cookie fails the acceptor-side digest check.
#[tokio::test]
async fn dream_rejects_bad_cookie_peer() {
    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::new("dream_acc2@localhost", COOKIE, Arc::clone(&atom_table))
        .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.listen_port())
        .parse()
        .unwrap();

    // Initiator dials with a DIFFERENT cookie.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer2@localhost");
        let peer = NodeName::parse("dream_acc2@localhost").unwrap();
        connect_at(addr, &id, &peer, "wrongcookie", &ConnectOptions::default()).await
    });

    // The acceptor must reject the bad-cookie peer (digest validation fails)
    // rather than recording a connection.
    let result = server
        .accept_one_with_timeout(&mut listener, Duration::from_secs(5))
        .await;

    let _ = initiator.await;

    assert!(
        result.is_err(),
        "a bad-cookie peer must fail the acceptor handshake, got {result:?}"
    );
    assert_eq!(
        server.connection_count(),
        0,
        "no connection may be recorded for a rejected peer"
    );
}
