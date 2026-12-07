#![forbid(unsafe_code)]

//! In-process full-mesh composition over [`CoreDreamNode`] and [`CoreDistributionRuntime`].
//!
//! [`LocalCluster`] starts an isolated full mesh of independent [`CoreDreamNode`]
//! coordinators sharing one [`EpmdLease`] (embedded on an ephemeral loopback port
//! by default) and one Tokio runtime. It supports per-member failover
//! ([`LocalCluster::kill`] and [`LocalCluster::restart`] under the same
//! `NodeName`), link-level network partitions ([`LocalCluster::sever`],
//! [`LocalCluster::partition`], and [`LocalCluster::heal`]), and receiver-side
//! message fault injection ([`LocalCluster::drop_messages`],
//! [`LocalCluster::duplicate_messages`], [`LocalCluster::reorder_messages`], and
//! [`LocalCluster::clear_link_fault`]).

use std::collections::HashSet;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::topology::{TopologyPolicy, select_worker_core_uplinks};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::NodeName;

#[cfg(feature = "quic")]
use crate::core_node::NodeQuicConfig;
#[cfg(feature = "tls")]
use crate::core_node::NodeTlsConfig;
use crate::core_node::{
    CoreDistributionRuntime, CoreDreamNode, DEFAULT_NET_TICKTIME, DistNodeError, NodeVisibility,
};
use crate::epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
use crate::link_fault::LinkFaultMode;

const CLUSTER_RUNTIME_WORKERS: usize = 2;
const TOPOLOGY_OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const TOPOLOGY_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Per-member configuration for [`LocalClusterConfig::node_with`].
#[derive(Clone)]
pub struct LocalClusterNodeConfig {
    visible: bool,
    net_ticktime: Duration,
    #[cfg(feature = "tls")]
    tls: Option<NodeTlsConfig>,
    #[cfg(feature = "quic")]
    quic: Option<NodeQuicConfig>,
    topology: Option<TopologyPolicy>,
    atoms: Option<Arc<AtomTable>>,
    nodes: Option<Arc<NodeIdentityTable>>,
    dir: Option<Arc<PidSlotDirectory>>,
}

impl fmt::Debug for LocalClusterNodeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("LocalClusterNodeConfig");
        ds.field("visible", &self.visible)
            .field("net_ticktime", &self.net_ticktime);
        #[cfg(feature = "tls")]
        ds.field("tls", &self.tls.is_some());
        #[cfg(feature = "quic")]
        ds.field("quic", &self.quic.is_some());
        ds.finish_non_exhaustive()
    }
}

impl Default for LocalClusterNodeConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalClusterNodeConfig {
    /// Construct a default visible cluster member configuration.
    #[must_use]
    pub fn new() -> Self {
        Self {
            visible: true,
            net_ticktime: DEFAULT_NET_TICKTIME,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "quic")]
            quic: None,
            topology: None,
            atoms: None,
            nodes: None,
            dir: None,
        }
    }

    /// Override the [`TopologyPolicy`] for this member.
    ///
    /// The cluster dials and awaits the edges its cluster-wide topology implies,
    /// so the override may only restate that topology's policy for this member.
    /// Starting the cluster with a different one fails with
    /// [`LocalClusterStartError::TopologyMismatch`] before any runtime or EPMD
    /// starts.
    #[must_use]
    pub fn topology(mut self, topology: TopologyPolicy) -> Self {
        self.topology = Some(topology);
        self
    }

    /// Configure visible (`true`) or hidden (`false`) distribution mode.
    #[must_use]
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Configure `net_ticktime` for this member.
    #[must_use]
    pub fn net_ticktime(mut self, net_ticktime: Duration) -> Self {
        self.net_ticktime = net_ticktime;
        self
    }

    /// Enable TLS distribution on this member's listener and outbound dials.
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn tls(mut self, tls: NodeTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Enable multi-stream QUIC distribution on this member's listener and outbound dials.
    #[cfg(feature = "quic")]
    #[must_use]
    pub fn quic(mut self, quic: NodeQuicConfig) -> Self {
        self.quic = Some(quic);
        self
    }

    /// Bind an explicit VM [`AtomTable`], [`NodeIdentityTable`], and [`PidSlotDirectory`].
    ///
    /// When omitted, each booted incarnation allocates fresh isolated tables.
    #[must_use]
    pub fn tables(
        mut self,
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
        dir: Arc<PidSlotDirectory>,
    ) -> Self {
        self.atoms = Some(atoms);
        self.nodes = Some(nodes);
        self.dir = Some(dir);
        self
    }
}

#[derive(Clone)]
struct MemberSpec {
    name: NodeName,
    config: LocalClusterNodeConfig,
}

struct Member {
    name: NodeName,
    base_config: LocalClusterNodeConfig,
    state: MemberState,
}

enum MemberState {
    Running { runtime: CoreDistributionRuntime },
    Down,
}

impl Member {
    fn running(&self) -> Option<&CoreDistributionRuntime> {
        match &self.state {
            MemberState::Running { runtime } => Some(runtime),
            MemberState::Down => None,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.state, MemberState::Running { .. })
    }
}

/// Configuration for an in-process full-mesh [`LocalCluster`].
///
/// The default uses [`EpmdStrategy::Private`] on an OS-assigned loopback port
/// and owns a two-worker Tokio runtime. Its [`fmt::Debug`] output redacts the
/// shared distribution cookie.
#[derive(Clone)]
pub struct LocalClusterConfig {
    cookie: String,
    epmd_strategy: EpmdStrategy,
    epmd_address: SocketAddr,
    tokio_handle: Option<tokio::runtime::Handle>,
    hub_tier: Option<(Vec<NodeName>, usize)>,
    members: Vec<MemberSpec>,
}

