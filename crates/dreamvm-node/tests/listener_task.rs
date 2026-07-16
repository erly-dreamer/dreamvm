//! Runtime-owned inbound listener task behavior.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::{DreamNode, InboundListenerEvent, InboundListenerTask};
use dreamvm_test_epmd::initiator_identity;
use erly_erldist_tokio::{ConnectOptions, connect_at};
use erly_symbols::NodeName;

const COOKIE: &str = "listener_task_cookie";

#[tokio::test]
async fn listener_task_accepts_and_registers_a_real_peer() {
    let port = reserve_free_port();
    let mut node = fixed_port_node("listener_hub@127.0.0.1", port);
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("listen on fixed distribution port");

    let mut listener = InboundListenerTask::new();
    assert!(listener.start(&mut node));
    assert!(listener.is_running());

    let peer = tokio::spawn(async move {
        connect_at(
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            &initiator_identity("listener_peer@127.0.0.1"),
            &NodeName::parse("listener_hub@127.0.0.1").expect("valid hub name"),
            COOKIE,
            &ConnectOptions::default(),
        )
        .await
        .expect("peer completes the distribution handshake")
    });

    assert!(
        tokio::time::timeout(Duration::from_secs(5), listener.wait_ready())
            .await
            .expect("listener task finishes before the deadline")
    );
    let event = listener
        .settle_ready(&mut node)
        .await
        .expect("completed task yields an event");
    assert!(matches!(
        event,
        InboundListenerEvent::Accepted(ref name)
            if name.as_str() == "listener_peer@127.0.0.1"
    ));
    assert_eq!(
        node.nodes_connected(),
        vec![erly_symbols::NodeName::parse("listener_peer@127.0.0.1").unwrap()]
    );

    let _peer = peer.await.expect("peer task does not panic");
    assert!(
        listener.start(&mut node),
        "the restored listener can accept another peer"
    );
    listener.shutdown(&mut node).await;
}

#[tokio::test]
async fn listener_shutdown_cancels_an_idle_accept_and_releases_the_port() {
    let port = reserve_free_port();
    let mut node = fixed_port_node("idle_listener@127.0.0.1", port);
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("listen on fixed distribution port");

    let mut listener = InboundListenerTask::new();
    assert!(listener.start(&mut node));

    tokio::time::timeout(Duration::from_secs(1), listener.shutdown(&mut node))
        .await
        .expect("shutdown must not wait for a peer to connect");
    assert!(!listener.is_running());
    assert!(!node.is_listening());

    std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .expect("listener port is released before shutdown returns");
}

#[tokio::test]
async fn stopping_the_node_while_accepting_does_not_restore_the_listener() {
    let port = reserve_free_port();
    let mut node = fixed_port_node("stopped_listener@127.0.0.1", port);
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("listen on fixed distribution port");

    let mut listener = InboundListenerTask::new();
    assert!(listener.start(&mut node));
    node.stop_listening();

    let event = tokio::time::timeout(Duration::from_secs(1), listener.settle_ready(&mut node))
        .await
        .expect("settlement cancels the stale listener task")
        .expect("stopped task yields an event");
    assert!(matches!(event, InboundListenerEvent::Stopped));
    assert!(!listener.is_running());
    assert!(!node.is_listening());

    std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .expect("stopped node does not regain its listener");
}

fn fixed_port_node(name: &str, port: u16) -> DreamNode {
    DreamNode::with_epmd(
        erly_symbols::NodeName::parse(name).unwrap(),
        COOKIE,
        Arc::new(AtomTable::default()),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 9)),
    )
    .expect("valid node name")
    .with_visibility(true)
    .with_erl_dist_port(Some(port))
}

fn reserve_free_port() -> u16 {
    std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("reserve an ephemeral port")
        .local_addr()
        .expect("read reserved port")
        .port()
}
