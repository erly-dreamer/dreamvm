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

#[tokio::test]
async fn relisten_rejects_detached_admission_then_succeeds_after_join() {
    let port = reserve_free_port();
    let mut node = fixed_port_node("detached_relisten@127.0.0.1", port);
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("listen on fixed distribution port");
    let retained = node.identity_domain().clone();
    let active = retained.wire_identity();

    let mut listener = InboundListenerTask::new();
    assert!(listener.start(&mut node));
    assert!(matches!(
        node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await,
        Err(dreamvm_node::NodeCoordError::ListenerRebindWithDetachedAdmission)
    ));
    assert_eq!(
        retained.wire_identity(),
        active,
        "a rejected re-listen cannot reset the detached incarnation"
    );

    listener.shutdown(&mut node).await;
    assert!(!listener.is_running());
    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("joined admission permits a fresh incarnation");
    assert!(node.is_listening());
}

#[tokio::test]
async fn low_level_reattach_rejects_a_foreign_node_without_releasing_the_source() {
    let source_port = reserve_free_port();
    let destination_port = reserve_free_port_other_than(source_port);
    let source_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, source_port));
    let destination_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, destination_port));
    let mut source = fixed_port_node("affinity_source@127.0.0.1", source_port);
    let mut destination = fixed_port_node("affinity_destination@127.0.0.1", destination_port);
    source
        .listen(source_addr)
        .await
        .expect("source listens on its fixed port");
    destination
        .listen(destination_addr)
        .await
        .expect("destination listens on its fixed port");

    let acceptor = source
        .detach_acceptor()
        .expect("source listener can be detached");
    let error = destination
        .reattach_acceptor(acceptor)
        .expect_err("a foreign coordinator must reject the source acceptor");
    assert!(matches!(
        error.reason(),
        dreamvm_node::NodeCoordError::ForeignInboundAcceptor
    ));
    assert!(
        std::net::TcpListener::bind(destination_addr).is_err(),
        "foreign reattach must leave the destination's original listener bound"
    );
    assert!(matches!(
        source.listen(source_addr).await,
        Err(dreamvm_node::NodeCoordError::ListenerRebindWithDetachedAdmission)
    ));

    let (_, acceptor) = error.into_parts();
    source
        .reattach_acceptor(acceptor)
        .expect("the retained acceptor returns to its exact source");
    assert!(source.is_listening());
    source.stop_listening();
    destination.stop_listening();
}

#[tokio::test]
async fn task_settlement_rejects_a_foreign_node_and_remains_settleable_at_source() {
    let source_port = reserve_free_port();
    let destination_port = reserve_free_port_other_than(source_port);
    let source_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, source_port));
    let destination_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, destination_port));
    let mut source = fixed_port_node("task_affinity_source@127.0.0.1", source_port);
    let mut destination = fixed_port_node("task_affinity_destination@127.0.0.1", destination_port);
    source
        .listen(source_addr)
        .await
        .expect("source listens on its fixed port");
    destination
        .listen(destination_addr)
        .await
        .expect("destination listens on its fixed port");

    let mut listener = InboundListenerTask::new();
    assert!(listener.start(&mut source));
    let peer = tokio::spawn(async move {
        connect_at(
            source_addr,
            &initiator_identity("task_affinity_peer@127.0.0.1"),
            &NodeName::parse("task_affinity_source@127.0.0.1").expect("valid source name"),
            COOKIE,
            &ConnectOptions::default(),
        )
        .await
        .expect("peer completes the source handshake")
    });
    assert!(
        tokio::time::timeout(Duration::from_secs(5), listener.wait_ready())
            .await
            .expect("listener task finishes before the deadline")
    );

    let wrong_node_event = listener
        .settle_ready(&mut destination)
        .await
        .expect("foreign settlement returns a typed event");
    assert!(matches!(
        wrong_node_event,
        InboundListenerEvent::Rejected(dreamvm_node::NodeCoordError::ForeignInboundAcceptor)
    ));
    assert!(
        std::net::TcpListener::bind(destination_addr).is_err(),
        "foreign settlement must leave the destination listener bound"
    );
    assert!(destination.nodes_connected().is_empty());
    assert!(matches!(
        source.listen(source_addr).await,
        Err(dreamvm_node::NodeCoordError::ListenerRebindWithDetachedAdmission)
    ));

    let source_event = listener
        .settle_ready(&mut source)
        .await
        .expect("the same completed task remains settleable at its source");
    assert!(matches!(
        source_event,
        InboundListenerEvent::Accepted(ref name)
            if name.as_str() == "task_affinity_peer@127.0.0.1"
    ));
    assert_eq!(
        source.nodes_connected(),
        vec![NodeName::parse("task_affinity_peer@127.0.0.1").unwrap()]
    );

    let _peer = peer.await.expect("peer task does not panic");
    listener.shutdown(&mut source).await;
    destination.stop_listening();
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

fn reserve_free_port_other_than(excluded: u16) -> u16 {
    loop {
        let port = reserve_free_port();
        if port != excluded {
            return port;
        }
    }
}
