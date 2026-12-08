#![forbid(unsafe_code)]

//! Run an embedded [`Vm`] as a distributed Erlang node.
//!
//! [`NamedVm`] boots a VM under a node name, registers that name with EPMD,
//! listens for peers, and answers the distribution BIFs, remote sends, links,
//! and monitors through [`NodeVmHooks`]. [`VmCluster`] starts several named
//! VMs in one process as a verified full mesh sharing one private EPMD.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

#[cfg(feature = "quic")]
use dreamvm_cluster::core_node::NodeQuicConfig;
#[cfg(feature = "tls")]
use dreamvm_cluster::core_node::NodeTlsConfig;
use dreamvm_cluster::core_node::{CoreDreamNode, DistNodeError, NodeVisibility};
use dreamvm_cluster::epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
use dreamvm_cluster::topology::{TopologyPolicy, select_worker_core_uplinks};
use dreamvm_cluster::vm_hooks::{BootNode, BoundNode, NodeVmHooks, NodeVmIdentity, NodeVmParts};
use dreamvm_core_actor::CoreSubsystemHooks;
use dreamvm_core_heap::etf_wire::VmIdentity;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::distribution::VmIdentityCell;
use crate::{
    BootError, Delivery, Node, ProcessSpec, ShutdownError, ShutdownOutcome, SpawnError, Vm,
    VmConfig,
};

/// What a named node reports about the EPMD daemon it registered with.
/// Private to this crate; callers read it through [`VmNodeExt`].
#[derive(Debug, Clone, Copy)]
struct NamedNodeEpmdReport {
    address: SocketAddr,
    ownership: EpmdOwnership,
}

/// What a running VM's named node registered with.
///
/// Implemented for [`crate::Vm`] and [`NamedVm`]. Fixed at boot;
/// if the VM's own code stops it (`init:stop`, `halt`), an owned EPMD address
/// no longer answers.
pub trait VmNodeExt {
    /// The EPMD address this VM's named node registered with, and whether the
    /// VM owns that daemon. An owned daemon stops with the VM, and its port is
    /// free once [`NamedVm::stop`] or [`NamedVm::stop_blocking`] returns.
    /// Dropping the VM instead may release the port asynchronously, after the
    /// drop returns. `None` when the VM has no named node. Fixed when the VM
    /// booted.
    fn named_node_epmd(&self) -> Option<(SocketAddr, EpmdOwnership)>;
}

impl VmNodeExt for Vm {
    fn named_node_epmd(&self) -> Option<(SocketAddr, EpmdOwnership)> {
        self.core()
            .boot_report::<NamedNodeEpmdReport>()
            .map(|report| (report.address, report.ownership))
    }
}

impl VmNodeExt for NamedVm {
    fn named_node_epmd(&self) -> Option<(SocketAddr, EpmdOwnership)> {
        self.vm.named_node_epmd()
    }
}

/// How long [`VmCluster::start`] waits, once every dial has connected, for
/// every member to see every other (and, in `hub_tier`, the full membership).
/// Each dial has its own lookup, connect, and handshake timeouts.
const MESH_TIMEOUT: Duration = Duration::from_secs(10);

