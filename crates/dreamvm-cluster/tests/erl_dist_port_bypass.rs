//! Fixed-port EPMD bypass (`with_erl_dist_port`) integration tests for [`CoreDreamNode`].

use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_cluster::{CoreDreamNode, DistNodeError, NodeVisibility};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::NodeName;

const COOKIE: &str = "erl_dist_port_cookie";

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

fn reserve_free_port() -> u16 {
    StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn make_bypass_node(name: &str, dist_port: u16) -> CoreDreamNode {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    // EPMD points at loopback port 1, which this test neither binds nor probes.
    // What is asserted: with a fixed `erl_dist_port`, `listen` and `connect_node`
    // complete a working handshake without any reachable EPMD registration or
    // lookup. The endpoint itself is unobserved.
    CoreDreamNode::start(
        nn(name),
        COOKIE,
        atoms,
        Arc::new(NodeIdentityTable::new()),
        dir,
    )
    .expect("start CoreDreamNode")
    .with_epmd(SocketAddr::from((Ipv4Addr::LOCALHOST, 1)))
    .with_erl_dist_port(dist_port)
    .with_timeouts(Duration::from_secs(2), Duration::from_secs(2))
}

#[tokio::test]
async fn two_core_nodes_connect_without_epmd() {
    let port_b = reserve_free_port();
    let alpha = make_bypass_node("alpha_bypass@127.0.0.1", port_b);
    let beta = make_bypass_node("beta_bypass@127.0.0.1", port_b);

    let bound = beta
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("beta binds fixed bypass port without EPMD");
    assert_eq!(bound.port(), port_b);

    let beta_name = nn("beta_bypass@127.0.0.1");
    let (connected, accepted) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(alpha.connect_node(&beta_name), beta.accept_one())
    })
    .await
    .expect("connect without EPMD before deadline");

    assert!(connected.expect("alpha connects"));
    assert_eq!(
        accepted.expect("beta accepts"),
        nn("alpha_bypass@127.0.0.1")
    );
    assert_eq!(alpha.nodes(NodeVisibility::Visible), vec![beta_name]);

    alpha.shutdown().await;
    beta.shutdown().await;
}

#[tokio::test]
async fn unresolvable_peer_host_fails_instead_of_dialing_loopback() {
    let port = reserve_free_port();
    let alpha = make_bypass_node("alpha_dns@127.0.0.1", port);
    let bogus = nn("ghost@nonexistent.invalid");

    let res = alpha.connect_node(&bogus).await;
    assert!(
        matches!(
            &res,
            Err(DistNodeError::ResolveFailed { host, .. }) if host == "nonexistent.invalid"
        ),
        "expected ResolveFailed for nonexistent.invalid, got {res:?}"
    );
    alpha.shutdown().await;
}
