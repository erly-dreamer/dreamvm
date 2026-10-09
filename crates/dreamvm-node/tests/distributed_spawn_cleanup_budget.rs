//! The scheduler-owned distribution driver turns cleanup-budget exhaustion into
//! a real peer teardown. The node-down event then retires the bounded registry.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::{DistSpawnCleanupState, DistributedSpawnCleanupLimit};
use dreamvm_sched::Scheduler;
use dreamvm_test_epmd::{EpmdGuard, initiator_identity};
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_symbols::NodeName;

const COOKIE: &str = "cleanup-budget-cookie";

#[tokio::test]
async fn scheduler_driver_tears_down_peer_on_cleanup_overflow() {
    let epmd = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let local_name = NodeName::parse("cleanup_owner@127.0.0.1").expect("valid local node");
    let peer_name = NodeName::parse("cleanup_peer@127.0.0.1").expect("valid peer node");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut node = DreamNode::with_epmd_in_domain(
        local_name.clone(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd.addr(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct node");
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen through private EPMD");

    let connect_peer = tokio::spawn({
        let local_name = local_name.clone();
        let peer_name = peer_name.clone();
        let epmd_address = epmd.addr();
        async move {
            connect(
                &initiator_identity(peer_name.as_str()),
                &local_name,
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("connect test peer")
        }
    });
    node.accept_one().await.expect("accept test peer");
    let mut peer = connect_peer.await.expect("peer task completes");
    assert_eq!(node.connection_count(), 1);

    scheduler.test_set_dist_spawn_cleanup_limit(
        DistributedSpawnCleanupLimit::new(1).expect("non-zero test limit"),
    );
    let requester = scheduler
        .vm_identity_domain()
        .mint_pid(1, 0)
        .expect("scheduler test pid");
    let connection_epoch = scheduler
        .vm_identity_domain()
        .connected_node_epoch(peer_name.as_atom())
        .expect("the original real peer has a connected epoch in this VM");
    let cleanup = || DistSpawnCleanupState {
        connection_epoch: Some(connection_epoch.clone()),
        peer_node: peer_name.clone(),
        link: true,
        monitor: true,
        abandoned: true,
        exit_reason: None,
    };
    let first_ref = scheduler
        .vm_identity_domain()
        .mint_ref_words(&[1])
        .expect("scheduler test ref");
    assert!(scheduler.test_with_resident_ops(|residents| {
        residents.record_dist_spawn_cleanup(requester.clone(), first_ref, cleanup())
    }));
    let second_ref = scheduler
        .vm_identity_domain()
        .mint_ref_words(&[2])
        .expect("scheduler test ref");
    assert!(!scheduler.test_with_resident_ops(|residents| {
        residents.record_dist_spawn_cleanup(requester, second_ref, cleanup())
    }));

    node.drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive cleanup quarantine");
    assert_eq!(node.connection_count(), 0);
    assert!(
        scheduler.dist_spawn_cleanup_peer_quarantined(&peer_name),
        "the reconnect fence remains armed until scheduler node-down application"
    );

    let excluded: Vec<_> = scheduler
        .dist_spawn_cleanup_quarantined_peers()
        .into_iter()
        .map(|(peer, _)| peer)
        .collect();
    let reconnect = node
        .reconnect_dropped_excluding(Instant::now(), &excluded)
        .await;
    assert!(reconnect.connected.is_empty());
    assert!(reconnect.failed.is_empty());

    let (connect_reply, connected) = mpsc::sync_channel(1);
    scheduler
        .connect_state()
        .push(dreamvm_resources::connect_queue::ConnectReq::new(
            peer_name.clone(),
            Some(Box::new(move |is_connected| {
                connect_reply
                    .send(is_connected)
                    .expect("receive connect result");
            })),
        ));
    node.drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive fenced demand reconnect");
    assert!(!connected.recv().expect("connect result"));
    assert_eq!(node.connection_count(), 0);

    let reconnect_peer = tokio::spawn({
        let local_name = local_name.clone();
        let peer_name = peer_name.clone();
        let epmd_address = epmd.addr();
        async move {
            connect(
                &initiator_identity(peer_name.as_str()),
                &local_name,
                COOKIE,
                &ConnectOptions {
                    epmd_address,
                    ..ConnectOptions::default()
                },
            )
            .await
            .expect("reconnect test peer")
        }
    });
    node.accept_one().await.expect("accept replacement peer");
    let _replacement_peer = reconnect_peer.await.expect("replacement task completes");
    assert_eq!(node.connection_count(), 1);
    node.drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive level-triggered reconnect fence");
    assert_eq!(
        node.connection_count(),
        0,
        "an inbound replacement cannot cross scheduler-owned node-down cleanup"
    );

    // Node-down is scheduler-owned. One slot applies it and retires the
    // registry entries that belonged to the quarantined connection.
    let _ = scheduler.run_one();
    assert_eq!(scheduler.test_dist_spawn_cleanup_len(), 0);
    assert!(!scheduler.dist_spawn_cleanup_peer_quarantined(&peer_name));

    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match peer.poll_with_timeout(Duration::from_millis(25)).await {
                Ok(events)
                    if events.iter().any(|event| {
                        matches!(event, erly_erldist_tokio::DistEvent::Closed { .. })
                    }) =>
                {
                    break true;
                }
                Ok(_) => {}
                Err(_) => break true,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(closed, "quarantining the peer closes its transport");
}