/// Deterministic OTP 29.1.2 `dreamvm_cluster.beam` (`-module(dreamvm_cluster). -export([members/0]).`).
#[cfg(feature = "beam-core")]
const DREAMVM_CLUSTER_BEAM: &[u8] = &[
    70, 79, 82, 49, 0, 0, 2, 148, 66, 69, 65, 77, 65, 116, 85, 56, 0, 0, 0, 104, 255, 255, 255,
    248, 240, 100, 114, 101, 97, 109, 118, 109, 95, 99, 108, 117, 115, 116, 101, 114, 112, 109,
    101, 109, 98, 101, 114, 115, 96, 101, 114, 108, 97, 110, 103, 128, 109, 97, 107, 101, 95, 114,
    101, 102, 64, 115, 101, 108, 102, 8, 25, 95, 95, 100, 114, 101, 97, 109, 118, 109, 95, 99, 108,
    117, 115, 116, 101, 114, 95, 109, 101, 109, 98, 101, 114, 115, 176, 109, 111, 100, 117, 108,
    101, 95, 105, 110, 102, 111, 240, 103, 101, 116, 95, 109, 111, 100, 117, 108, 101, 95, 105,
    110, 102, 111, 67, 111, 100, 101, 0, 0, 0, 140, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 181, 0, 0, 0,
    10, 0, 0, 0, 3, 1, 16, 153, 16, 2, 18, 34, 0, 1, 32, 12, 16, 0, 175, 4, 7, 0, 0, 16, 48, 16, 9,
    16, 19, 164, 19, 23, 32, 3, 19, 173, 4, 3, 64, 3, 4, 64, 98, 3, 153, 32, 20, 176, 4, 1, 48, 23,
    85, 3, 57, 69, 3, 58, 69, 3, 32, 66, 3, 0, 19, 43, 69, 19, 87, 4, 16, 174, 4, 66, 3, 16, 3, 21,
    18, 16, 19, 1, 64, 24, 53, 1, 80, 25, 53, 1, 96, 153, 0, 2, 18, 114, 0, 1, 112, 64, 18, 3, 78,
    16, 32, 1, 128, 153, 0, 2, 18, 114, 16, 1, 144, 64, 3, 19, 64, 18, 3, 78, 32, 48, 3, 83, 116,
    114, 84, 0, 0, 0, 0, 73, 109, 112, 84, 0, 0, 0, 52, 0, 0, 0, 4, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0,
    0, 0, 0, 0, 0, 3, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0,
    0, 8, 0, 0, 0, 2, 69, 120, 112, 84, 0, 0, 0, 40, 0, 0, 0, 3, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0,
    9, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 2, 77, 101, 116, 97, 0,
    0, 0, 45, 131, 108, 0, 0, 0, 1, 104, 2, 119, 16, 101, 110, 97, 98, 108, 101, 100, 95, 102, 101,
    97, 116, 117, 114, 101, 115, 108, 0, 0, 0, 1, 119, 10, 109, 97, 121, 98, 101, 95, 101, 120,
    112, 114, 106, 106, 0, 0, 0, 76, 111, 99, 84, 0, 0, 0, 4, 0, 0, 0, 0, 65, 116, 116, 114, 0, 0,
    0, 39, 131, 108, 0, 0, 0, 1, 104, 2, 119, 3, 118, 115, 110, 108, 0, 0, 0, 1, 110, 16, 0, 25,
    180, 218, 198, 129, 182, 70, 220, 206, 196, 222, 204, 175, 79, 96, 108, 106, 106, 0, 67, 73,
    110, 102, 0, 0, 0, 27, 131, 108, 0, 0, 0, 1, 104, 2, 119, 7, 118, 101, 114, 115, 105, 111, 110,
    107, 0, 6, 49, 48, 46, 48, 46, 55, 106, 0, 68, 98, 103, 105, 0, 0, 0, 66, 131, 104, 3, 119, 13,
    100, 101, 98, 117, 103, 95, 105, 110, 102, 111, 95, 118, 49, 119, 17, 101, 114, 108, 95, 97,
    98, 115, 116, 114, 97, 99, 116, 95, 99, 111, 100, 101, 104, 2, 119, 4, 110, 111, 110, 101, 108,
    0, 0, 0, 1, 119, 13, 100, 101, 116, 101, 114, 109, 105, 110, 105, 115, 116, 105, 99, 106, 0, 0,
    76, 105, 110, 101, 0, 0, 0, 22, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 0, 49,
    81, 0, 0, 84, 121, 112, 101, 0, 0, 0, 12, 0, 0, 0, 4, 0, 0, 0, 2, 31, 255, 4, 0,
];

/// The node a [`NamedVm`] runs as.
///
/// Its `Debug` output redacts the cookie and every per-peer cookie.
#[derive(Clone)]
pub struct NamedNodeConfig {
    name: NodeName,
    cookie: String,
    epmd_strategy: EpmdStrategy,
    epmd_addr: SocketAddr,
    listen_addr: SocketAddr,
    hidden: bool,
    net_ticktime: Option<Duration>,
    #[cfg(feature = "tls")]
    tls: Option<NodeTlsConfig>,
    #[cfg(feature = "quic")]
    quic: Option<NodeQuicConfig>,
    topology: TopologyPolicy,
    peer_cookies: Vec<(NodeName, String)>,
    long_names: Option<bool>,
}

impl std::fmt::Debug for NamedNodeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const REDACTED: &str = "<redacted>";
        let mut out = f.debug_struct("NamedNodeConfig");
        out.field("name", &self.name)
            .field("cookie", &REDACTED)
            .field("epmd_strategy", &self.epmd_strategy)
            .field("epmd_addr", &self.epmd_addr)
            .field("listen_addr", &self.listen_addr)
            .field("hidden", &self.hidden)
            .field("net_ticktime", &self.net_ticktime)
            .field("long_names", &self.long_names);
        #[cfg(feature = "tls")]
        out.field("tls", &self.tls);
        #[cfg(feature = "quic")]
        out.field("quic", &self.quic);
        let peer_cookies: Vec<(&NodeName, &str)> = self
            .peer_cookies
            .iter()
            .map(|(peer, _)| (peer, REDACTED))
            .collect();
        out.field("topology", &self.topology)
            .field("peer_cookies", &peer_cookies)
            .finish()
    }
}

