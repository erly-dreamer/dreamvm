//! Reusable scheduler-facing distribution driver coverage.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::{DreamNode, EpmdLease, EpmdStrategy};
use dreamvm_resources::connect_queue::ConnectReq;
use dreamvm_sched::Scheduler;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_drive_resolves_a_beam_connect_request() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut node = DreamNode::with_epmd_in_domain(
        erly_symbols::NodeName::parse("driver@localhost").unwrap(),
        "driver-cookie",
        scheduler.arc_atom_table(),
        epmd.address(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct node");

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    scheduler.connect_state().push(ConnectReq::new(
        erly_symbols::NodeName::parse("missing@localhost").unwrap(),
        Some(Box::new(move |connected| {
            reply_tx.send(connected).expect("receive connect result");
        })),
    ));

    let events = node
        .drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive distribution");

    assert_eq!(events, 0);
    assert!(!reply_rx.recv().expect("connect result"));
    assert!(scheduler.connect_state().drain().is_empty());

    epmd.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_drive_treats_the_local_node_as_connected_without_a_peer() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let local_name = erly_symbols::NodeName::parse("driver_self@localhost").unwrap();
    let mut node = DreamNode::with_epmd_in_domain(
        local_name.clone(),
        "driver-cookie",
        scheduler.arc_atom_table(),
        epmd.address(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct node");
    let listen_port = node
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind the incumbent distribution listener");
    let creation = node.node_creation();

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    scheduler.connect_state().push(ConnectReq::new(
        local_name.clone(),
        Some(Box::new(move |connected| {
            reply_tx.send(connected).expect("receive connect result");
        })),
    ));

    let events = node
        .drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive distribution");

    assert_eq!(events, 0);
    assert!(reply_rx.recv().expect("connect result"));
    assert!(scheduler.connect_state().drain().is_empty());
    assert!(node.is_listening(), "self-connect must retain the listener");
    assert_eq!(node.listen_port(), Some(listen_port));
    assert_eq!(node.node_creation(), creation);
    assert!(!node.is_connected(&local_name));
    assert!(node.nodes_connected().is_empty());

    epmd.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dist_auto_connect_never_refuses_auto_connect_while_allowing_explicit_connect() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut node = DreamNode::with_epmd_in_domain(
        erly_symbols::NodeName::parse("driver_never@localhost").unwrap(),
        "driver-cookie",
        scheduler.arc_atom_table(),
        epmd.address(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct node");

    // Initially, without configuration, dist_auto_connect_is_never is false.
    assert!(!scheduler.dist_auto_connect_is_never());

    // Configure dist_auto_connect = never in ac_tab.
    scheduler.test_seed_dist_auto_connect("never");
    assert!(scheduler.dist_auto_connect_is_never());

    // 1. Auto-connect request (reply: None) must be refused without dialing.
    let missing_peer = erly_symbols::NodeName::parse("missing_auto@localhost").unwrap();
    scheduler
        .connect_state()
        .push(ConnectReq::new(missing_peer.clone(), None));

    let events = node
        .drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive distribution");

    assert_eq!(events, 0);
    assert!(scheduler.connect_state().drain().is_empty());
    assert!(!node.is_connected(&missing_peer));

    // 2. Explicit connect request (reply: Some(...)) is NOT refused by dist_auto_connect=never;
    // it proceeds to dial (which fails because peer is missing).
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let missing_explicit = erly_symbols::NodeName::parse("missing_explicit@localhost").unwrap();
    scheduler.connect_state().push(ConnectReq::new(
        missing_explicit.clone(),
        Some(Box::new(move |connected| {
            reply_tx.send(connected).expect("receive connect result");
        })),
    ));

    let events = node
        .drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive distribution");

    assert_eq!(events, 0);
    assert!(!reply_rx.recv().expect("connect result"));
    assert!(scheduler.connect_state().drain().is_empty());

    // Setting to once or always makes dist_auto_connect_is_never false again.
    scheduler.test_seed_dist_auto_connect("once");
    assert!(!scheduler.dist_auto_connect_is_never());

    epmd.shutdown().await;
}
