//! Real-OTP coverage for Node-bound tokio capability clients.

use std::time::Duration;

use erly_node_tokio::{MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, expected_otp_release};
use erly_symbols::NodeName;
use erly_system_info_tokio::{SystemInfoKey, SystemInfoValue};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_bound_system_info_client_reuses_the_node_peer() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("node_tokio_capability")) {
        Some(fixture) => fixture,
        None => return,
    };
    if !fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)) {
        return;
    }

    let node = Node::start(NodeConfig {
        name: NodeName::parse("erly_node_capability@127.0.0.1").expect("valid node name"),
        cookie: fixture.cookie().to_owned(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse().expect("valid bind address"),
        creation: 4,
        epmd_address: ([127, 0, 0, 1], fixture.epmd_port()).into(),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    })
    .await
    .expect("start Node");

    let peer = fixture.peer_node_name();
    node.connect_to(peer.clone()).await.expect("connect to OTP");

    let (client, client_pid, mut mailbox) = node
        .start_system_info_tokio(&peer)
        .await
        .expect("start Node-bound system-info client");
    assert!(node.is_process_alive(&client_pid).await);
    assert_eq!(mailbox.pid(), &client_pid);
    assert_eq!(client.peer().name, peer);

    let release = client
        .system_info(SystemInfoKey::OtpRelease)
        .await
        .expect("query OTP release through Node peer");
    let SystemInfoValue::String(release) = release else {
        panic!("expected string OTP release, got {release:?}");
    };
    assert!(release.starts_with(&expected_otp_release()));

    let shutdown = client.close().await;
    assert!(shutdown.clean);
    assert!(!node.is_process_alive(&client_pid).await);
    assert!(mailbox.try_recv().is_err());
}