impl NamedNodeConfig {
    /// A visible node named `name` with distribution cookie `cookie`. It uses
    /// the EPMD on `127.0.0.1:4369`, hosting one when none answers, and
    /// listens on an OS-assigned port on every interface.
    #[must_use]
    pub fn new(name: NodeName, cookie: impl Into<String>) -> Self {
        Self {
            name,
            cookie: cookie.into(),
            epmd_strategy: EpmdStrategy::Auto,
            epmd_addr: SocketAddr::from(([127, 0, 0, 1], 4369)),
            listen_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            hidden: false,
            net_ticktime: None,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "quic")]
            quic: None,
            topology: TopologyPolicy::FullMesh,
            peer_cookies: Vec::new(),
            long_names: None,
        }
    }

    /// Selects the name domain, as `erl -name` (`true`) or `erl -sname`
    /// (`false`) does, instead of inferring it from the host part of the name.
    ///
    /// Without this call a host containing `.` or `:` makes a long-name node
    /// and any other host a short-name one. A short-name node whose host
    /// contains `.` fails to start with [`DistNodeError::InvalidConfig`], as
    /// `net_kernel` rejects it.
    #[must_use]
    pub const fn long_names(mut self, long: bool) -> Self {
        self.long_names = Some(long);
        self
    }

    /// Configures the cluster [`TopologyPolicy`] (`full_mesh` default or `hub_tier`).
    #[must_use]
    pub fn topology(mut self, topology: TopologyPolicy) -> Self {
        self.topology = topology;
        self
    }

    /// Which EPMD registers the name, and how this VM obtains it.
    #[must_use]
    pub const fn epmd(mut self, strategy: EpmdStrategy, address: SocketAddr) -> Self {
        self.epmd_strategy = strategy;
        self.epmd_addr = address;
        self
    }

    /// Where the distribution listener binds; port 0 picks a free port.
    #[must_use]
    pub const fn listen(mut self, address: SocketAddr) -> Self {
        self.listen_addr = address;
        self
    }

    /// Connects as a hidden node, as `erl -hidden` does.
    #[must_use]
    pub const fn hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    /// `net_ticktime`, OTP's 60 seconds by default.
    #[must_use]
    pub const fn net_ticktime(mut self, ticktime: Duration) -> Self {
        self.net_ticktime = Some(ticktime);
        self
    }

    /// Runs distribution over TLS. Set either this or `quic`: starting
    /// a node with both fails with [`DistNodeError::InvalidConfig`].
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn tls(mut self, tls: NodeTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Runs distribution over multi-stream QUIC (`inet_quic_dist`), secured by
    /// the TLS settings inside `quic`. Set either this or `tls`: starting a node
    /// with both fails with [`DistNodeError::InvalidConfig`].
    #[cfg(feature = "quic")]
    #[must_use]
    pub fn quic(mut self, quic: NodeQuicConfig) -> Self {
        self.quic = Some(quic);
        self
    }

    /// Uses `cookie` for connections with `peer`, as `erlang:set_cookie/2` does.
    #[must_use]
    pub fn peer_cookie(mut self, peer: NodeName, cookie: impl Into<String>) -> Self {
        self.peer_cookies.push((peer, cookie.into()));
        self
    }

    /// The node name.
    #[must_use]
    pub const fn name(&self) -> &NodeName {
        &self.name
    }

    /// Whether the node reports long names: the explicit choice, else whether
    /// the host is a dotted name or an address.
    ///
    /// # Errors
    ///
    /// [`DistNodeError::InvalidConfig`] for short names with a dotted host.
    fn name_domain_is_long(&self) -> Result<bool, DistNodeError> {
        let host = self
            .name
            .as_str()
            .split_once('@')
            .map_or("", |(_, host)| host);
        match self.long_names {
            Some(false) if host.contains('.') => Err(DistNodeError::InvalidConfig(format!(
                "short node names cannot have a dotted host: {}",
                self.name
            ))),
            Some(long) => Ok(long),
            None => Ok(host.contains('.') || host.contains(':')),
        }
    }
}

