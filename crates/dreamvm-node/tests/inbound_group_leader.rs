//! Real distribution coverage for inbound `DOP_GROUP_LEADER`.
//!
//! An EPMD-backed peer sends the control operation across a negotiated
//! distribution connection. DREAM must decode the exact remote leader and
//! local target, retain FIFO order in the distribution inbox, and publish one
//! `SetGroupLeader` signal to the target process.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::signal_queue::Signal;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{NodeName, Pid as ErlPid};

use dreamvm_test_epmd::{EpmdGuard, initiator_dflags};

const COOKIE: &str = "selected_group_leader_cookie";
const PEER: &str = "group_leader_peer@127.0.0.1";
const HUB: &str = "group_leader_dream@127.0.0.1";

#[tokio::test]
async fn inbound_group_leader_reaches_the_exact_local_target() {
    let daemon = EpmdGuard::start();
    let identity_domain = VmIdentityDomain::new();
    let atom_table = Arc::new(AtomTable::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut processes =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let target = processes.spawn(SpawnOpts::default());

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(HUB).expect("valid DREAM node"),
        COOKIE,
        Arc::clone(&atom_table),
        daemon.addr(),
        identity_domain.clone(),
    )
    .expect("construct DREAM node")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen through private EPMD");
    #[cfg(feature = "term-heap-kernel-migration")]
    let target = identity_domain
        .mint_pid(7, 0)
        .expect("mint selected group-leader target");

    let peer_task = connect_peer(daemon.addr());
    node.accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept EPMD-backed peer");
    let mut peer = peer_task.await.expect("peer task");
    let leader = DreamPid::external(ErlPid::new(PEER.parse().unwrap(), 41, 0, 1));

    peer.send(DistMessage::GroupLeader {
        from: leader.to_erly(),
        to: target.to_erly(),
    })
    .await
    .expect("flush DOP_GROUP_LEADER");

    let (tx, rx) = DistInbox::new_in_domain(identity_domain);
    let mut delivered = false;
    for _ in 0..100 {
        node.poll_all(&tx).await.expect("poll distribution peer");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            apply_events_to_table(rx.drain(), &mut processes, &atom_table);
            if let Some(signal) = processes
                .get_mut(&target)
                .expect("target remains alive")
                .next_signal()
            {
                match signal {
                    Signal::SetGroupLeader { new_leader } => {
                        assert_eq!(new_leader, leader);
                        delivered = true;
                        break;
                    }
                    other => panic!("unexpected inbound signal: {other:?}"),
                }
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(event) = rx.take_front() {
            match event {
                DreamDistEvent::SetGroupLeader {
                    to,
                    leader: observed,
                } => {
                    assert_eq!(to, target);
                    assert_eq!(observed, leader);
                    delivered = true;
                    break;
                }
                other => panic!("unexpected selected inbound event: {other:?}"),
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        delivered,
        "DOP_GROUP_LEADER must reach the exact local target"
    );

    peer.close().await.expect("close peer");
    node.stop_listening();
}

fn connect_peer(
    epmd_address: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
    tokio::spawn(async move {
        let identity = HandshakeIdentity::new(
            NodeName::parse(PEER).expect("valid peer node"),
            1,
            HandshakeRole::Initiator,
            initiator_dflags(),
        );
        connect(
            &identity,
            &NodeName::parse(HUB).expect("valid DREAM peer"),
            COOKIE,
            &ConnectOptions {
                epmd_address,
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("connect EPMD-backed peer")
    })
}
