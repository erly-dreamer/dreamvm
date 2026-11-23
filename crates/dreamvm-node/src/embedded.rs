//! Run an embedded [`Vm`] as a distributed Erlang node.
//!
//! [`NamedVm`] boots a VM under a node name, registers that name with EPMD,
//! listens for peers, and answers the distribution BIFs, remote sends, links,
//! and monitors through [`NodeVmHooks`]. [`VmCluster`] starts several named
//! VMs in one process as a verified full mesh sharing one private EPMD.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::CoreSubsystemHooks;
use dreamvm_core_heap::etf_wire::VmIdentity;
use dreamvm_host_runtime::distribution::VmIdentityCell;
use dreamvm_host_runtime::{BootError, Node, ShutdownError, ShutdownOutcome, Vm, VmConfig};
use erly_symbols::NodeName;

use crate::core_node::{CoreDreamNode, CoreNodeError, CoreNodesKind, CoreTlsConfig};
use crate::epmd::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy};
use crate::vm_hooks::{BootNode, BoundNode, NodeVmHooks, NodeVmIdentity, NodeVmParts};

/// What a named node reports about the EPMD daemon it registered with.
/// Private to this crate; callers read it through [`VmNodeExt`].
#[derive(Debug, Clone, Copy)]
struct NamedNodeEpmdReport {
    address: SocketAddr,
    ownership: EpmdOwnership,
}

/// What a running VM's named node registered with.
///
/// Implemented for [`dreamvm_host_runtime::Vm`] and [`NamedVm`]. Fixed at boot;
/// if the VM's own code stops it (`init:stop`, `halt`), an owned EPMD address
/// no longer answers.
pub trait VmNodeExt {
    /// The EPMD address this VM's named node registered with, and whether the
    /// VM owns that daemon (it then stops when the VM stops, and its port is
    /// free once stop returns or the VM is dropped). `None` when the VM has no
    /// named node. Fixed when the VM booted.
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

/// How long [`VmCluster::start`] waits for every member to see every other.
const MESH_TIMEOUT: Duration = Duration::from_secs(10);

/// The node a [`NamedVm`] runs as.
#[derive(Clone, Debug)]
pub struct NamedNodeConfig {
    name: NodeName,
    cookie: String,
    epmd_strategy: EpmdStrategy,
    epmd_addr: SocketAddr,
    listen_addr: SocketAddr,
    hidden: bool,
    net_ticktime: Option<Duration>,
    tls: Option<CoreTlsConfig>,
    peer_cookies: Vec<(NodeName, String)>,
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
            tls: None,
            peer_cookies: Vec::new(),
        }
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

    /// Runs distribution over TLS.
    #[must_use]
    pub fn tls(mut self, tls: CoreTlsConfig) -> Self {
        self.tls = Some(tls);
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

    /// Whether the name is long (`-name`, a dotted host or an address) rather
    /// than short (`-sname`).
    fn longnames(&self) -> bool {
        self.name
            .as_str()
            .split_once('@')
            .is_some_and(|(_, host)| host.contains('.') || host.contains(':'))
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
    Node(#[from] CoreNodeError),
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
        let vm = Vm::start(vm.named_node(node.name.as_str())).await?;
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
        let vm = Vm::start_blocking(vm.named_node(node.name.as_str()))?;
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
    /// Returns [`CoreNodeError`] for a handshake or configuration failure.
    pub async fn connect(&self, peer: &NodeName) -> Result<bool, CoreNodeError> {
        self.node.connect_node(peer).await
    }

    /// The peers this node is connected to, as `nodes(connected)` reports them.
    #[must_use]
    pub fn connected_nodes(&self) -> Vec<NodeName> {
        self.node.nodes_list(&[CoreNodesKind::Connected])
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
    #[must_use]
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
    if let Some(tls) = &config.tls {
        node = node.with_tls(tls.clone());
    }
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
            longnames: config.longnames(),
        }),
        None,
        Some(parts.tokio.clone()),
    ));
    vm.core()
        .install_external_subsystem_hooks(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>)
        .map_err(|_| {
            CoreNodeError::InvalidConfig("the VM already has upper-layer hooks".to_owned())
        })?;
    hooks.ensure_boot_accepting()?;
    vm.core().record_boot_report(NamedNodeEpmdReport {
        address: epmd_addr,
        ownership: epmd_ownership,
    });
    let stop_hooks = Arc::clone(&hooks);
    let stop_tokio = parts.tokio;
    vm.core().on_vm_stop(move || {
        shutdown_hooks_blocking(&stop_tokio, &stop_hooks);
    });
    Ok((hooks, node, listen_addr))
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
    members: Vec<(NodeName, VmConfig)>,
}

impl VmClusterConfig {
    /// A cluster whose members share `cookie`.
    #[must_use]
    pub fn new(cookie: impl Into<String>) -> Self {
        Self {
            cookie: cookie.into(),
            members: Vec::new(),
        }
    }

    /// Adds a member named `name`, booted from `vm`.
    #[must_use]
    pub fn node(mut self, name: NodeName, vm: VmConfig) -> Self {
        self.members.push((name, vm));
        self
    }
}

/// Why a [`VmCluster`] did not start.
#[derive(Debug, thiserror::Error)]
pub enum VmClusterError {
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
    /// Two members did not connect before the mesh deadline.
    #[error("{from} did not connect to {to}")]
    Mesh {
        /// The member that dialled.
        from: NodeName,
        /// The member it could not reach.
        to: NodeName,
    },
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
    epmd: EpmdLease,
}

impl VmCluster {
    /// Starts every member, connects each pair, and returns once every member
    /// sees every other. Must run inside a Tokio runtime, which hosts the
    /// cluster's EPMD for the cluster's life.
    ///
    /// # Errors
    ///
    /// Returns [`VmClusterError`] when EPMD, a member, or a connection fails;
    /// members that started are stopped first.
    pub async fn start(config: VmClusterConfig) -> Result<Self, VmClusterError> {
        let epmd =
            EpmdLease::start(EpmdStrategy::Private, SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let mut cluster = Self {
            members: Vec::new(),
            epmd,
        };
        for (name, vm) in config.members {
            let node = NamedNodeConfig::new(name.clone(), config.cookie.clone())
                .epmd(EpmdStrategy::External, cluster.epmd.address())
                .listen(SocketAddr::from(([127, 0, 0, 1], 0)));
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
        for (i, from) in self.members.iter().enumerate() {
            for to in &self.members[i + 1..] {
                let mesh = || VmClusterError::Mesh {
                    from: from.name(),
                    to: to.name(),
                };
                if !from.connect(&to.name()).await.map_err(|_| mesh())? {
                    return Err(mesh());
                }
            }
        }
        let deadline = Instant::now() + MESH_TIMEOUT;
        for from in &self.members {
            for to in &self.members {
                if from.name() == to.name() {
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

    /// The address of the cluster's private EPMD.
    #[must_use]
    pub fn epmd_addr(&self) -> SocketAddr {
        self.epmd.address()
    }

    /// Stops every member, then the cluster's EPMD, and reports each member's
    /// shutdown outcome in declaration order.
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
