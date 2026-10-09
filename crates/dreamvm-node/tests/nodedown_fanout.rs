//! Peer-disconnect (nodedown) fan-out integration test (v0.5 C4).
//!
//! # What this proves
//!
//! When a remote peer disconnects, the typed distribution inbox retains the
//! exact link, monitor, cause, and peer identity in its node-down event before
//! scheduler-owned application. A real private `epmd` supplies the connection.
//!
//! Scheduler-owned application turns this snapshot into link exits, monitor
//! downs, and node-observer messages. This test checks the inbound source.
//!
//! The peer is dropped by closing the erly initiator's socket (EOF ->
//! `NodeDownReason::ConnectionClosed` -> `noconnection`).
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test nodedown_fanout
//!
//! # OTP reference
//!
//! `erts/emulator/beam/dist.c::erts_do_net_exits`: on connection loss, delivers
//! a link-propagated EXIT (reason `am_noconnection`) to each local linker and a
//! local `{'DOWN', _, _, _, noconnection}` to each local origin monitor.
//! `lib/kernel/src/net_kernel.erl`: `{nodedown, Node}` to each `monitor_nodes`
//! subscriber.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_resources::DistInbox;
use dreamvm_resources::{
    DistEvent as DreamDistEvent, DistInboxNodeDownCause, DistMonitorObject, DistMonitorRecipient,
};
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c4nodedowncookie";
const PEER: &str = "dead_peer@127.0.0.1";
const HUB: &str = "dream_c4nd@127.0.0.1";

#[tokio::test]
async fn peer_disconnect_fans_out_noconnection_and_nodedown() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());
    let identity_domain = VmIdentityDomain::new();

    // Local processes: one linked across the peer, one monitoring across it, one
    // subscribed to node events.
    let linker = identity_domain
        .mint_pid(1, 0)
        .expect("mint selected linker");
    let watcher = identity_domain
        .mint_pid(2, 0)
        .expect("mint selected monitor owner");

    // DREAM hub: listening + EPMD-registered.
    // The hub is a normal (VISIBLE) node: it must advertise DFLAG_PUBLISHED so
    // that the peer (which publishes via `initiator_dflags()`) negotiates as
    // visible. A plain `monitor_nodes(true)` subscriber is VISIBLE-only (OTP's
    // `node_type` default, `dreamvm_process::NodeTypeOpt::admits`), so it only
    // receives a visible peer's nodedown -- both sides must publish.
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(HUB).unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        identity_domain.clone(),
        dreamvm_port::PortIdGenerator::new(),
    )
    .expect("valid node name")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM hub must listen + register with EPMD");

    // The peer dials in.
    let peer_task = spawn_initiator(PEER, HUB, epmd_addr);
    let accepted = node
        .accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must accept the peer");
    assert_eq!(accepted, vec![NodeName::parse(PEER).unwrap()]);
    let mut peer_conn = peer_task.await.expect("initiator task");
    let original_epoch = identity_domain
        .connected_node_epoch(&erly_symbols::Atom::known(PEER))
        .expect("the accepted peer has a published connection epoch");

    // A remote pid on the peer.
    let remote_pid = DreamPid::external(ErlPid::new(PEER.parse().unwrap(), 100, 0, 1));

    // --- Establish a LINK from the remote pid to our local `linker`. ---
    // The peer sends DOP_LINK; one poll_all records it in the connection's
    // dist_links table (and queues a Signal::Link to the local linker).
    peer_conn
        .send(DistMessage::Link {
            from: remote_pid.to_erly(),
            to: linker.to_erly(),
        })
        .await
        .expect("LINK must flush");

    // --- Establish a LOCAL monitor: our `watcher` monitors the remote pid. ---
    // Record it on the connection (the outbound monitor/2 dist BIF surface drives
    // this; here we wire the connection-level state directly).
    let monitor_ref = identity_domain
        .mint_ref([7, 0, 0])
        .expect("valid local monitor ref");
    assert!(
        node.record_local_monitor(
            &NodeName::parse(PEER).unwrap(),
            monitor_ref.clone(),
            watcher.clone(),
            remote_pid.clone()
        ),
        "the peer must be in the pool so the local monitor is recorded"
    );

    // poll_all retains the inbound link in the typed distribution inbox.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain.clone());

    // Drive one poll_all so the inbound LINK is recorded before we drop the peer.
    node.poll_all(&tx)
        .await
        .expect("poll_all must route the inbound LINK");
    {
        let mut saw_link = false;
        while let Some(event) = rx.take_front() {
            if let DreamDistEvent::Link { to, from } = event {
                assert_eq!(to, linker);
                assert_eq!(from, remote_pid);
                saw_link = true;
            }
        }
        assert!(saw_link, "selected FIFO must retain the inbound link");
    }

    // --- Drop the peer: close the erly initiator's socket (EOF). ---
    peer_conn.close().await.expect("peer close");

    // Drive poll_all until DREAM observes the close and runs the fan-out.
    let mut dropped = false;
    let mut saw_nodedown = false;
    for _ in 0..100 {
        node.poll_all(&tx).await.expect("poll_all must not error");
        while let Some(event) = rx.take_front() {
            if let DreamDistEvent::NodeDown {
                connection_epoch,
                node,
                cause,
                is_hidden,
                notify_node_observers,
                link_pairs,
                local_monitors,
            } = event
            {
                assert_eq!(connection_epoch.as_ref(), Some(&original_epoch));
                assert_eq!(node, NodeName::parse(PEER).unwrap());
                assert_eq!(cause, DistInboxNodeDownCause::ConnectionClosed);
                assert!(!is_hidden, "the published peer must remain visible");
                assert!(notify_node_observers);
                assert_eq!(
                    link_pairs,
                    vec![(linker.clone(), remote_pid.clone())],
                    "selected node-down must retain the exact live link"
                );
                assert_eq!(local_monitors.len(), 1);
                let (recipient, ref_, object) = &local_monitors[0];
                assert_eq!(
                    recipient,
                    &DistMonitorRecipient::Process(watcher.clone()),
                    "selected node-down must retain the monitor owner"
                );
                assert_eq!(ref_, &monitor_ref);
                assert_eq!(object, &DistMonitorObject::Pid(remote_pid.clone()));
                saw_nodedown = true;
            }
        }
        if !node.is_connected(&NodeName::parse(PEER).unwrap()) {
            dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(dropped, "DREAM must detect the peer's disconnect");
    assert!(
        saw_nodedown,
        "selected FIFO must retain the connection-loss snapshot"
    );

    node.stop_listening();
}

fn spawn_initiator(
    node: &str,
    target: &str,
    epmd_addr: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
    let id = {
        let name = NodeName::parse(node).expect("valid initiator node name");
        HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
    };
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
