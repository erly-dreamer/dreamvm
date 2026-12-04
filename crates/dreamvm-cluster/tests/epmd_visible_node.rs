//! Visible-node EPMD registration, discovery, creation adoption, and deregistration
//! integration tests for [`CoreDreamNode`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_cluster::CoreDreamNode;
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_test_support::epmd::{EpmdGuard, initiator_identity};
use erly_dist::tokio::{ConnectOptions, connect};
use erly_epmd::tokio::PortResponse;
use erly_symbols::NodeName;

const COOKIE: &str = "nodeepmdc2";

fn make_node(name: &str, epmd_addr: SocketAddr, visible: bool) -> CoreDreamNode {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    CoreDreamNode::start(
        NodeName::parse(name).expect("valid node name"),
        COOKIE,
        atoms,
        Arc::new(NodeIdentityTable::new()),
        dir,
    )
    .expect("start CoreDreamNode")
    .with_epmd(epmd_addr)
    .with_visibility(visible)
}

#[tokio::test]
async fn listen_registers_visible_node_and_stop_deregisters() {
    let daemon = EpmdGuard::start();

    let node_name = "dream_node_c2@127.0.0.1";
    let short_name = "dream_node_c2";

    let node = make_node(node_name, daemon.addr(), true);
    assert!(node.is_visible());
    assert!(node.listen_addr().is_none());

    let bound = node
        .listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen + EPMD registration must succeed");
    assert_eq!(node.listen_addr(), Some(bound));

    let client = daemon.client();
    match client
        .port_please(short_name)
        .await
        .expect("port_please must not error")
    {
        PortResponse::Found(reg) => {
            assert_eq!(reg.port, bound.port());
            assert_eq!(reg.name, short_name);
        }
        PortResponse::NotFound { .. } => {
            panic!("DREAM must be discoverable via port_please after listen()");
        }
    }

    node.stop_listening();
    assert!(node.listen_addr().is_none());

    // Bounded deregistration wait: EPMD reaps the registration once the
    // node's connection closes. `timeout_at` caps each lookup at the shared
    // deadline so a hung `port_please` cannot outrun it, and the last
    // observation is kept for the failure message.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    let mut last_seen = String::from("never polled");
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, client.port_please(short_name)).await {
            Ok(Ok(PortResponse::NotFound { .. })) => {
                gone = true;
                break;
            }
            Ok(Ok(PortResponse::Found(reg))) => {
                last_seen = format!("still registered on port {}", reg.port);
            }
            Ok(Err(err)) => {
                last_seen = format!("port_please error: {err}");
            }
            Err(_elapsed) => {
                last_seen = "deadline exceeded mid-lookup".to_owned();
                break;
            }
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + Duration::from_millis(20)),
        )
        .await;
    }
    assert!(
        gone,
        "stop_listening must deregister DREAM from EPMD; last observation: {last_seen}"
    );
}

#[tokio::test]
async fn peer_discovers_and_node_accepts_with_epmd_creation() {
    let daemon = EpmdGuard::start();

    let node_name = "dream_node_acc@127.0.0.1";
    let node = make_node(node_name, daemon.addr(), true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");
    let adopted_creation = node.creation();
    assert!(adopted_creation >= 1);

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
    assert_eq!(node_key.as_str(), "peer_node_c2@127.0.0.1");

    let peer_conn = initiator.await.expect("initiator task must not panic");
    assert_eq!(peer_conn.peer().creation, adopted_creation);
    let _ = peer_conn.close().await;
    node.shutdown().await;
}
