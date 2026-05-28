//! Mode B/C tests for `erly-node-tokio`.

use std::time::Duration;

use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_node_tokio::{
    MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeEvent, NodeMode,
    PeerDirection, SendTarget,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_symbols::{Atom, NodeName};

fn test_config(name: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test-cookie".to_owned(),
        mode: NodeMode::Hidden,
        creation: 1,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        net_ticktime: Duration::from_secs(5),
        ..NodeConfig::default()
    }
}

async fn wait_for_peer(node: &Node, peer: &NodeName) {
    for _ in 0..50 {
        if node.peers().await.iter().any(|name| name == peer) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("peer {peer} did not connect");
}

#[tokio::test]
async fn mode_b_accepts_inbound_peer_without_epmd() {
    let server = Node::start_no_epmd(test_config("erly-mode-b-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-mode-b-client@127.0.0.1")).expect("client new");
    let server_addr = server.listen_addr().expect("server listen addr");
    let server_name = server.name().clone();

    client
        .connect_to_addr(server_name.clone(), server_addr)
        .await
        .expect("client connect_to_addr");

    wait_for_peer(&server, client.name()).await;
    assert_eq!(client.peers().await, vec![server_name.clone()]);
    assert_eq!(server.peers().await, vec![client.name().clone()]);

    let events = server.take_pending_events().await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            NodeEvent::PeerConnected {
                node,
                direction: PeerDirection::Inbound,
            } if node == client.name()
        )),
        "server should report inbound peer connection"
    );
}

#[tokio::test]
async fn mode_b_routes_remote_name_to_inbound_peer_mailbox() {
    let server = Node::start_no_epmd(test_config("erly-mode-b-route-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-mode-b-route-client@127.0.0.1")).expect("client new");

    let service = Atom::from_utf8(b"svc").expect("static atom");
    let (pid, mut mailbox) = server
        .spawn_local_named(
            service.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
        .await
        .expect("spawn service");
    assert_eq!(server.whereis(&service).await.as_ref(), Some(&pid));

    let server_name = server.name().clone();
    client
        .connect_to_addr(
            server_name.clone(),
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    client
        .send(
            SendTarget::RemoteName {
                node: server_name,
                name: service,
            },
            erly_etf::Term::Atom(Atom::from_utf8(b"ping").expect("static atom")),
        )
        .await
        .expect("send remote name");

    let event = tokio::time::timeout(Duration::from_secs(2), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match event {
        MailboxEvent::Message(erly_etf::Term::Atom(atom)) => {
            assert_eq!(atom.as_str(), "ping");
        }
        other => panic!("expected ping message, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_c_registers_with_epmd_and_accepts_lookup_connect() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("node_tokio_mode_c")) {
        Some(fixture) => fixture,
        None => return,
    };

    let mut config = test_config("erly-mode-c@127.0.0.1");
    config.mode = NodeMode::Visible;
    config.epmd_address = std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port()));
    config.cookie = fixture.cookie().to_owned();
    let server = Node::start(config).await.expect("server start");

    let local = HandshakeIdentity::new(
        NodeName::parse("erly-mode-c-client@127.0.0.1").expect("valid"),
        2,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let options = ConnectOptions {
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        net_ticktime: Duration::from_secs(5),
        ..ConnectOptions::default()
    };
    let conn = connect(&local, server.name(), fixture.cookie(), &options)
        .await
        .expect("EPMD lookup connect to node");
    wait_for_peer(&server, &local.node_name).await;
    conn.close().await.expect("close client conn");
}
