//! Network lifecycle ownership for a distributed runtime composition.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::{
    DistributionRuntime, DreamNode, EpmdLease, EpmdOwnership, EpmdStrategy, InboundListenerEvent,
};
use dreamvm_test_epmd::initiator_identity;
use erly_epmd_tokio::{EpmdClient, PortResponse};
use erly_erldist_tokio::{ConnectOptions, DistEvent, connect};
use erly_symbols::NodeName;

const COOKIE: &str = "runtime_lifecycle_cookie";

#[tokio::test]
async fn shutdown_keeps_peers_for_the_drain_then_closes_peers_before_epmd() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    let epmd_addr = epmd.address();
    let mut node = configured_node("runtime_owner@127.0.0.1", epmd_addr);
    let dist_port = node
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen and register runtime owner");
    let retained_identity = node.identity_domain().clone();
    let live_identity = retained_identity.wire_identity();
    assert_eq!(live_identity.node().as_str(), "runtime_owner@127.0.0.1");
    assert_ne!(live_identity.creation(), 0);
    let mut runtime = DistributionRuntime::new(node, Some(epmd));

    assert!(runtime.service_listener().await.is_none());
    let peer = tokio::spawn(async move {
        connect(
            &initiator_identity("runtime_peer@127.0.0.1"),
            &NodeName::parse("runtime_owner@127.0.0.1").expect("valid owner name"),
            COOKIE,
            &ConnectOptions {
                epmd_address: epmd_addr,
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("peer connects through runtime-owned EPMD")
    });
    tokio::time::timeout(Duration::from_secs(5), runtime.wait_listener_ready())
        .await
        .expect("listener finishes before deadline");
    assert!(matches!(
        runtime.service_listener().await,
        Some(InboundListenerEvent::Accepted(ref name))
            if name.as_str() == "runtime_peer@127.0.0.1"
    ));
    let mut peer = peer.await.expect("peer task does not panic");

    runtime.begin_shutdown().await;
    assert_eq!(
        runtime.node().nodes_connected(),
        vec![erly_symbols::NodeName::parse("runtime_peer@127.0.0.1").unwrap()],
        "the scheduler drain retains existing peers"
    );
    assert!(
        EpmdClient::new(epmd_addr).names().await.is_ok(),
        "the owned EPMD service stays alive through the scheduler drain"
    );

    runtime.finish_shutdown().await;
    assert_eq!(
        retained_identity.wire_identity().node().as_str(),
        "nonode@nohost",
        "full runtime stop resets the domain after peer teardown"
    );
    assert_eq!(retained_identity.wire_identity().creation(), 0);
    assert!(
        matches!(
            retained_identity.begin_distribution_incarnation(),
            Err(dreamvm_term::VmIdentityLifecycleError::Terminal)
        ),
        "dropping the standalone runtime owner freezes the stopped snapshot"
    );

    let peer_closed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match peer.poll_with_timeout(Duration::from_millis(50)).await {
                Ok(events)
                    if events
                        .iter()
                        .any(|event| matches!(event, DistEvent::Closed { .. })) =>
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
    assert!(peer_closed, "finish_shutdown closes the retained peer");
    assert!(
        tokio::net::TcpStream::connect(epmd_addr).await.is_err(),
        "finish_shutdown stops owned EPMD after peer teardown"
    );
    std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, dist_port)))
        .expect("distribution listener port is released");
}

#[tokio::test]
async fn shutting_down_one_runtime_does_not_disturb_an_isolated_sibling() {
    let epmd_a = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start EPMD A");
    let epmd_b = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start EPMD B");
    assert_ne!(epmd_a.address(), epmd_b.address());

    let mut node_a = configured_node("isolated@127.0.0.1", epmd_a.address());
    node_a
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen on runtime A");
    let mut node_b = configured_node("isolated@127.0.0.1", epmd_b.address());
    node_b
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen on runtime B");
    let mut runtime_a = DistributionRuntime::new(node_a, Some(epmd_a));
    let epmd_b_addr = epmd_b.address();
    let mut runtime_b = DistributionRuntime::new(node_b, Some(epmd_b));
    assert_eq!(runtime_a.epmd_ownership(), Some(EpmdOwnership::Embedded));
    assert_eq!(runtime_b.epmd_ownership(), Some(EpmdOwnership::Embedded));
    assert!(runtime_a.service_listener().await.is_none());
    assert!(runtime_b.service_listener().await.is_none());

    runtime_a.begin_shutdown().await;
    runtime_a.finish_shutdown().await;

    assert!(runtime_b.listener_is_running());
    assert!(matches!(
        EpmdClient::new(epmd_b_addr)
            .port_please("isolated")
            .await
            .expect("query runtime B EPMD"),
        PortResponse::Found(_)
    ));

    let peer = tokio::spawn(async move {
        connect(
            &initiator_identity("isolated_peer@127.0.0.1"),
            &NodeName::parse("isolated@127.0.0.1").expect("valid sibling name"),
            COOKIE,
            &ConnectOptions {
                epmd_address: epmd_b_addr,
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("peer still connects to runtime B")
    });
    tokio::time::timeout(Duration::from_secs(5), runtime_b.wait_listener_ready())
        .await
        .expect("runtime B listener remains live");
    assert!(matches!(
        runtime_b.service_listener().await,
        Some(InboundListenerEvent::Accepted(ref name))
            if name.as_str() == "isolated_peer@127.0.0.1"
    ));
    let _peer = peer.await.expect("peer task does not panic");
    runtime_b.finish_shutdown().await;
}

#[tokio::test]
async fn full_stop_joins_an_aborted_detached_listener_before_identity_reset() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    let mut node = configured_node("aborted_listener@127.0.0.1", epmd.address());
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen and register runtime owner");
    let retained_identity = node.identity_domain().clone();
    let mut runtime = DistributionRuntime::new(node, Some(epmd));
    assert!(runtime.service_listener().await.is_none());
    assert!(runtime.listener_is_running());

    runtime.abort_listener();
    runtime.finish_shutdown().await;

    assert_eq!(
        retained_identity.wire_identity().node().as_str(),
        "nonode@nohost"
    );
    assert_eq!(retained_identity.wire_identity().creation(), 0);
}

fn configured_node(name: &str, epmd_address: SocketAddr) -> DreamNode {
    DreamNode::with_epmd(
        erly_symbols::NodeName::parse(name).unwrap(),
        COOKIE,
        Arc::new(AtomTable::default()),
        epmd_address,
    )
    .expect("valid node configuration")
    .with_visibility(true)
}
