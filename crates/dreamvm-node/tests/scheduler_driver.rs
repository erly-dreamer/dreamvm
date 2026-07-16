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
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut node = DreamNode::with_epmd(
        erly_symbols::NodeName::parse("driver@localhost").unwrap(),
        "driver-cookie",
        scheduler.arc_atom_table(),
        epmd.address(),
    )
    .expect("construct node");

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    scheduler.connect_state().push(ConnectReq {
        node: erly_symbols::NodeName::parse("missing@localhost").unwrap(),
        reply: Some(Box::new(move |connected| {
            reply_tx.send(connected).expect("receive connect result");
        })),
    });

    let events = node
        .drive_scheduler_once(&mut scheduler)
        .await
        .expect("drive distribution");

    assert_eq!(events, 0);
    assert!(!reply_rx.recv().expect("connect result"));
    assert!(scheduler.connect_state().drain().is_empty());

    epmd.shutdown().await;
}