impl fmt::Debug for LocalClusterConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalClusterConfig")
            .field("cookie", &"[REDACTED]")
            .field("epmd_strategy", &self.epmd_strategy)
            .field("epmd_address", &self.epmd_address)
            .field(
                "tokio_runtime",
                &if self.tokio_handle.is_some() {
                    "borrowed"
                } else {
                    "owned"
                },
            )
            .field(
                "members",
                &self.members.iter().map(|m| &m.name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl LocalClusterConfig {
    /// Configure an empty full-mesh cluster using one shared cookie.
    #[must_use]
    pub fn new(cookie: impl Into<String>) -> Self {
        Self {
            cookie: cookie.into(),
            epmd_strategy: EpmdStrategy::Private,
            epmd_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            tokio_handle: None,
            hub_tier: None,
            members: Vec::new(),
        }
    }

    /// Configure a tiered [`TopologyPolicy::HubTier`] cluster (`Core` full mesh + `Worker`
    /// edge spokes dialing up to `worker_fanout_k` `Core` arbiters).
    #[must_use]
    pub fn hub_tier(
        mut self,
        core_nodes: impl IntoIterator<Item = NodeName>,
        worker_fanout_k: usize,
    ) -> Self {
        let mut cores: Vec<NodeName> = core_nodes.into_iter().collect();
        cores.sort();
        cores.dedup();
        self.hub_tier = Some((cores, worker_fanout_k.max(1)));
        self
    }

    /// Select how the cluster acquires its shared EPMD service.
    #[must_use]
    pub fn epmd(mut self, strategy: EpmdStrategy, address: SocketAddr) -> Self {
        self.epmd_strategy = strategy;
        self.epmd_address = address;
        self
    }

    /// Lend one host-owned Tokio runtime handle to the cluster.
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Add one default-configured member to the declared full mesh.
    #[must_use]
    pub fn node(self, name: NodeName) -> Self {
        self.node_with(name, LocalClusterNodeConfig::new())
    }

    /// Add one member with explicit [`LocalClusterNodeConfig`] settings.
    #[must_use]
    pub fn node_with(mut self, name: NodeName, config: LocalClusterNodeConfig) -> Self {
        self.members.push(MemberSpec { name, config });
        self
    }
}

/// Why an in-process cluster could not establish its declared full mesh.
#[derive(Debug, thiserror::Error)]
pub enum LocalClusterStartError {
    /// A cluster must declare at least one member.
    #[error("a local cluster requires at least one member")]
    NoMembers,
    /// Full-mesh membership is keyed by unique node names.
    #[error("duplicate local-cluster member {node:?}")]
    DuplicateNode {
        /// The repeated name.
        node: NodeName,
    },
    /// The cluster-owned Tokio runtime could not be constructed.
    #[error("could not build the local-cluster Tokio runtime: {source}")]
    TokioRuntime {
        /// Tokio's runtime-construction failure.
        #[source]
        source: std::io::Error,
    },
    /// The shared EPMD service could not be acquired.
    #[error("could not acquire local-cluster EPMD: {source}")]
    Epmd {
        /// The EPMD acquisition failure.
        #[source]
        source: EpmdStartError,
    },
    /// One member failed to start or bind its listener.
    #[error("local-cluster member {node:?} could not start: {source}")]
    NodeBoot {
        /// The member which failed.
        node: NodeName,
        /// The coordinator or listener failure.
        #[source]
        source: Box<DistNodeError>,
    },
    /// One full-mesh connection could not be established.
    #[error("local-cluster connection {from:?} -> {to:?} failed: {source}")]
    Connect {
        /// The dialing member.
        from: NodeName,
        /// The target member.
        to: NodeName,
        /// The coordinator or transport failure.
        #[source]
        source: Box<DistNodeError>,
    },
    /// A member's own topology policy disagrees with the one the cluster's edge
    /// expectations are derived from, so its dials could never converge.
    #[error(
        "local-cluster member {node:?} is configured with {configured:?}, but the cluster expects {expected:?}"
    )]
    TopologyMismatch {
        /// The member whose override conflicts.
        node: NodeName,
        /// The policy the cluster-wide topology gives that member.
        expected: TopologyPolicy,
        /// The member's own policy.
        configured: TopologyPolicy,
    },
    /// Physical dials completed but the peer views did not converge before the deadline.
    #[error(
        "local-cluster topology did not converge for {node:?}: expected {expected:?}, observed {observed:?}"
    )]
    TopologyTimeout {
        /// The member whose view remained incomplete.
        node: NodeName,
        /// Expected peer list.
        expected: Vec<NodeName>,
        /// Last observed peer list.
        observed: Vec<NodeName>,
    },
}

/// Why a single-member lifecycle or link operation on [`LocalCluster`] failed.
#[derive(Debug, thiserror::Error)]
pub enum LocalClusterMemberError {
    /// The named node is not a declared member of this cluster.
    #[error("{node:?} is not a member of this cluster")]
    UnknownMember {
        /// The unknown node name.
        node: NodeName,
    },
    /// [`LocalCluster::kill`] was called on an already-down member.
    #[error("cluster member {node:?} is already down")]
    AlreadyDown {
        /// The down member.
        node: NodeName,
    },
    /// [`LocalCluster::restart`] was called on a still-running member.
    #[error("cluster member {node:?} is already running")]
    AlreadyRunning {
        /// The running member.
        node: NodeName,
    },
    /// Restarting a downed member failed.
    #[error("cluster member could not be restarted: {source}")]
    Restart {
        /// Underlying boot, dial, or convergence failure.
        #[source]
        source: Box<LocalClusterStartError>,
    },
    /// A link operation targeted a member that is currently down.
    #[error("cluster member {node:?} is currently down")]
    MemberDown {
        /// The down member.
        node: NodeName,
    },
    /// Reconnecting severed links during [`LocalCluster::heal`] failed.
    #[error("cluster links could not be healed: {source}")]
    Heal {
        /// Underlying dial or convergence failure.
        #[source]
        source: Box<LocalClusterStartError>,
    },
}

/// Running in-process full mesh of independent [`CoreDreamNode`] coordinators.
pub struct LocalCluster {
    cookie: String,
    hub_tier: Option<(Vec<NodeName>, usize)>,
    members: Vec<Member>,
    severed: HashSet<(NodeName, NodeName)>,
    epmd: Option<EpmdLease>,
    runtime_handle: tokio::runtime::Handle,
    owned_runtime: Option<tokio::runtime::Runtime>,
}

impl fmt::Debug for LocalCluster {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalCluster")
            .field(
                "members",
                &self
                    .members
                    .iter()
                    .map(|m| (&m.name, m.is_running()))
                    .collect::<Vec<_>>(),
            )
            .field("epmd_address", &self.epmd_address())
            .field("epmd_ownership", &self.epmd_ownership())
            .finish_non_exhaustive()
    }
}