/// Why a [`NamedVm`] or [`VmCluster`] member did not start.
#[derive(Debug, thiserror::Error)]
pub enum NamedNodeError {
    /// The VM itself did not boot.
    #[error("{0}")]
    Boot(#[from] BootError),
    /// The VM has no BEAM engine, so it cannot run as a node.
    #[error("the VM cannot run as a distributed node without BEAM execution")]
    Unavailable,
    /// EPMD could not be hosted or reached.
    #[error("{0}")]
    Epmd(#[from] EpmdStartError),
    /// The node configuration, listener, or EPMD registration failed.
    #[error("{0}")]
    Node(#[from] DistNodeError),
    /// The process answering `dreamvm_cluster:members/0` did not start.
    #[error("the cluster membership service did not start: {0}")]
    Membership(#[source] SpawnError),
}

/// A VM running as a distributed Erlang node.
///
/// Peers see it as `name()`; BEAM code on it sees `node()` and `nodes()` as on
/// an `erl -name` node. Stop it with [`NamedVm::stop`] so the listener and the
/// EPMD registration end before the VM drains.
pub struct NamedVm {
    vm: Vm,
    hooks: Arc<NodeVmHooks>,
    node: Arc<CoreDreamNode>,
    listen_addr: SocketAddr,
}

impl std::fmt::Debug for NamedVm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedVm")
            .field("name", &self.name())
            .field("listen_addr", &self.listen_addr)
            .finish_non_exhaustive()
    }
}

impl NamedVm {
    /// Boots a VM from `vm` under `node`'s name, then registers and listens.
    ///
    /// The VM's own node name is replaced by `node`'s.
    ///
    /// # Errors
    ///
    /// Returns [`NamedNodeError`] when the VM, EPMD, or the listener fails; a
    /// VM that booted is stopped first.
    pub async fn start(vm: VmConfig, node: NamedNodeConfig) -> Result<Self, NamedNodeError> {
        let vm_cfg = vm.node_name(node.name.as_str());
        #[cfg(feature = "beam-core")]
        let vm_cfg = if vm_cfg.is_native_only() {
            vm_cfg
        } else {
            vm_cfg.with_beam_bytes(DREAMVM_CLUSTER_BEAM.to_vec())
        };
        let vm = Vm::start(vm_cfg).await?;
        match attach(&vm, &node).await {
            Ok((hooks, core, listen_addr)) => Ok(Self {
                vm,
                hooks,
                node: core,
                listen_addr,
            }),
            Err(error) => {
                let _ = vm.stop().await;
                Err(error)
            }
        }
    }

    /// [`Self::start`] for an ordinary OS thread.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    ///
    /// # Panics
    ///
    /// Panics when called from inside a Tokio runtime; use [`Self::start`] there.
    pub fn start_blocking(vm: VmConfig, node: NamedNodeConfig) -> Result<Self, NamedNodeError> {
        let vm_cfg = vm.node_name(node.name.as_str());
        #[cfg(feature = "beam-core")]
        let vm_cfg = if vm_cfg.is_native_only() {
            vm_cfg
        } else {
            vm_cfg.with_beam_bytes(DREAMVM_CLUSTER_BEAM.to_vec())
        };
        let vm = Vm::start_blocking(vm_cfg)?;
        let Some(tokio) = vm.core().distribution_parts().map(|parts| parts.tokio) else {
            let _ = vm.stop_blocking();
            return Err(NamedNodeError::Unavailable);
        };
        match tokio.block_on(attach(&vm, &node)) {
            Ok((hooks, core, listen_addr)) => Ok(Self {
                vm,
                hooks,
                node: core,
                listen_addr,
            }),
            Err(error) => {
                let _ = vm.stop_blocking();
                Err(error)
            }
        }
    }

    /// The VM.
    #[must_use]
    pub const fn vm(&self) -> &Vm {
        &self.vm
    }

    /// The VM's [`Node`] handle for spawning, calling, and sending.
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.vm.node()
    }

    /// The distributed node name.
    #[must_use]
    pub fn name(&self) -> NodeName {
        self.node.local_name()
    }

    /// The incarnation number EPMD assigned this run.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.node.creation()
    }

    /// The address the distribution listener is bound to.
    #[must_use]
    pub const fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// Connects to `peer`, as `net_kernel:connect_node/1` does: `Ok(false)` when
    /// the peer cannot be reached.
    ///
    /// # Errors
    ///
    /// Returns [`DistNodeError`] for a handshake or configuration failure.
    pub async fn connect(&self, peer: &NodeName) -> Result<bool, DistNodeError> {
        self.node.connect_node(peer).await
    }

    /// The peers this node is connected to, as `nodes(connected)` reports them.
    #[must_use]
    pub fn connected_nodes(&self) -> Vec<NodeName> {
        self.node.nodes_list(&[NodeVisibility::Connected])
    }

    /// Full cluster membership view (`dreamvm_cluster:members/0`), including `hub_tier`
    /// edge workers reachable via `Core` relays without direct Worker-to-Worker sockets.
    #[must_use]
    pub fn cluster_members(&self) -> Vec<NodeName> {
        self.node.cluster_members()
    }

    /// Enables distributed grain routing, consistent-hash arbitration, residence caching, and live
    /// grain migration on this distributed VM (`features = ["grains", "cluster", "tokio"]`).
    ///
    /// Migration moves a grain's live state to another cluster node; existing
    /// grain references stay valid and later calls route to the new residence
    /// automatically. Calling it again, or from several tasks at once, returns
    /// the same coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`crate::grain_host::GrainError`] if spawning the cluster grain endpoint fails.
    #[cfg(all(feature = "grains", feature = "tokio"))]
    pub async fn enable_cluster_grains(
        &self,
        configured_voters: impl IntoIterator<Item = NodeName>,
    ) -> Result<
        Arc<dreamvm_cluster::grain_dist::ClusterGrainCoordinator>,
        crate::grain_host::GrainError,
    > {
        self.node()
            .enable_grain_cluster(Arc::clone(&self.node), configured_voters)
            .await
    }

