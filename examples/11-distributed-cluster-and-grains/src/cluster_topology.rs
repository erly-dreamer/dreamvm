//! Cluster support: start three connected nodes, turn on clustered grains,
//! and cut or restore one node's network links for the walkthrough.
//!
//! In production each node is its own server. Here all three run in one
//! program, each with its own node name, scheduler pool, and TCP listener, and
//! they talk to each other over real Erlang distribution connections.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dreamvm::distribution::{NamedVm, VmCluster, VmClusterConfig};
use dreamvm::grain::{GrainSpec, GrainStorageAdapter, InMemoryGrainStore, enable_cluster_grains};
use dreamvm::prelude::*;

use crate::hit_counter_grain::ApiHitCounter;
use crate::wallet_grain::{QuotaWallet, WALLET_LEASE};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The three servers in the walkthrough.
pub struct Nodes {
    pub alpha: NodeName,
    pub beta: NodeName,
    pub gamma: NodeName,
}

impl Nodes {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            alpha: NodeName::parse("alpha@127.0.0.1")?,
            beta: NodeName::parse("beta@127.0.0.1")?,
            gamma: NodeName::parse("gamma@127.0.0.1")?,
        })
    }

    fn all(&self) -> [NodeName; 3] {
        [self.alpha.clone(), self.beta.clone(), self.gamma.clone()]
    }
}

/// Starts the three nodes, registers both grain types on each, and turns on
/// clustered grain routing.
///
/// All nodes share one in-memory store. It stands in for the shared database
/// or object store a real deployment would use, so a grain's saved state is
/// readable from whichever node owns it next.
pub async fn start_cluster(nodes: &Nodes) -> Result<VmCluster, Error> {
    // `VmCluster` starts each node under its name, gives them a private name
    // server (EPMD) so they can find each other, and connects every pair.
    let mut config = VmClusterConfig::new("example-cluster-cookie");
    for name in nodes.all() {
        config = config.node(name, VmConfig::new());
    }
    let cluster = VmCluster::start(config).await?;

    let store: Arc<dyn GrainStorageAdapter> = Arc::new(InMemoryGrainStore::new());
    for member in cluster.members() {
        // Every node registers the same grain types with the same store...
        member
            .node()
            .register_grain::<QuotaWallet>(Arc::clone(&store))?;
        member
            .node()
            .register_grain::<ApiHitCounter>(Arc::clone(&store))?;
        // ...and joins grain routing. The voter list is the full membership;
        // a node may serve `Consistency` grains only while it can reach a
        // majority of these voters.
        enable_cluster_grains(member, nodes.all()).await?;
    }
    // Each node now learns which peers are connected and builds the same
    // placement ring, so all three agree on which node owns which grain.
    for member in cluster.members() {
        member
            .node()
            .grain_host()
            .refresh_connected_ring_members()
            .await;
    }
    Ok(cluster)
}

/// The node that currently owns grain `id` on the placement ring.
pub fn ring_owner<G: GrainSpec<Key = String>>(member: &NamedVm, id: &str) -> Option<NodeName> {
    let key = member.node().grain::<G>(id).key().clone();
    let ring = member
        .node()
        .grain_host()
        .cluster_coordinator()?
        .current_ring();
    ring.owner_for(&key).map(|owner| owner.node.clone())
}

/// The first `"<prefix>-N"` name that the ring places on `owner`.
///
/// Placement hashes the grain name onto the ring, so the walkthrough picks a
/// name whose owner it knows instead of hard-coding one.
pub fn id_owned_by<G: GrainSpec<Key = String>>(
    member: &NamedVm,
    prefix: &str,
    owner: &NodeName,
) -> Result<String, Error> {
    // With three members, each owns about a third of the names, so a short
    // search finds one unless `owner` is missing from the ring.
    (1..=1_000)
        .map(|n| format!("{prefix}-{n}"))
        .find(|id| ring_owner::<G>(member, id).as_ref() == Some(owner))
        .ok_or_else(|| {
            format!("no `{prefix}-N` name is placed on {owner}; is it in the ring?").into()
        })
}

/// Cuts `isolated` off from the other two nodes in both directions.
///
/// The TCP connections stay open but every application message across them
/// is dropped, which is what a broken switch or a firewall rule looks like to
/// the nodes: peers stop answering, and nobody is told why.
pub fn isolate(cluster: &VmCluster, isolated: &NodeName) {
    for peer in cluster.members().iter().filter(|m| m.name() != *isolated) {
        let island = cluster.member(isolated).expect("declared member");
        island.core_node().drop_messages(&peer.name(), usize::MAX);
        peer.core_node().drop_messages(isolated, usize::MAX);
    }
}

/// Restores `isolated`'s links to the other two nodes.
pub fn reconnect(cluster: &VmCluster, isolated: &NodeName) {
    for peer in cluster.members().iter().filter(|m| m.name() != *isolated) {
        let island = cluster.member(isolated).expect("declared member");
        island.core_node().clear_link_fault(&peer.name());
        peer.core_node().clear_link_fault(isolated);
    }
}

/// Waits until `member` does (or does not) hold a valid majority lease.
///
/// Nodes renew the lease with heartbeats to the other voters. After a split
/// the isolated node's lease runs out within `WALLET_LEASE`; after a heal the
/// next heartbeat round renews it.
pub async fn wait_for_majority_lease(member: &NamedVm, held: bool) -> Result<(), Error> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while lease_is_valid(member) != held {
        if Instant::now() > deadline {
            return Err(format!("{}: lease never became held={held}", member.name()).into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

fn lease_is_valid(member: &NamedVm) -> bool {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    member
        .node()
        .grain_host()
        .quorum()
        .is_lease_valid(WALLET_LEASE, now_ms)
}
