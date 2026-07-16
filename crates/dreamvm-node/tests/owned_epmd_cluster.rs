//! A runtime-owned EPMD lease can serve more than one local DREAM node.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::{DreamNode, EpmdLease, EpmdOwnership, EpmdStrategy};
use erly_symbols::NodeName;

const COOKIE: &str = "local_cluster_cookie";

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).unwrap()
}

#[tokio::test]
async fn two_local_nodes_discover_and_connect_through_one_owned_epmd() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start private EPMD");
    assert_eq!(epmd.ownership(), EpmdOwnership::Embedded);

    let mut alpha = DreamNode::with_epmd(
        nn("alpha@127.0.0.1"),
        COOKIE,
        Arc::new(AtomTable::default()),
        epmd.address(),
    )
    .expect("configure alpha")
    .with_visibility(true);
    let mut beta = DreamNode::with_epmd(
        nn("beta@127.0.0.1"),
        COOKIE,
        Arc::new(AtomTable::default()),
        epmd.address(),
    )
    .expect("configure beta")
    .with_visibility(true);

    alpha
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen as alpha");
    beta.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen as beta");

    let beta_name = nn("beta@127.0.0.1");
    let (connected, accepted) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(alpha.connect(&beta_name), beta.accept_one(),)
    })
    .await
    .expect("alpha and beta connect before the deadline");
    connected.expect("alpha connects to beta");
    assert_eq!(accepted.expect("beta accepts alpha"), nn("alpha@127.0.0.1"));
    assert_eq!(alpha.nodes(), vec![nn("beta@127.0.0.1")]);
    assert_eq!(beta.nodes(), vec![nn("alpha@127.0.0.1")]);

    alpha.stop_listening();
    beta.stop_listening();
    alpha.disconnect(&nn("beta@127.0.0.1")).await;
    beta.disconnect(&nn("alpha@127.0.0.1")).await;
    epmd.shutdown().await;
}
