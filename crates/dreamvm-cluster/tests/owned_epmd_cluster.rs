//! A caller-held `EpmdLease` with an embedded EPMD lets multiple local
//! `CoreDreamNode` coordinators share one discovery service: both nodes listen
//! and register through the lease's address, find each other through it, and
//! the test shuts the nodes and the lease down explicitly.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_cluster::{CoreDreamNode, EpmdLease, EpmdOwnership, EpmdStrategy, NodeVisibility};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::NodeName;

const COOKIE: &str = "local_cluster_cookie";

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

fn new_node(name: &str, epmd_addr: SocketAddr) -> CoreDreamNode {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    CoreDreamNode::start(
        nn(name),
        COOKIE,
        atoms,
        Arc::new(NodeIdentityTable::new()),
        dir,
    )
    .expect("configure CoreDreamNode")
    .with_epmd(epmd_addr)
    .with_visibility(true)
}

#[tokio::test]
async fn two_local_nodes_discover_and_connect_through_one_owned_epmd() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start embedded EPMD");
    assert_eq!(epmd.ownership(), EpmdOwnership::Embedded);

    let alpha = new_node("alpha@127.0.0.1", epmd.address());
    let beta = new_node("beta@127.0.0.1", epmd.address());

    alpha
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen as alpha");
    beta.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("listen as beta");

    let beta_name = nn("beta@127.0.0.1");
    let (connected, accepted) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(alpha.connect_node(&beta_name), beta.accept_one())
    })
    .await
    .expect("alpha and beta connect before the deadline");
    assert!(connected.expect("alpha connects to beta"));
    assert_eq!(accepted.expect("beta accepts alpha"), nn("alpha@127.0.0.1"));
    assert_eq!(
        alpha.nodes(NodeVisibility::Visible),
        vec![nn("beta@127.0.0.1")]
    );
    assert_eq!(
        beta.nodes(NodeVisibility::Visible),
        vec![nn("alpha@127.0.0.1")]
    );

    alpha.shutdown().await;
    beta.shutdown().await;
    epmd.shutdown().await;
}