    /// Expire the quorum lease and wait for local Consistency grains to leave (test hook).
    ///
    /// # Errors
    ///
    /// Returns an error if clustering is disabled or an eviction cannot be observed by
    /// `timeout`.
    #[cfg(all(
        feature = "grains",
        feature = "cluster",
        feature = "tokio",
        feature = "test-observability"
    ))]
    pub fn expire_grain_lease_now(
        &self,
        timeout: std::time::Duration,
    ) -> Result<
        Vec<(
            dreamvm_core_actor::grain::GrainKey,
            dreamvm_core_actor::grain::GrainEpoch,
        )>,
        dreamvm_core_actor::grain::GrainError,
    > {
        self.node()
            .grain_host()
            .expire_cluster_lease_now_and_wait(timeout)
    }

    /// Resume heartbeat renewals after [`Self::expire_grain_lease_now`].
    #[cfg(all(
        feature = "grains",
        feature = "cluster",
        feature = "tokio",
        feature = "test-observability"
    ))]
    pub fn restore_grain_lease_heartbeats(&self) {
        self.node().grain_host().restore_grain_lease_heartbeats();
    }

    /// Borrows the underlying [`CoreDreamNode`].
    #[doc(hidden)]
    #[must_use]
    pub fn core_node(&self) -> &Arc<CoreDreamNode> {
        &self.node
    }

    /// Ends distribution (the listener, peer connections, and the EPMD
    /// registration), then drains and stops the VM.
    ///
    /// # Errors
    ///
    /// Returns [`ShutdownError`] when Tokio cancels or loses the VM's shutdown task.
    pub async fn stop(self) -> Result<ShutdownOutcome, ShutdownError> {
        let _ = self.hooks.finish_shutdown().await;
        self.vm.stop().await
    }

    /// [`Self::stop`] for an ordinary OS thread.
    ///
    /// # Panics
    ///
    /// Panics when called from inside a Tokio runtime; use [`Self::stop`] there.
    pub fn stop_blocking(self) -> ShutdownOutcome {
        if let Some(parts) = self.vm.core().distribution_parts() {
            let _ = parts.tokio.block_on(self.hooks.finish_shutdown());
        }
        self.vm.stop_blocking()
    }
}

/// Attaches a distribution node to a booted VM.
async fn attach(
    vm: &Vm,
    config: &NamedNodeConfig,
) -> Result<(Arc<NodeVmHooks>, Arc<CoreDreamNode>, SocketAddr), NamedNodeError> {
    #[cfg(all(feature = "tls", feature = "quic"))]
    if config.tls.is_some() && config.quic.is_some() {
        return Err(DistNodeError::InvalidConfig(
            "set either tls or quic, not both: QUIC carries its own TLS settings".to_owned(),
        )
        .into());
    }
    let longnames = config.name_domain_is_long()?;
    let parts = vm
        .core()
        .distribution_parts()
        .ok_or(NamedNodeError::Unavailable)?;
    let lease = EpmdLease::start(config.epmd_strategy, config.epmd_addr).await?;
    let epmd_addr = lease.address();
    let epmd_ownership = lease.ownership();

    let mut node = CoreDreamNode::start(
        config.name.clone(),
        config.cookie.clone(),
        Arc::clone(&parts.atoms),
        Arc::clone(&parts.nodes),
        Arc::clone(&parts.dir),
    )?
    .with_epmd(epmd_addr)
    .with_visibility(!config.hidden);
    if let Some(ticktime) = config.net_ticktime {
        node = node.with_net_ticktime(ticktime);
    }
    #[cfg(feature = "tls")]
    if let Some(tls) = &config.tls {
        node = node.with_tls(tls.clone());
    }
    #[cfg(feature = "quic")]
    if let Some(quic) = &config.quic {
        node = node.with_quic(quic.clone());
    }
    node = node.with_topology(config.topology.clone());
    for (peer, cookie) in &config.peer_cookies {
        node.set_peer_cookie(peer, cookie.clone());
    }
    node.enable_auto_beam_spawn();
    node.set_local_fun_resolver(parts.local_fun_resolver);
    node.set_literal_resolver(parts.literal_resolver);
    node.set_export_stub_maker(parts.export_stub_maker);
    node.set_system_logger(parts.system_logger);

    let node = Arc::new(node);
    let listen_addr = node.listen(config.listen_addr).await?;
    vm.core().adopt_creation(node.creation());

    let hooks = Arc::new(NodeVmHooks::new(
        NodeVmParts {
            dir: parts.dir,
            atoms: parts.atoms,
            nodes: parts.nodes,
            identity: Arc::new(HostIdentity(parts.identity)),
        },
        Some(BootNode::Bound {
            bound: BoundNode::new(Arc::clone(&node), Some(lease), listen_addr, epmd_addr),
            longnames,
        }),
        None,
        Some(parts.tokio.clone()),
    ));
    vm.core()
        .install_external_subsystem_hooks(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>)
        .map_err(|_| {
            DistNodeError::InvalidConfig("the VM already has upper-layer hooks".to_owned())
        })?;
    let stop_hooks = Arc::clone(&hooks);
    let stop_tokio = parts.tokio;
    vm.core().on_vm_stop(move || {
        shutdown_hooks_blocking(&stop_tokio, &stop_hooks);
    });
    // The membership service starts before peers are accepted, so a failed
    // start never admits a peer. A failure ends distribution before it is
    // reported: the listener and an owned EPMD are released when start returns.
    let started = match spawn_membership_service(vm, Arc::downgrade(&node)).await {
        Ok(()) => hooks.ensure_boot_accepting().map_err(NamedNodeError::from),
        Err(error) => Err(NamedNodeError::Membership(error)),
    };
    if let Err(error) = started {
        let _ = hooks.finish_shutdown().await;
        return Err(error);
    }
    vm.core().record_boot_report(NamedNodeEpmdReport {
        address: epmd_addr,
        ownership: epmd_ownership,
    });
    Ok((hooks, node, listen_addr))
}

