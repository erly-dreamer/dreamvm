//! A runtime-owned EPMD lease can serve more than one local DREAM node.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::{DreamNode, EpmdLease, EpmdOwnership, EpmdStrategy};

const COOKIE: &str = "local_cluster_cookie";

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
        "alpha@127.0.0.1",
        COOKIE,
        Arc::new(AtomTable::default()),
        epmd.address(),
    )
    .expect("configure alpha")
    .with_visibility(true);
    let mut beta = DreamNode::with_epmd(
        "beta@127.0.0.1",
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

    let (connected, accepted) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(alpha.connect("beta@127.0.0.1"), beta.accept_one(),)
    })
    .await
    .expect("alpha and beta connect before the deadline");
    connected.expect("alpha connects to beta");
    assert_eq!(accepted.expect("beta accepts alpha"), "alpha@127.0.0.1");
    assert_eq!(alpha.nodes(), vec!["beta@127.0.0.1"]);
    assert_eq!(beta.nodes(), vec!["alpha@127.0.0.1"]);

    alpha.stop_listening();
    beta.stop_listening();
    alpha.disconnect("beta@127.0.0.1").await;
    beta.disconnect("alpha@127.0.0.1").await;
    epmd.shutdown().await;
}