impl LocalCluster {
    /// Start every declared member and establish the full mesh asynchronously.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterStartError`] on invalid membership, runtime/EPMD
    /// setup failure, listener bind failure, dial failure, or convergence timeout.
    pub async fn start(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        validate_config(&config)?;

        let (runtime_handle, owned_runtime) = match config.tokio_handle {
            Some(handle) => (handle, None),
            None => match tokio::runtime::Handle::try_current() {
                Ok(handle) => (handle, None),
                Err(_) => {
                    let runtime = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(CLUSTER_RUNTIME_WORKERS)
                        .enable_all()
                        .build()
                        .map_err(|source| LocalClusterStartError::TokioRuntime { source })?;
                    (runtime.handle().clone(), Some(runtime))
                }
            },
        };

        let epmd = match EpmdLease::start(config.epmd_strategy, config.epmd_address).await {
            Ok(epmd) => epmd,
            Err(source) => {
                release_owned_runtime(owned_runtime);
                return Err(LocalClusterStartError::Epmd { source });
            }
        };
        let epmd_address = epmd.address();

        let mut cluster = Self {
            cookie: config.cookie,
            hub_tier: config.hub_tier.clone(),
            members: Vec::with_capacity(config.members.len()),
            severed: HashSet::new(),
            epmd: Some(epmd),
            runtime_handle,
            owned_runtime,
        };

        for mut spec in config.members {
            if spec.config.topology.is_none() {
                spec.config.topology = Some(member_topology(&spec.name, cluster.hub_tier.as_ref()));
            }
            match boot_member(&spec.name, &spec.config, &cluster.cookie, epmd_address).await {
                Ok(runtime) => cluster.members.push(Member {
                    name: spec.name,
                    base_config: spec.config,
                    state: MemberState::Running { runtime },
                }),
                Err(err) => {
                    cluster.rollback_async().await;
                    return Err(err);
                }
            }
        }

        let snapshot = cluster.running_nodes();
        if let Err(err) = connect_cluster_topology(&snapshot, cluster.hub_tier.as_ref()).await {
            cluster.rollback_async().await;
            return Err(err);
        }
        if let Err(err) =
            await_cluster_topology(&snapshot, &HashSet::new(), cluster.hub_tier.as_ref()).await
        {
            cluster.rollback_async().await;
            return Err(err);
        }
        Ok(cluster)
    }