/// Starts the process registered as `__dreamvm_cluster_members`, which answers
/// `dreamvm_cluster:members/0` with the node's cluster membership.
async fn spawn_membership_service(vm: &Vm, node: Weak<CoreDreamNode>) -> Result<(), SpawnError> {
    vm.node()
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                // Anyone can send to the registered name, so a message that is
                // not a membership request is dropped rather than ending the
                // service. A reply, like `!`, is not acknowledged.
                while let Some(delivery) = ctx.recv::<(Ref, Pid)>().await {
                    let Delivery::Info((req_ref, reply_to)) = delivery else {
                        continue;
                    };
                    let members: Vec<Atom> = node
                        .upgrade()
                        .map(|n| {
                            n.cluster_members()
                                .into_iter()
                                .map(|m| m.as_atom().clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = ctx.send(reply_to, (req_ref, members));
                }
                Ok(())
            })
            .registered(Atom::known("__dreamvm_cluster_members")),
        )
        .await
        .map(drop)
}

fn shutdown_hooks_blocking(tokio: &tokio::runtime::Handle, hooks: &Arc<NodeVmHooks>) {
    match tokio::runtime::Handle::try_current() {
        Err(_) => {
            let _ = tokio.block_on(hooks.finish_shutdown());
        }
        Ok(current) if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            let tokio = tokio.clone();
            let hooks = Arc::clone(hooks);
            let _ = std::thread::spawn(move || {
                let _ = tokio.block_on(hooks.finish_shutdown());
            })
            .join();
        }
        Ok(_) => {
            hooks.abort_shutdown();
        }
    }
}

/// The host runtime's identity, seen through the trait the hooks use.
struct HostIdentity(VmIdentityCell);

impl NodeVmIdentity for HostIdentity {
    fn current(&self) -> VmIdentity {
        self.0.current()
    }

    fn adopt(&self, identity: VmIdentity) {
        self.0.adopt(identity);
    }
}

/// The members and EPMD of a [`VmCluster`].
pub struct VmClusterConfig {
    cookie: String,
    hub_tier: Option<(Vec<NodeName>, usize)>,
    members: Vec<(NodeName, VmConfig)>,
}

impl VmClusterConfig {
    /// A cluster whose members share `cookie`.
    #[must_use]
    pub fn new(cookie: impl Into<String>) -> Self {
        Self {
            cookie: cookie.into(),
            hub_tier: None,
            members: Vec::new(),
        }
    }

    /// Configures a tiered `hub_tier` (`Core` full mesh + `Worker` edge spokes
    /// dialing up to `worker_fanout_k` `Core` arbiters).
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

    /// Adds a member named `name`, booted from `vm`.
    #[must_use]
    pub fn node(mut self, name: NodeName, vm: VmConfig) -> Self {
        self.members.push((name, vm));
        self
    }
}

/// Why a [`VmCluster`] did not start, or rejected an operation.
#[derive(Debug, thiserror::Error)]
pub enum VmClusterError {
    /// The operation named a node that is not a member of this cluster.
    #[error("{0} is not a member of this cluster")]
    UnknownMember(NodeName),
    /// [`VmCluster::partition`] named a member on both sides.
    #[error("{0} is on both sides of the partition")]
    OverlappingSides(NodeName),
    /// [`VmCluster::partition`] was called on a `hub_tier` cluster, whose
    /// workers reach each other through core members, so cutting a pair of
    /// members does not stop the messages between them.
    #[error(
        "a hub_tier cluster cannot be partitioned: its workers route messages through core members"
    )]
    HubTierPartition,
    /// The cluster's private EPMD could not start.
    #[error("{0}")]
    Epmd(#[from] EpmdStartError),
    /// A member did not start.
    #[error("member {name} did not start: {source}")]
    Member {
        /// The member.
        name: NodeName,
        /// Why.
        #[source]
        source: NamedNodeError,
    },
    /// A member's dial to another member failed.
    #[error("{from} could not connect to {to}")]
    Connect {
        /// The member that dialled.
        from: NodeName,
        /// The member it could not reach.
        to: NodeName,
        /// The dial's own error (address resolution, socket connect, TLS, or
        /// handshake), or `None` when the peer refused the connection.
        #[source]
        source: Option<Box<DistNodeError>>,
    },
    /// After connecting, a member did not see another before the mesh deadline.
    #[error("{from} did not see {to} as connected before the mesh deadline")]
    Mesh {
        /// The member whose view was incomplete.
        from: NodeName,
        /// The member it did not see.
        to: NodeName,
    },
    /// A `hub_tier` member's cluster membership did not reach every member
    /// before the mesh deadline.
    #[error(
        "{node} saw cluster members [{}] before the mesh deadline, not every member",
        join_names(.members)
    )]
    Membership {
        /// The member whose view was incomplete.
        node: NodeName,
        /// The membership it last reported, sorted.
        members: Vec<NodeName>,
    },
}