    /// Blocking twin of [`Self::start`] for callers outside an async context.
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::start`].
    pub fn start_blocking(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        validate_config(&config)?;
        let (runtime_handle, owned_runtime) = match config.tokio_handle.clone() {
            Some(handle) => (handle, None),
            None => {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(CLUSTER_RUNTIME_WORKERS)
                    .enable_all()
                    .build()
                    .map_err(|source| LocalClusterStartError::TokioRuntime { source })?;
                (runtime.handle().clone(), Some(runtime))
            }
        };
        let with_handle = LocalClusterConfig {
            tokio_handle: Some(runtime_handle.clone()),
            ..config
        };
        match runtime_handle.block_on(Self::start(with_handle)) {
            Ok(mut cluster) => {
                cluster.owned_runtime = owned_runtime;
                Ok(cluster)
            }
            Err(err) => {
                release_owned_runtime(owned_runtime);
                Err(err)
            }
        }
    }

    /// Borrow the [`CoreDreamNode`] for one running member.
    #[must_use]
    pub fn node(&self, name: &NodeName) -> Option<&CoreDreamNode> {
        self.members
            .iter()
            .find(|m| &m.name == name)
            .and_then(Member::running)
            .map(CoreDistributionRuntime::node)
    }

    /// Clone the [`Arc<CoreDreamNode>`] for one running member.
    #[must_use]
    pub fn node_arc(&self, name: &NodeName) -> Option<Arc<CoreDreamNode>> {
        self.members
            .iter()
            .find(|m| &m.name == name)
            .and_then(Member::running)
            .map(CoreDistributionRuntime::node_arc)
    }

    /// Iterate declared member names in declaration order.
    pub fn member_names(&self) -> impl ExactSizeIterator<Item = &NodeName> {
        self.members.iter().map(|m| &m.name)
    }

    /// Returns `true` when `name` is a declared member and currently running.
    #[must_use]
    pub fn is_member_running(&self, name: &NodeName) -> bool {
        self.members
            .iter()
            .any(|m| &m.name == name && m.is_running())
    }

    /// Returns the full cluster membership view observed by running member `name`
    /// (`CoreDreamNode::cluster_members`).
    #[must_use]
    pub fn cluster_members(&self, name: &NodeName) -> Option<Vec<NodeName>> {
        self.node(name).map(CoreDreamNode::cluster_members)
    }

    /// Shared EPMD address used by every cluster member.
    ///
    /// # Panics
    ///
    /// Panics only if the cluster has no EPMD lease, which cannot occur on a
    /// live cluster: startup publishes the lease before the cluster is
    /// returned, and only the consuming stop paths or `Drop` release it.
    #[must_use]
    pub fn epmd_address(&self) -> SocketAddr {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .address()
    }

    /// Whether this cluster owns or borrows its shared EPMD service.
    ///
    /// # Panics
    ///
    /// Panics only if the cluster has no EPMD lease, which cannot occur on a
    /// live cluster: startup publishes the lease before the cluster is
    /// returned, and only the consuming stop paths or `Drop` release it.
    #[must_use]
    pub fn epmd_ownership(&self) -> EpmdOwnership {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .ownership()
    }

    /// Gracefully stop one member while retaining its identity for a later [`Self::restart`].
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::UnknownMember`] or [`LocalClusterMemberError::AlreadyDown`].
    pub async fn kill(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let mut runtime = self.take_member_runtime(name)?;
        runtime.begin_shutdown().await;
        runtime.finish_shutdown().await;
        Ok(())
    }

    /// Blocking twin of [`Self::kill`].
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::kill`].
    pub fn kill_blocking(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let mut runtime = self.take_member_runtime(name)?;
        let handle = self.runtime_handle.clone();
        handle.block_on(async move {
            runtime.begin_shutdown().await;
            runtime.finish_shutdown().await;
        });
        Ok(())
    }

    /// Restart a downed member under its original node name and re-establish full-mesh edges.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::UnknownMember`], [`LocalClusterMemberError::AlreadyRunning`],
    /// or [`LocalClusterMemberError::Restart`].
    pub async fn restart(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let index = self.prepare_restart(name)?;
        let boot_name = self.members[index].name.clone();
        let base_config = self.members[index].base_config.clone();
        let cookie = self.cookie.clone();
        let epmd_addr = self.epmd_address();
        let peers = self.running_nodes();

        let mut runtime = boot_member(&boot_name, &base_config, &cookie, epmd_addr)
            .await
            .map_err(|source| LocalClusterMemberError::Restart {
                source: Box::new(source),
            })?;
        let restarted_pair = (boot_name.clone(), runtime.node_arc());

        // Re-apply active partition blocklists to the restarted member before
        // dialing non-severed peers so it cannot reconnect across a partition.
        for (x, y) in &self.severed {
            if x == &boot_name {
                restarted_pair.1.block_peer(y);
            } else if y == &boot_name {
                restarted_pair.1.block_peer(x);
            }
            if self.hub_tier.is_some() {
                restarted_pair.1.block_relay_pair(x, y);
            }
        }

        for (peer_name, _) in &peers {
            if should_connect_pair(&boot_name, peer_name, self.hub_tier.as_ref())
                && !self.severed.contains(&link_key(&boot_name, peer_name))
                && let Err(source) =
                    connect_edge(&restarted_pair.0, &restarted_pair.1, peer_name).await
            {
                runtime.begin_shutdown().await;
                runtime.finish_shutdown().await;
                return Err(LocalClusterMemberError::Restart {
                    source: Box::new(source),
                });
            }
        }

        let mut mesh = peers;
        mesh.push(restarted_pair);
        if let Err(source) =
            await_cluster_topology(&mesh, &self.severed, self.hub_tier.as_ref()).await
        {
            runtime.begin_shutdown().await;
            runtime.finish_shutdown().await;
            return Err(LocalClusterMemberError::Restart {
                source: Box::new(source),
            });
        }

        self.members[index].state = MemberState::Running { runtime };
        Ok(())
    }

    /// Blocking twin of [`Self::restart`].
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::restart`].
    pub fn restart_blocking(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let handle = self.runtime_handle.clone();
        handle.block_on(self.restart(name))
    }

    /// Sever the link between two running members without stopping either node.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::UnknownMember`] or [`LocalClusterMemberError::MemberDown`].
    pub async fn sever(
        &mut self,
        a: &NodeName,
        b: &NodeName,
    ) -> Result<(), LocalClusterMemberError> {
        let node_a = self.require_running_arc(a)?;
        let node_b = self.require_running_arc(b)?;
        if a == b {
            return Ok(());
        }
        self.sever_running(a, &node_a, b, &node_b).await;
        Ok(())
    }

    async fn sever_running(
        &mut self,
        a: &NodeName,
        node_a: &CoreDreamNode,
        b: &NodeName,
        node_b: &CoreDreamNode,
    ) {
        if a == b {
            return;
        }
        // Install symmetric peer blocks BEFORE disconnecting so neither side
        // can race to redial or re-admit while the partition is active.
        node_a.block_peer(b);
        node_b.block_peer(a);
        if self.hub_tier.is_some() {
            for (_, member_node) in self.running_nodes() {
                member_node.block_relay_pair(a, b);
            }
        }
        let _ = node_a.disconnect_node(b).await;
        let _ = node_b.disconnect_node(a).await;
        self.severed.insert(link_key(a, b));
    }

    /// Sever every link crossing between `group_a` and `group_b`.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::UnknownMember`] or
    /// [`LocalClusterMemberError::MemberDown`] before severing any links.
    /// An empty group produces no cuts. Members of the other group are still checked.
    pub async fn partition(
        &mut self,
        group_a: &[NodeName],
        group_b: &[NodeName],
    ) -> Result<(), LocalClusterMemberError> {
        let sources = group_a
            .iter()
            .map(|name| self.require_running_arc(name))
            .collect::<Result<Vec<_>, _>>()?;
        let targets = group_b
            .iter()
            .map(|name| self.require_running_arc(name))
            .collect::<Result<Vec<_>, _>>()?;
        for (a, node_a) in group_a.iter().zip(sources) {
            for (b, node_b) in group_b.iter().zip(&targets) {
                if a == b {
                    continue;
                }
                self.sever_running(a, &node_a, b, node_b).await;
            }
        }
        Ok(())
    }

    /// Reconnect all severed links between currently running members and await convergence.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::Heal`] on dial or convergence failure.
    pub async fn heal(&mut self) -> Result<(), LocalClusterMemberError> {
        let mut pairs: Vec<(NodeName, NodeName)> = self.severed.iter().cloned().collect();
        pairs.sort();
        for (a, b) in pairs {
            let node_a = self.node_arc(&a);
            let node_b = self.node_arc(&b);
            if let Some(ref na) = node_a {
                na.unblock_peer(&b);
            }
            if let Some(ref nb) = node_b {
                nb.unblock_peer(&a);
            }
            if self.hub_tier.is_some() {
                for (_, member_node) in self.running_nodes() {
                    member_node.unblock_relay_pair(&a, &b);
                }
            }
            // Until the edge is dialed, a failed or cancelled heal puts the
            // blocks back, as `self.severed` still lists the pair.
            let mut reblock = ReblockOnDrop {
                pair: (&a, &b),
                nodes: [node_a.clone(), node_b.clone()],
                relays: if self.hub_tier.is_some() {
                    self.running_nodes()
                        .into_iter()
                        .map(|(_, node)| node)
                        .collect()
                } else {
                    Vec::new()
                },
                armed: true,
            };
            if should_connect_pair(&a, &b, self.hub_tier.as_ref())
                && let (Some(na), Some(_)) = (&node_a, &node_b)
                && let Err(source) = connect_edge(&a, na, &b).await
            {
                return Err(LocalClusterMemberError::Heal {
                    source: Box::new(source),
                });
            }
            reblock.armed = false;
            self.severed.remove(&link_key(&a, &b));
        }
        let snapshot = self.running_nodes();
        await_cluster_topology(&snapshot, &self.severed, self.hub_tier.as_ref())
            .await
            .map_err(|source| LocalClusterMemberError::Heal {
                source: Box::new(source),
            })?;
        Ok(())
    }

    /// Links currently severed by [`Self::sever`] / [`Self::partition`], sorted as `(low, high)`.
    #[must_use]
    pub fn severed_links(&self) -> Vec<(NodeName, NodeName)> {
        let mut links: Vec<(NodeName, NodeName)> = self.severed.iter().cloned().collect();
        links.sort();
        links
    }

    /// Drop the next `count` application messages arriving at `to` from `from`.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterMemberError::UnknownMember`] or [`LocalClusterMemberError::MemberDown`].
    pub async fn drop_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        count: usize,
    ) -> Result<(), LocalClusterMemberError> {
        let receiver = self.require_running_arc(to)?;
        receiver.drop_messages(from, count);
        Ok(())
    }

    /// Deliver the next `count` application messages arriving at `to` from `from` twice.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn duplicate_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        count: usize,
    ) -> Result<(), LocalClusterMemberError> {
        let receiver = self.require_running_arc(to)?;
        receiver.duplicate_messages(from, count);
        Ok(())
    }

    /// Buffer inbound application messages at `to` from `from` in groups of `window` and release reversed.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn reorder_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        window: usize,
    ) -> Result<(), LocalClusterMemberError> {
        let receiver = self.require_running_arc(to)?;
        receiver.reorder_messages(from, window);
        Ok(())
    }

    /// Remove any inbound message fault installed on `to` for frames from `from`.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn clear_link_fault(
        &self,
        from: &NodeName,
        to: &NodeName,
    ) -> Result<(), LocalClusterMemberError> {
        let receiver = self.require_running_arc(to)?;
        receiver.set_link_fault(from.clone(), None as Option<LinkFaultMode>);
        Ok(())
    }

    /// Gracefully stop every running member in reverse declaration order, then release EPMD.
    pub async fn stop(mut self) {
        self.stop_members_async().await;
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
        release_owned_runtime(self.owned_runtime.take());
    }

    /// Blocking twin of [`Self::stop`].
    pub fn stop_blocking(mut self) {
        let handle = self.runtime_handle.clone();
        handle.block_on(async {
            self.stop_members_async().await;
            if let Some(epmd) = self.epmd.take() {
                epmd.shutdown().await;
            }
        });
        release_owned_runtime(self.owned_runtime.take());
    }

    fn running_nodes(&self) -> Vec<(NodeName, Arc<CoreDreamNode>)> {
        self.members
            .iter()
            .filter_map(|m| m.running().map(|rt| (m.name.clone(), rt.node_arc())))
            .collect()
    }

    fn require_running_arc(
        &self,
        name: &NodeName,
    ) -> Result<Arc<CoreDreamNode>, LocalClusterMemberError> {
        let member = self
            .members
            .iter()
            .find(|m| &m.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        member
            .running()
            .map(CoreDistributionRuntime::node_arc)
            .ok_or_else(|| LocalClusterMemberError::MemberDown { node: name.clone() })
    }

    fn prepare_restart(&self, name: &NodeName) -> Result<usize, LocalClusterMemberError> {
        let idx = self
            .members
            .iter()
            .position(|m| &m.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        if self.members[idx].is_running() {
            return Err(LocalClusterMemberError::AlreadyRunning { node: name.clone() });
        }
        Ok(idx)
    }

    fn take_member_runtime(
        &mut self,
        name: &NodeName,
    ) -> Result<CoreDistributionRuntime, LocalClusterMemberError> {
        let member = self
            .members
            .iter_mut()
            .find(|m| &m.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        match std::mem::replace(&mut member.state, MemberState::Down) {
            MemberState::Running { runtime } => Ok(runtime),
            MemberState::Down => Err(LocalClusterMemberError::AlreadyDown { node: name.clone() }),
        }
    }

    async fn stop_members_async(&mut self) {
        while let Some(mut member) = self.members.pop() {
            if let MemberState::Running { mut runtime } =
                std::mem::replace(&mut member.state, MemberState::Down)
            {
                runtime.begin_shutdown().await;
                runtime.finish_shutdown().await;
            }
        }
    }

    async fn rollback_async(&mut self) {
        self.stop_members_async().await;
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
        release_owned_runtime(self.owned_runtime.take());
    }
}

impl Drop for LocalCluster {
    fn drop(&mut self) {
        self.members.clear();
        drop(self.epmd.take());
        release_owned_runtime(self.owned_runtime.take());
    }
}

async fn boot_member(
    name: &NodeName,
    cfg: &LocalClusterNodeConfig,
    cookie: &str,
    epmd_address: SocketAddr,
) -> Result<CoreDistributionRuntime, LocalClusterStartError> {
    let atoms = cfg
        .atoms
        .clone()
        .unwrap_or_else(|| Arc::new(AtomTable::with_bootstrap()));
    let nodes = cfg
        .nodes
        .clone()
        .unwrap_or_else(|| Arc::new(NodeIdentityTable::new()));
    let dir = cfg.dir.clone().unwrap_or_else(|| {
        PidSlotDirectory::new(
            2,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        )
    });

    let mut node = CoreDreamNode::start(name.clone(), cookie, atoms, nodes, dir)
        .map_err(|source| LocalClusterStartError::NodeBoot {
            node: name.clone(),
            source: Box::new(source),
        })?
        .with_epmd(epmd_address)
        .with_visibility(cfg.visible)
        .with_net_ticktime(cfg.net_ticktime);

    #[cfg(feature = "tls")]
    if let Some(tls) = cfg.tls.clone() {
        node = node.with_tls(tls);
    }
    #[cfg(feature = "quic")]
    if let Some(quic) = cfg.quic.clone() {
        node = node.with_quic(quic);
    }
    if let Some(topology) = cfg.topology.clone() {
        node = node.with_topology(topology);
    }

    node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .map_err(|source| LocalClusterStartError::NodeBoot {
            node: name.clone(),
            source: Box::new(source),
        })?;

    CoreDistributionRuntime::start(node, None).map_err(|source| LocalClusterStartError::NodeBoot {
        node: name.clone(),
        source: Box::new(source),
    })
}

fn should_connect_pair(
    a: &NodeName,
    b: &NodeName,
    hub_tier: Option<&(Vec<NodeName>, usize)>,
) -> bool {
    if a == b {
        return false;
    }
    let Some((cores, fanout_k)) = hub_tier else {
        return true;
    };
    let a_core = cores.iter().any(|c| c == a);
    let b_core = cores.iter().any(|c| c == b);
    if a_core && b_core {
        return true;
    }
    if !a_core && b_core {
        return select_worker_core_uplinks(a, cores, *fanout_k)
            .iter()
            .any(|c| c == b);
    }
    if a_core && !b_core {
        return select_worker_core_uplinks(b, cores, *fanout_k)
            .iter()
            .any(|c| c == a);
    }
    false
}

async fn connect_cluster_topology(
    members: &[(NodeName, Arc<CoreDreamNode>)],
    hub_tier: Option<&(Vec<NodeName>, usize)>,
) -> Result<(), LocalClusterStartError> {
    for (idx, (from_name, from_node)) in members.iter().enumerate() {
        for (to_name, _) in &members[(idx + 1)..] {
            if should_connect_pair(from_name, to_name, hub_tier) {
                connect_edge(from_name, from_node, to_name).await?;
            }
        }
    }
    Ok(())
}

async fn connect_edge(
    from_name: &NodeName,
    from_node: &CoreDreamNode,
    to_name: &NodeName,
) -> Result<(), LocalClusterStartError> {
    let ok = from_node.connect_node(to_name).await.map_err(|source| {
        LocalClusterStartError::Connect {
            from: from_name.clone(),
            to: to_name.clone(),
            source: Box::new(source),
        }
    })?;
    if !ok {
        return Err(LocalClusterStartError::Connect {
            from: from_name.clone(),
            to: to_name.clone(),
            source: Box::new(DistNodeError::NotConnected {
                peer: to_name.clone(),
            }),
        });
    }
    Ok(())
}

async fn await_cluster_topology(
    members: &[(NodeName, Arc<CoreDreamNode>)],
    severed: &HashSet<(NodeName, NodeName)>,
    hub_tier: Option<&(Vec<NodeName>, usize)>,
) -> Result<(), LocalClusterStartError> {
    let deadline = Instant::now() + TOPOLOGY_OPERATION_TIMEOUT;
    let mut all_running: Vec<NodeName> = members.iter().map(|(n, _)| n.clone()).collect();
    all_running.sort();

    // Membership, severed links, and hub policy are fixed for the whole wait,
    // so each member's expected peer view is computed once instead of per poll.
    let expected_peers: Vec<Vec<NodeName>> = members
        .iter()
        .map(|(name, _)| {
            let mut expected: Vec<NodeName> = members
                .iter()
                .filter(|(peer, _)| {
                    peer != name
                        && should_connect_pair(name, peer, hub_tier)
                        && !severed.contains(&link_key(name, peer))
                })
                .map(|(peer, _)| peer.clone())
                .collect();
            expected.sort();
            expected
        })
        .collect();

    loop {
        let mut incomplete = None;
        for (idx, (name, node)) in members.iter().enumerate() {
            let expected = &expected_peers[idx];

            let mut observed = node.nodes(NodeVisibility::Connected);
            observed.retain(|peer| members.iter().any(|(m, _)| m == peer));
            observed.sort();

            if observed != *expected {
                incomplete = Some((name.clone(), expected.clone(), observed));
                break;
            }

            if hub_tier.is_some() && severed.is_empty() {
                let mut observed_cluster = node.cluster_members();
                observed_cluster.retain(|peer| members.iter().any(|(m, _)| m == peer));
                observed_cluster.sort();
                if observed_cluster != all_running {
                    incomplete = Some((name.clone(), all_running.clone(), observed_cluster));
                    break;
                }
            }
        }
        if incomplete.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let (node, expected, observed) = incomplete.expect("checked as incomplete");
            return Err(LocalClusterStartError::TopologyTimeout {
                node,
                expected,
                observed,
            });
        }
        tokio::time::sleep(TOPOLOGY_POLL_INTERVAL).await;
    }
}

/// The policy the cluster-wide topology gives member `name`: full mesh, or its
/// `Core` / `Worker` role in the configured hub tier.
fn member_topology(name: &NodeName, hub_tier: Option<&(Vec<NodeName>, usize)>) -> TopologyPolicy {
    match hub_tier {
        None => TopologyPolicy::full_mesh(),
        Some((cores, _)) if cores.contains(name) => TopologyPolicy::hub_core(cores.iter().cloned()),
        Some((cores, fanout_k)) => TopologyPolicy::hub_worker(cores.iter().cloned(), *fanout_k),
    }
}

fn validate_config(config: &LocalClusterConfig) -> Result<(), LocalClusterStartError> {
    if config.members.is_empty() {
        return Err(LocalClusterStartError::NoMembers);
    }
    let mut names = HashSet::with_capacity(config.members.len());
    for member in &config.members {
        if !names.insert(&member.name) {
            return Err(LocalClusterStartError::DuplicateNode {
                node: member.name.clone(),
            });
        }
        // The harness dials and awaits the edges its cluster-wide topology
        // implies, so a member override may only restate that policy.
        let expected = member_topology(&member.name, config.hub_tier.as_ref());
        if let Some(configured) = member.config.topology.as_ref()
            && *configured != expected
        {
            return Err(LocalClusterStartError::TopologyMismatch {
                node: member.name.clone(),
                expected,
                configured: configured.clone(),
            });
        }
    }
    Ok(())
}

/// Blocks the link between `pair` again when dropped while `armed`: a heal that
/// returns an error or is cancelled before its edge connects leaves the link
/// severed, so the live blocklists must say so.
struct ReblockOnDrop<'a> {
    pair: (&'a NodeName, &'a NodeName),
    nodes: [Option<Arc<CoreDreamNode>>; 2],
    relays: Vec<Arc<CoreDreamNode>>,
    armed: bool,
}

impl Drop for ReblockOnDrop<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (a, b) = self.pair;
        let [node_a, node_b] = &self.nodes;
        if let Some(node) = node_a {
            node.block_peer(b);
        }
        if let Some(node) = node_b {
            node.block_peer(a);
        }
        for node in &self.relays {
            node.block_relay_pair(a, b);
        }
    }
}

fn release_owned_runtime(runtime: Option<tokio::runtime::Runtime>) {
    if let Some(runtime) = runtime {
        runtime.shutdown_background();
    }
}

fn link_key(a: &NodeName, b: &NodeName) -> (NodeName, NodeName) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_cluster_defaults_to_private_epmd_on_loopback() {
        let cfg = LocalClusterConfig::new("cookie");
        assert_eq!(cfg.epmd_strategy, EpmdStrategy::Private);
        assert_eq!(cfg.epmd_address, (Ipv4Addr::LOCALHOST, 0).into());
    }

    #[tokio::test]
    async fn partition_rejects_a_down_endpoint_before_recording_any_cuts() {
        let running = |name: &NodeName| {
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let dir = PidSlotDirectory::new(
                1,
                atoms.intern("kill"),
                atoms.intern("killed"),
                atoms.intern("noproc"),
            );
            let node = CoreDreamNode::start(
                name.clone(),
                "cookie",
                atoms,
                Arc::new(NodeIdentityTable::new()),
                dir,
            )
            .unwrap();
            MemberState::Running {
                runtime: CoreDistributionRuntime::outbound_only(Arc::new(node), None),
            }
        };
        let a = NodeName::parse("a@localhost").unwrap();
        let b = NodeName::parse("b@localhost").unwrap();
        let down = NodeName::parse("down@localhost").unwrap();
        let mut cluster = LocalCluster {
            cookie: "cookie".into(),
            hub_tier: None,
            severed: HashSet::new(),
            epmd: None,
            runtime_handle: tokio::runtime::Handle::current(),
            owned_runtime: None,
            members: [
                (&a, running(&a)),
                (&b, running(&b)),
                (&down, MemberState::Down),
            ]
            .into_iter()
            .map(|(name, state)| Member {
                name: name.clone(),
                base_config: LocalClusterNodeConfig::default(),
                state,
            })
            .collect(),
        };
        assert!(matches!(cluster.partition(&[a], &[b, down.clone()]).await,
            Err(LocalClusterMemberError::MemberDown { node }) if node == down));
        assert!(
            matches!(cluster.partition(&[], std::slice::from_ref(&down)).await,
            Err(LocalClusterMemberError::MemberDown { node }) if node == down)
        );
        assert!(cluster.severed_links().is_empty());
    }

    #[test]
    fn member_topology_may_only_restate_the_cluster_topology() {
        let core = NodeName::parse("core@localhost").unwrap();
        let worker = NodeName::parse("worker@localhost").unwrap();
        let hub = TopologyPolicy::hub_core([core.clone()]);
        let mismatch = |config: LocalClusterConfig| match validate_config(&config) {
            Err(LocalClusterStartError::TopologyMismatch {
                node,
                expected,
                configured,
            }) => Some((node, expected, configured)),
            other => {
                assert!(other.is_ok(), "{other:?}");
                None
            }
        };
        let member = |config: LocalClusterConfig, name: &NodeName, policy: TopologyPolicy| {
            config.node_with(name.clone(), LocalClusterNodeConfig::new().topology(policy))
        };

        // Full mesh: only full mesh restates it.
        assert!(
            mismatch(member(
                LocalClusterConfig::new("c"),
                &worker,
                TopologyPolicy::FullMesh
            ))
            .is_none()
        );
        let (node, expected, configured) =
            mismatch(member(LocalClusterConfig::new("c"), &worker, hub.clone())).unwrap();
        assert_eq!(
            (node, expected, configured),
            (worker.clone(), TopologyPolicy::FullMesh, hub.clone())
        );

        // Hub tier: each member restates its own role.
        let tiered = || LocalClusterConfig::new("c").hub_tier([core.clone()], 2);
        assert!(mismatch(member(tiered(), &core, hub.clone())).is_none());
        assert!(
            mismatch(member(
                tiered(),
                &worker,
                TopologyPolicy::hub_worker([core.clone()], 2)
            ))
            .is_none()
        );
        assert!(
            mismatch(member(
                tiered(),
                &worker,
                TopologyPolicy::hub_worker([core.clone()], 1)
            ))
            .is_some()
        );
        assert!(mismatch(member(tiered(), &worker, TopologyPolicy::FullMesh)).is_some());
        assert!(mismatch(member(tiered(), &worker, hub)).is_some());
    }

    #[test]
    fn config_debug_redacts_cookie() {
        let cfg = LocalClusterConfig::new("super-secret-cookie");
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("super-secret-cookie"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sever_and_partition_skip_self_block_symmetric_reconnect_and_hub_relay() {
        use dreamvm_core_heap::origin_alloc::OriginAlloc;

        let core = NodeName::parse("core_p@localhost").unwrap();
        let w1 = NodeName::parse("w1_p@localhost").unwrap();
        let w2 = NodeName::parse("w2_p@localhost").unwrap();

        let cfg = LocalClusterConfig::new("part-cookie")
            .hub_tier(vec![core.clone()], 1)
            .node(core.clone())
            .node(w1.clone())
            .node(w2.clone());
        let mut cluster = LocalCluster::start(cfg).await.expect("start hub cluster");

        // Self-sever and overlapping self-partition must skip `a == b`.
        cluster.sever(&w1, &w1).await.expect("self sever is no-op");
        assert!(cluster.severed_links().is_empty());

        // Partition `[w1]` from `[w1, w2]` must only record `(w1, w2)` and block
        // both direct reconnection from either side and Core-relayed messages.
        cluster
            .partition(std::slice::from_ref(&w1), &[w1.clone(), w2.clone()])
            .await
            .expect("partition w1 from w2");
        assert_eq!(cluster.severed_links(), vec![link_key(&w1, &w2)]);

        let node_w1 = cluster.node_arc(&w1).unwrap();
        let node_w2 = cluster.node_arc(&w2).unwrap();
        assert!(
            node_w1.connect_node(&w2).await.is_err(),
            "w1 must not be able to redial partitioned w2"
        );
        assert!(
            node_w2.connect_node(&w1).await.is_err(),
            "w2 must not be able to redial partitioned w1"
        );

        let (_, rx_pid, _) = node_w2.dir().reserve_pid_on(0);
        let rx_name = node_w2.atoms().intern("part_inbox");
        assert!(node_w2.dir().register_name(rx_name, rx_pid));
        let (rx_sched, _, rx_slot_idx) = rx_pid.as_pid().unwrap();
        let rx_slot = node_w2.dir().shards[rx_sched as usize]
            .slot_arc(rx_slot_idx)
            .unwrap();
        let (_, tx_pid, _) = node_w1.dir().reserve_pid_on(0);
        let tx_inbox_atom = node_w1.atoms().intern("part_inbox");
        let slab = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
        let msg_blocked = dreamvm_core_word::RawWord::atom(node_w1.atoms().intern("blocked_msg"));
        let _ = node_w1.reg_send(
            &w2,
            tx_pid,
            tx_inbox_atom,
            &slab.as_turn_read(),
            msg_blocked,
            None,
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mut drained = Vec::new_in(OriginAlloc::new());
        rx_slot.drain_into(&mut drained);
        assert!(
            drained.is_empty(),
            "Core relay must drop HubTier frames between partitioned workers"
        );

        // Healing clears `severed_links` and restores HubTier relayed delivery.
        cluster.heal().await.expect("heal hub partition");
        assert!(cluster.severed_links().is_empty());

        let msg_healed = dreamvm_core_word::RawWord::atom(node_w1.atoms().intern("healed_msg"));
        node_w1
            .reg_send(
                &w2,
                tx_pid,
                tx_inbox_atom,
                &slab.as_turn_read(),
                msg_healed,
                None,
            )
            .expect("reg_send after heal");
        let delivered = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let mut sigs = Vec::new_in(OriginAlloc::new());
                rx_slot.drain_into(&mut sigs);
                if !sigs.is_empty() {
                    return sigs;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            delivered.is_ok(),
            "HubTier relayed message must arrive after heal()"
        );

        cluster.stop().await;
    }

    async fn hub_cluster(cookie: &str) -> (LocalCluster, NodeName, NodeName) {
        let core = NodeName::parse("core_r@localhost").unwrap();
        let w1 = NodeName::parse("w1_r@localhost").unwrap();
        let w2 = NodeName::parse("w2_r@localhost").unwrap();
        let cfg = LocalClusterConfig::new(cookie)
            .hub_tier(vec![core.clone()], 1)
            .node(core)
            .node(w1.clone())
            .node(w2.clone());
        let cluster = LocalCluster::start(cfg).await.expect("start hub cluster");
        (cluster, w1, w2)
    }

    /// The `(node_slot, packed_id_serial)` through which `from` names `pid` of `to`.
    fn remote_pid_of(
        from: &CoreDreamNode,
        to: &CoreDreamNode,
        pid: dreamvm_core_word::RawWord,
    ) -> (dreamvm_core_word::NodeSlot, u64) {
        let (sched, generation, local_id) = pid.as_pid().expect("local pid");
        let serial = ((u32::from(sched) & 0x3FF) << 14) | (u32::from(generation) & 0x3FFF);
        (
            from.nodes_table()
                .intern(to.local_name().as_str(), to.creation()),
            (u64::from(serial) << 32) | u64::from(local_id),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_routed_monitor_ends_while_its_owner_sets_up_another() {
        use crate::core_dist::CoreMonitorTarget;
        use dreamvm_core_actor::kernel::DetachedTerm;
        use dreamvm_core_word::RawWord;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (cluster, w1, w2) = hub_cluster("routed-monitor-cookie").await;
        let node_w1 = cluster.node_arc(&w1).unwrap();
        let node_w2 = cluster.node_arc(&w2).unwrap();
        // The owner of the monitors takes its own lock to hear one end, and holds
        // it while it sets the next one up.
        let owner = Arc::new(std::sync::Mutex::new(()));
        let heard = Arc::new(AtomicBool::new(false));
        {
            let (owner, heard) = (Arc::clone(&owner), Arc::clone(&heard));
            node_w1.set_monitors_retired_listener(Arc::new(move |refs| {
                heard.store(true, Ordering::SeqCst);
                drop(
                    owner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                refs.to_vec()
            }));
        }
        let (_, watcher, _) = node_w1.dir().reserve_pid_on(0);
        let (_, target_pid, _) = node_w2.dir().reserve_pid_on(0);
        let (node_slot, packed_id_serial) = remote_pid_of(&node_w1, &node_w2, target_pid);
        let target = CoreMonitorTarget::Pid {
            node_slot,
            packed_id_serial,
        };

        // The runtime's timers stall while a worker waits on `owner`, so this test
        // waits with plain thread sleeps.
        let setting_up = owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        node_w1.monitor_p(&w2, watcher, target, 1, None).unwrap();
        let normal = DetachedTerm::immediate(RawWord::atom(node_w2.atoms().intern("normal")));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !heard.load(Ordering::SeqCst) && Instant::now() < deadline {
            // The monitored process ends once its monitor is registered.
            node_w2.notify_local_process_exit(target_pid, normal.clone(), None);
            std::thread::sleep(Duration::from_millis(20));
        }
        let heard_the_end = heard.load(Ordering::SeqCst);

        let (done, finished) = std::sync::mpsc::channel();
        let next = Arc::clone(&node_w1);
        let peer = w2.clone();
        std::thread::spawn(move || {
            done.send(next.monitor_p(&peer, watcher, target, 2, None).is_ok())
                .ok();
        });
        let set_up = finished.recv_timeout(Duration::from_secs(10));
        drop(setting_up);

        assert!(heard_the_end, "the monitor's end never arrived");
        assert_eq!(
            set_up,
            Ok(true),
            "setting a routed monitor up must not wait on a routed monitor's end"
        );
        cluster.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_routed_exit_follows_the_messages_its_process_sent() {
        use dreamvm_core_actor::SignalEnvelope;
        use dreamvm_core_actor::kernel::DetachedTerm;
        use dreamvm_core_heap::origin_alloc::OriginAlloc;
        use dreamvm_core_word::RawWord;

        let (cluster, w1, w2) = hub_cluster("routed-exit-order-cookie").await;
        let node_w1 = cluster.node_arc(&w1).unwrap();
        let node_w2 = cluster.node_arc(&w2).unwrap();
        let (_, sender, _) = node_w1.dir().reserve_pid_on(0);
        let (rx_sched, receiver, rx_slot_idx) = node_w2.dir().reserve_pid_on(0);
        let inbox = node_w1.atoms().intern("ordered_inbox");
        assert!(
            node_w2
                .dir()
                .register_name(node_w2.atoms().intern("ordered_inbox"), receiver)
        );
        let (to_slot, receiver_id) = remote_pid_of(&node_w1, &node_w2, receiver);
        let slot = node_w2.dir().shards[usize::from(rx_sched)]
            .slot_arc(rx_slot_idx)
            .unwrap();

        // The link comes first, so the first message proves it is registered.
        node_w1.link(&w2, sender, to_slot, receiver_id).unwrap();
        let empty = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
        let send = |name: &str| {
            let payload = RawWord::atom(node_w1.atoms().intern(name));
            node_w1
                .reg_send(&w2, sender, inbox, &empty.as_turn_read(), payload, None)
                .unwrap();
        };
        let mut seen = Vec::new();
        let mut collect = |until: usize| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while seen.len() < until {
                assert!(
                    Instant::now() < deadline,
                    "delivery stalled at {}",
                    seen.len()
                );
                let mut signals = Vec::new_in(OriginAlloc::new());
                slot.drain_into(&mut signals);
                seen.extend(signals.into_iter().filter_map(|signal| match signal {
                    SignalEnvelope::Message { .. } => Some("message"),
                    SignalEnvelope::RemoteExit { .. } => Some("exit"),
                    _ => None, // such as the `RemoteLinked` the link itself delivers
                }));
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        send("first");
        collect(1);
        send("last");
        let reason = DetachedTerm::immediate(RawWord::atom(node_w1.atoms().intern("normal")));
        node_w1.notify_local_process_exit(sender, reason, None);
        collect(3);

        assert_eq!(seen, ["message", "message", "exit"]);
        cluster.stop().await;
    }
}