fn join_names(names: &[NodeName]) -> String {
    names
        .iter()
        .map(NodeName::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Several named VMs in one process, connected as a full mesh over one
/// private EPMD.
///
/// Members are ordinary, independent VMs: each has its own schedulers,
/// processes, and code. They share the process's address space, so a cluster
/// is for development and tests, not isolation.
#[derive(Debug)]
pub struct VmCluster {
    members: Vec<NamedVm>,
    hub_tier: Option<(Vec<NodeName>, usize)>,
    epmd: EpmdLease,
    /// Serialises [`Self::partition`] and [`Self::heal`], so a heal never
    /// lands between the two directions of a cut.
    faults: Mutex<()>,
}

impl VmCluster {
    /// Starts every member, connects each pair (or `hub_tier` Core/Worker edges),
    /// and returns once topology and membership converge. Must run inside a Tokio
    /// runtime, which hosts the cluster's EPMD for the cluster's life.
    ///
    /// # Errors
    ///
    /// Returns [`VmClusterError`] when EPMD or a member fails to start, a dial
    /// fails ([`VmClusterError::Connect`]), or the members do not converge before
    /// the mesh deadline ([`VmClusterError::Mesh`],
    /// [`VmClusterError::Membership`]); members that started are stopped first.
    pub async fn start(config: VmClusterConfig) -> Result<Self, VmClusterError> {
        let epmd =
            EpmdLease::start(EpmdStrategy::Private, SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let mut cluster = Self {
            members: Vec::new(),
            hub_tier: config.hub_tier.clone(),
            epmd,
            faults: Mutex::new(()),
        };
        for (name, vm) in config.members {
            let mut node = NamedNodeConfig::new(name.clone(), config.cookie.clone())
                .epmd(EpmdStrategy::External, cluster.epmd.address())
                .listen(SocketAddr::from(([127, 0, 0, 1], 0)));
            if let Some((ref cores, fanout_k)) = cluster.hub_tier {
                let policy = if cores.iter().any(|c| c == &name) {
                    TopologyPolicy::hub_core(cores.iter().cloned())
                } else {
                    TopologyPolicy::hub_worker(cores.iter().cloned(), fanout_k)
                };
                node = node.topology(policy);
            }
            match NamedVm::start(vm, node).await {
                Ok(member) => cluster.members.push(member),
                Err(source) => {
                    let _ = cluster.stop().await;
                    return Err(VmClusterError::Member { name, source });
                }
            }
        }
        if let Err(error) = cluster.connect_mesh().await {
            let _ = cluster.stop().await;
            return Err(error);
        }
        Ok(cluster)
    }

    async fn connect_mesh(&self) -> Result<(), VmClusterError> {
        let should_connect = |a: &NodeName, b: &NodeName| -> bool {
            let Some((ref cores, fanout_k)) = self.hub_tier else {
                return true;
            };
            let a_core = cores.iter().any(|c| c == a);
            let b_core = cores.iter().any(|c| c == b);
            if a_core && b_core {
                return true;
            }
            if !a_core && b_core {
                return select_worker_core_uplinks(a, cores, fanout_k)
                    .iter()
                    .any(|c| c == b);
            }
            if a_core && !b_core {
                return select_worker_core_uplinks(b, cores, fanout_k)
                    .iter()
                    .any(|c| c == a);
            }
            false
        };

        for (i, from) in self.members.iter().enumerate() {
            for to in &self.members[i + 1..] {
                if !should_connect(&from.name(), &to.name()) {
                    continue;
                }
                let source = match from.connect(&to.name()).await {
                    Ok(true) => continue,
                    Ok(false) => None,
                    Err(error) => Some(Box::new(error)),
                };
                return Err(VmClusterError::Connect {
                    from: from.name(),
                    to: to.name(),
                    source,
                });
            }
        }
        let deadline = Instant::now() + MESH_TIMEOUT;
        let mut all_names: Vec<NodeName> = self.members.iter().map(NamedVm::name).collect();
        all_names.sort();
        for from in &self.members {
            for to in &self.members {
                if from.name() == to.name() || !should_connect(&from.name(), &to.name()) {
                    continue;
                }
                while !from.connected_nodes().contains(&to.name()) {
                    if Instant::now() >= deadline {
                        return Err(VmClusterError::Mesh {
                            from: from.name(),
                            to: to.name(),
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            if self.hub_tier.is_some() {
                loop {
                    let mut members = from.cluster_members();
                    members.sort();
                    if members == all_names {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(VmClusterError::Membership {
                            node: from.name(),
                            members,
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
        Ok(())
    }

    /// The members, in the order they were declared.
    #[must_use]
    pub fn members(&self) -> &[NamedVm] {
        &self.members
    }

    /// The member named `name`.
    #[must_use]
    pub fn member(&self, name: &NodeName) -> Option<&NamedVm> {
        self.members.iter().find(|member| member.name() == *name)
    }

    /// Stops message delivery between `side_a` and `side_b` for a test or demo.
    ///
    /// From now until [`Self::heal`], each member drops, on receipt, every
    /// application message that arrives from a member on the other side, in
    /// both directions. Members on the same side keep talking. To the
    /// application this looks like a broken switch or a firewall rule: peers
    /// stop answering, and nobody is told why.
    ///
    /// It is not a full network split. The connections stay up, so no
    /// `nodedown` and no `noconnection` `DOWN` fires, and link, monitor, and
    /// exit signals still cross. A message already on the wire when
    /// [`Self::heal`] runs may still arrive afterwards.
    ///
    /// ```
    /// # use dreamvm_host_runtime::embedded_node::{VmCluster, VmClusterConfig};
    /// # use dreamvm_host_runtime::VmConfig;
    /// # use erly_symbols::NodeName;
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let a = NodeName::parse("a@127.0.0.1")?;
    /// let b = NodeName::parse("b@127.0.0.1")?;
    /// let c = NodeName::parse("c@127.0.0.1")?;
    /// let cluster = VmCluster::start(
    ///     VmClusterConfig::new("cookie")
    ///         .node(a.clone(), VmConfig::new())
    ///         .node(b.clone(), VmConfig::new())
    ///         .node(c.clone(), VmConfig::new()),
    /// )
    /// .await?;
    /// cluster.partition(&[a], &[b, c])?; // `a` no longer hears from `b` or `c`
    /// cluster.heal();
    /// cluster.stop().await;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Nothing is cut when this returns an error:
    /// [`VmClusterError::UnknownMember`] when a name is not a member,
    /// [`VmClusterError::OverlappingSides`] when a member is on both sides, and
    /// [`VmClusterError::HubTierPartition`] for a `hub_tier` cluster.
    pub fn partition(
        &self,
        side_a: &[NodeName],
        side_b: &[NodeName],
    ) -> Result<(), VmClusterError> {
        if self.hub_tier.is_some() {
            return Err(VmClusterError::HubTierPartition);
        }
        let lookup = |name: &NodeName| {
            self.member(name)
                .ok_or_else(|| VmClusterError::UnknownMember(name.clone()))
        };
        let side_a = side_a.iter().map(lookup).collect::<Result<Vec<_>, _>>()?;
        let side_b = side_b.iter().map(lookup).collect::<Result<Vec<_>, _>>()?;
        if let Some(both) = side_a
            .iter()
            .find(|a| side_b.iter().any(|b| b.name() == a.name()))
        {
            return Err(VmClusterError::OverlappingSides(both.name()));
        }
        let _faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        for a in &side_a {
            for b in &side_b {
                a.node.drop_messages(&b.name(), usize::MAX);
                b.node.drop_messages(&a.name(), usize::MAX);
            }
        }
        Ok(())
    }

    /// Ends every [`Self::partition`]: members accept each other's messages
    /// again. Messages dropped while the partition held are not replayed.
    pub fn heal(&self) {
        let _faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        for receiver in &self.members {
            for sender in &self.members {
                receiver.node.clear_link_fault(&sender.name());
            }
        }
    }

    /// The address of the cluster's private EPMD.
    #[must_use]
    pub fn epmd_addr(&self) -> SocketAddr {
        self.epmd.address()
    }

    /// Stops every member, then the cluster's EPMD, and reports each member's
    /// shutdown outcome in declaration order.
    #[must_use = "the shutdown outcome reports whether each member drained, timed out, or halted"]
    pub async fn stop(self) -> Vec<(NodeName, Result<ShutdownOutcome, ShutdownError>)> {
        let mut outcomes = Vec::with_capacity(self.members.len());
        for member in self.members {
            let name = member.name().clone();
            outcomes.push((name, member.stop().await));
        }
        self.epmd.shutdown().await;
        outcomes
    }
}

#[cfg(test)]
mod name_domain_tests {
    use super::*;

    fn config(name: &str) -> NamedNodeConfig {
        NamedNodeConfig::new(NodeName::parse(name).expect("valid node name"), "cookie")
    }

    #[test]
    fn the_host_part_selects_the_domain_unless_the_config_says_otherwise() {
        for (name, long) in [
            ("n@host", false),
            ("n@host.example", true),
            ("n@127.0.0.1", true),
            ("n@::1", true),
        ] {
            assert_eq!(config(name).name_domain_is_long().unwrap(), long, "{name}");
        }
        // `erl -name n@host` is a long-name node although `host` has no dot.
        assert!(
            config("n@host")
                .long_names(true)
                .name_domain_is_long()
                .unwrap()
        );
        assert!(
            !config("n@host")
                .long_names(false)
                .name_domain_is_long()
                .unwrap()
        );
        assert!(
            config("n@host.example")
                .long_names(true)
                .name_domain_is_long()
                .unwrap()
        );
    }

    #[test]
    fn short_names_reject_a_dotted_host() {
        let error = config("n@host.example")
            .long_names(false)
            .name_domain_is_long()
            .expect_err("`-sname` with a dotted host is refused");
        assert!(matches!(error, DistNodeError::InvalidConfig(_)), "{error}");
    }
}
