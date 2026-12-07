//! A VM's distribution hooks: the `erlang` distribution BIFs, remote signals,
//! and `net_kernel:start/1,2`, answered by the [`CoreDreamNode`] the VM runs
//! as.
//!
//! [`NodeVmHooks`] is the one set of upper-layer subsystem hooks a distributed
//! VM installs. It works for any VM that exposes its pid directory, atom table,
//! node table and identity, so the `dreamvm` CLI and an embedded host runtime
//! run distribution the same way:
//!
//! ```
//! use std::sync::{Arc, RwLock};
//! use dreamvm_core_actor::{CoreSubsystemHooks, PidSlotDirectory};
//! use dreamvm_core_heap::etf_wire::VmIdentity;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable};
//! use dreamvm_cluster::{NodeVmHooks, NodeVmIdentity, NodeVmParts};
//!
//! /// Where this VM keeps the name and creation it runs under.
//! struct Identity(RwLock<VmIdentity>);
//!
//! impl NodeVmIdentity for Identity {
//!     fn current(&self) -> VmIdentity {
//!         self.0.read().unwrap().clone()
//!     }
//!     fn adopt(&self, identity: VmIdentity) {
//!         *self.0.write().unwrap() = identity;
//!     }
//! }
//!
//! let atoms = Arc::new(AtomTable::with_bootstrap());
//! let dir = PidSlotDirectory::new(
//!     2,
//!     atoms.intern("kill"),
//!     atoms.intern("killed"),
//!     atoms.intern("noproc"),
//! );
//! let identity = VmIdentity::new(&atoms, "nonode@nohost", 0);
//! let parts = NodeVmParts {
//!     dir,
//!     atoms: Arc::clone(&atoms),
//!     nodes: Arc::new(NodeIdentityTable::new()),
//!     identity: Arc::new(Identity(RwLock::new(identity))),
//! };
//!
//! // Not distributed, and with no bring-up `net_kernel:start/1,2` cannot start a node.
//! let hooks = Arc::new(NodeVmHooks::new(parts, None, None, None));
//! assert!(hooks.node().is_none());
//! assert!(!hooks.dist_is_alive());
//! // The VM installs them once, as its upper-layer subsystem hooks.
//! let _installed: Arc<dyn CoreSubsystemHooks> = hooks;
//! ```
//!
//! A VM boots either as a fixed node ([`BootNode`]), whose listener is bound
//! before any BEAM code runs and which accepts once `net_kernel` exists, or
//! not distributed, with a [`NodeBringup`] that `net_kernel:start/1,2` uses to
//! start a node later.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::core_dist::{CoreMonitorTarget, OutboundSpawnReplyMode, RemoteWireRef};
use dreamvm_core_actor::kernel::{
    CoreCookieReply, CoreDistStartRequest, ERR_SENDER_SUSPENDED, SpawnSeqTrace,
};
use dreamvm_core_actor::{
    CoreSubsystemHooks, DetachedSeqTraceToken, DetachedTerm, PidSlotDirectory, SignalEnvelope,
    alloc_kernel_ref_id,
};
use dreamvm_core_heap::etf_wire::{EXT_KIND_PID, VmIdentity};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_DOWN, ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_PROCESS, ATOM_TRUE, AtomTable,
    HDR_EXTERNAL_ID, HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable, NodeSlot, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
};
use erly_symbols::NodeName;

use crate::core_node::{
    CoreCookieResolver, CoreDistributionRuntime, CoreDreamNode, CoreMonitorNodesOpts,
    CoreNodeTypeOpt, CorePeerCmd, CorePeerResolver, DistNodeError, MAX_MONITOR_NODES_SUBS,
    MAX_PEER_CMD_QUEUE, MAX_WIRE_FRAME_BYTES, NodeVisibility, TxAdmission, estimate_cmd_bytes,
    estimate_detached_term_bytes,
};
use crate::{EpmdLease, EpmdOwnership};

/// The VM state the hooks read and change.
pub struct NodeVmParts {
    /// The VM's pid directory.
    pub dir: Arc<PidSlotDirectory>,
    /// The VM's atom table.
    pub atoms: Arc<AtomTable>,
    /// The VM's table of node identities that pids, ports and references name.
    pub nodes: Arc<NodeIdentityTable>,
    /// The identity this VM runs under.
    pub identity: Arc<dyn NodeVmIdentity>,
}

/// The node name and creation a VM runs under, which a node started by
/// `net_kernel:start/1,2` replaces and its stop restores.
///
/// # Lock ownership
///
/// The hooks never call a provider while holding their distribution state lock:
/// a provider may ask the hooks for `node()`. Starting and stopping a node
/// instead run one at a time, so the identity a start publishes and the one a
/// stop restores cannot interleave. A provider's [`current`](Self::current) and
/// [`adopt`](Self::adopt) must still return promptly, and must not start or stop
/// a node. A dynamic node adopts its identity later, from the task that completes
/// its first handshake.
pub trait NodeVmIdentity: Send + Sync {
    /// The identity the VM runs under now.
    fn current(&self) -> VmIdentity;
    /// Makes the VM run under `identity`: `node()` and every pid, port and
    /// reference created afterwards name it.
    fn adopt(&self, identity: VmIdentity);
}

/// How a VM brings up a node for `net_kernel:start/1,2`: its cookie, EPMD,
/// listener and TLS configuration.
pub trait NodeBringup: Send + Sync + 'static {
    /// Qualifies a `net_kernel:start` name as `net_kernel:create_name/3` does
    /// (`lib/kernel/src/net_kernel.erl`).
    ///
    /// # Errors
    ///
    /// Returns the text OTP logs through `error_logger:info_msg/1` before
    /// answering `{error, badarg}`.
    fn qualify(&self, name: &str, longnames: bool) -> Result<String, &'static str>;

    /// Starts a node that only dials out (`dist_listen` false): no listener and
    /// no registration. Runs on the Tokio runtime the hooks were given.
    fn start_outbound(
        &self,
        options: NodeStartOptions,
    ) -> Pin<Box<dyn Future<Output = Result<StartedNode, NodeStartError>> + Send + '_>>;

    /// Configures a node that listens, and provides the EPMD its `epmd_module`
    /// registers with, without binding or registering: `net_kernel`'s
    /// `inet_tcp_dist` listen sequence does both in BEAM code. Runs on the Tokio
    /// runtime the hooks were given.
    fn prepare(
        &self,
        options: NodeStartOptions,
    ) -> Pin<Box<dyn Future<Output = Result<PreparedNode, NodeStartError>> + Send + '_>>;

    /// Reports that `node` now accepts connections on `listen_addr`.
    fn listening(&self, node: &CoreDreamNode, listen_addr: SocketAddr);
}

/// A node configured to listen, not yet bound or named.
pub struct PreparedNode {
    /// The node.
    pub node: Arc<CoreDreamNode>,
    /// The EPMD the VM hosts or borrows while the node runs, if any.
    pub epmd_lease: Option<EpmdLease>,
    /// The ports to try when the `epmd_module` and kernel leave the choice open
    /// (`listen_port_please/2` answers `0` and no `inet_dist_listen_min` is set).
    pub default_ports: (u16, u16),
}

/// How an installed node finds where a peer listens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerResolution {
    /// Through `net_kernel`'s `epmd_module`, as `inet_tcp_dist` setup does.
    NetKernel,
    /// Through the node's own EPMD lookup, for a node no kernel runs.
    Native,
}

/// A [`PreparedNode`] while `net_kernel` binds and registers it.
struct PendingNode {
    prepared: PreparedNode,
    listener: Option<std::net::TcpListener>,
    longnames: bool,
    resolution: PeerResolution,
}

/// The completed `net_kernel:start/1,2` options a node starts with.
#[derive(Debug, Clone)]
pub struct NodeStartOptions {
    /// The qualified node name, `name@host`.
    pub qualified_name: String,
    /// Whether the node connects as a hidden node.
    pub hidden: bool,
    /// `net_ticktime`.
    pub net_ticktime: Duration,
    /// `net_tickintensity`.
    pub tick_intensity: u32,
    /// `dist_listen`: whether the node accepts connections and registers with
    /// EPMD. Without it the node only dials out, and one named `undefined@Host`
    /// takes its name from the first peer it reaches.
    pub listen: bool,
    /// Whether the registrar is OTP's `erl_epmd`, so a listening node needs the
    /// EPMD the VM hosts or borrows. A custom `epmd_module` needs none.
    pub erl_epmd: bool,
}

/// Why a [`NodeBringup`] produced no node: the reason `net_kernel:start` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeStartError(pub String);

/// A node whose listener is bound and whose name is registered, not yet accepting.
pub struct BoundNode {
    node: Arc<CoreDreamNode>,
    epmd_lease: Option<EpmdLease>,
    listen_addr: SocketAddr,
    epmd_addr: SocketAddr,
}

impl BoundNode {
    /// Pairs a node that is listening on `listen_addr` with the EPMD it
    /// registered with at `epmd_addr` (`None` when the VM borrows no lease,
    /// as with a fixed `ERL_DIST_PORT`).
    #[must_use]
    pub fn new(
        node: Arc<CoreDreamNode>,
        epmd_lease: Option<EpmdLease>,
        listen_addr: SocketAddr,
        epmd_addr: SocketAddr,
    ) -> Self {
        Self {
            node,
            epmd_lease,
            listen_addr,
            epmd_addr,
        }
    }

    /// The node.
    #[must_use]
    pub fn node(&self) -> &Arc<CoreDreamNode> {
        &self.node
    }

    /// The address the distribution listener is bound to.
    #[must_use]
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// The EPMD the name is registered with.
    #[must_use]
    pub fn epmd_addr(&self) -> SocketAddr {
        self.epmd_addr
    }

    /// Whether this VM hosts that EPMD itself, or borrows one (`None` without a lease).
    #[must_use]
    pub fn epmd_ownership(&self) -> Option<EpmdOwnership> {
        self.epmd_lease.as_ref().map(EpmdLease::ownership)
    }

    /// Starts the accept loop. Must run inside a Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns the listener error when the accept loop cannot start.
    pub fn accept(self) -> Result<StartedNode, DistNodeError> {
        let runtime = CoreDistributionRuntime::start_arc(Arc::clone(&self.node), self.epmd_lease)?;
        Ok(StartedNode {
            node: self.node,
            runtime,
        })
    }
}

/// A node that is listening and accepting connections.
pub struct StartedNode {
    /// The node.
    pub node: Arc<CoreDreamNode>,
    /// Its accept loop and EPMD lease.
    pub runtime: CoreDistributionRuntime,
}

/// A node the VM boots as, fixed for the VM's life.
pub enum BootNode {
    /// A node already bound and registered natively. It accepts connections once
    /// `net_kernel` starts, or when [`NodeVmHooks::ensure_boot_accepting`] is
    /// called.
    Bound {
        /// The bound node.
        bound: BoundNode,
        /// Whether the node uses long names (`-name`) rather than short (`-sname`).
        longnames: bool,
    },
    /// A node `kernel`'s `net_kernel` binds and registers through its
    /// `epmd_module`, as an OTP boot does; until then the VM is `nonode@nohost`.
    /// A boot that starts no `net_sup` hands it to the bare `net_kernel`, which
    /// starts the registrar itself and runs the same sequence.
    Prepared {
        /// The configured node.
        prepared: PreparedNode,
        /// Whether the node uses long names (`-name`) rather than short (`-sname`).
        longnames: bool,
    },
}

/// The subsystem hooks of a VM that runs, or can start, a distribution node.
/// Auto-connect admits a bounded amount of pending work across all peers. A send
/// waits for capacity or reports `nosuspend` when requested. With suspension
/// allowed, a send larger than the entire pending byte budget reports `system_limit`.
pub struct NodeVmHooks {
    dir: Arc<PidSlotDirectory>,
    dist: Arc<DistSlot>,
    tokio_handle: Option<tokio::runtime::Handle>,
    nodes_table: Arc<NodeIdentityTable>,
    /// Signals to nodes whose auto-connect is in flight, in send order.
    awaiting_connection: Arc<Mutex<PendingConnections>>,
    next_unlink_id: AtomicU64,
}

impl NodeVmHooks {
    /// Hooks for a VM that boots as `boot`, or not distributed when `boot` is
    /// `None`. `net_kernel:start/1,2` starts a node through `bringup`, which also
    /// qualifies the name `kernel`'s `net_sup` gives a boot node; without one, a
    /// VM that is not distributed answers `not_supported`. Every network
    /// operation runs on `tokio`; without it the VM cannot connect or start a node.
    #[must_use]
    pub fn new(
        parts: NodeVmParts,
        boot: Option<BootNode>,
        bringup: Option<Arc<dyn NodeBringup>>,
        tokio: Option<tokio::runtime::Handle>,
    ) -> Self {
        let state = match boot {
            Some(BootNode::Bound { bound, longnames }) => {
                parts
                    .nodes
                    .set_local(bound.node.local_name().as_str(), bound.node.creation());
                DistState {
                    node: Some(Arc::clone(&bound.node)),
                    longnames: Some(longnames),
                    boot_bound: Some(bound),
                    ..DistState::default()
                }
            }
            Some(BootNode::Prepared {
                prepared,
                longnames,
            }) => DistState {
                boot_prepared: Some((prepared, longnames)),
                ..DistState::default()
            },
            None => DistState::default(),
        };
        let net_kernel_requests = Arc::new(NetKernelRequests {
            cookies: Mutex::new(HashMap::new()),
            addresses: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(1),
            dir: Arc::clone(&parts.dir),
            atoms: Arc::clone(&parts.atoms),
        });
        let remote_monitors = Arc::new(Mutex::new(HashMap::new()));
        if let Some(node) = &state.node {
            node.set_cookie_resolver(
                Arc::clone(&net_kernel_requests) as Arc<dyn CoreCookieResolver>
            );
            DistSlot::retire_monitors_with(node, &remote_monitors);
        }
        Self {
            dir: Arc::clone(&parts.dir),
            dist: Arc::new(DistSlot {
                state: Mutex::new(state),
                transition: Arc::new(Mutex::new(())),
                bringup,
                dir: parts.dir,
                nodes: Arc::clone(&parts.nodes),
                identity: parts.identity,
                atoms: parts.atoms,
                net_kernel_requests,
                remote_monitors,
            }),
            tokio_handle: tokio,
            nodes_table: parts.nodes,
            awaiting_connection: Arc::new(Mutex::new(PendingConnections::default())),
            next_unlink_id: AtomicU64::new(1),
        }
    }
}

/// The node this VM currently runs as.
///
/// A boot node is fixed when the hooks are installed. With an on-demand
/// configuration, `net_kernel:start/1,2` publishes a node here and the
/// `net_kernel` child's termination withdraws it again.
struct DistSlot {
    state: Mutex<DistState>,
    /// Held while a node starts or stops, around the identity provider's calls
    /// that run outside `state`, so those transitions never interleave. Taken
    /// before `state`, never while holding it.
    transition: Arc<Mutex<()>>,
    bringup: Option<Arc<dyn NodeBringup>>,
    dir: Arc<PidSlotDirectory>,
    nodes: Arc<NodeIdentityTable>,
    identity: Arc<dyn NodeVmIdentity>,
    atoms: Arc<AtomTable>,
    net_kernel_requests: Arc<NetKernelRequests>,
    /// Remote monitors by reference, from setup through the end of the monitor.
    remote_monitors: Arc<Mutex<HashMap<u64, RemoteMonitor>>>,
}

/// The request a remote monitor sends once its connection is up.
struct MonitorSetup<'a> {
    peer: &'a NodeName,
    watcher: RawWord,
    target: CoreMonitorTarget,
    mon_ref_id: u64,
    tag: Option<DetachedTerm>,
}

#[derive(Debug, PartialEq, Eq)]
enum Arming {
    Armed,
    /// The monitor was demonitored (or its watcher exited) while it waited.
    Cancelled,
    /// There is no connection to carry the request: the watcher hears `noconnection`.
    Failed,
}

/// Sends the monitor request of a row that waited for its connection. Arming
/// under the row lock orders it against a demonitor: that either cancelled the
/// row first, so nothing is sent, or finds it armed and releases the peer's monitor.
fn arm_remote_monitor(
    monitors: &Mutex<HashMap<u64, RemoteMonitor>>,
    node: Option<&CoreDreamNode>,
    setup: MonitorSetup<'_>,
) -> Arming {
    let mut rows = lock_any(monitors);
    let Some(row) = rows.get_mut(&setup.mon_ref_id) else {
        return Arming::Cancelled;
    };
    let armed = node.is_some_and(|n| {
        n.monitor_p(
            setup.peer,
            setup.watcher,
            setup.target,
            setup.mon_ref_id,
            setup.tag,
        )
        .is_ok()
    });
    if armed {
        row.armed = true;
        Arming::Armed
    } else {
        rows.remove(&setup.mon_ref_id);
        Arming::Failed
    }
}

/// A remote monitor the hooks track by reference. It is `armed` once the
/// connection it waited on delivered the monitor request to the peer; a
/// demonitor that arrives earlier cancels the setup instead. The row ends with
/// a demonitor, the watcher's exit, or the peer ending the monitor itself.
///
/// A `spawn_monitor` request makes its row at once and `armed`, with no
/// `target`: the monitored process is the one the peer spawns, and only the
/// peer's monitor table records it.
#[derive(Clone)]
struct RemoteMonitor {
    peer: NodeName,
    target: Option<CoreMonitorTarget>,
    watcher: RawWord,
    armed: bool,
}

impl RemoteMonitor {
    /// Ends this monitor at the peer, for a watcher that no longer wants it.
    fn release(&self, node: &CoreDreamNode, watcher: RawWord, mon_ref_id: u64) {
        let _ = match self.target {
            Some(target) => node.demonitor_p(&self.peer, watcher, target, mon_ref_id),
            None => node.demonitor_ref(&self.peer, watcher, mon_ref_id),
        };
    }
}

/// The questions native distribution asks this VM's `net_kernel` process, each a
/// `{Tag, Id, Node}` message it answers through a `dreamvm_internal` BIF:
///
/// - a handshake's cookie (`dreamvm_cookie_request`, `cookie_reply/2`), which
///   `auth:get_cookie(Node)` decides;
/// - a dial's peer address (`dreamvm_address_request`, `address_reply/2`), which
///   the `epmd_module`'s `address_please/3` and `port_please/2` decide, as
///   `inet_tcp_dist`'s setup asks them.
///
/// A VM without a `net_kernel` process keeps its node's own cookie table.
struct NetKernelRequests {
    cookies: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<CoreCookieReply>>>,
    addresses: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Option<SocketAddr>>>>,
    next_request: AtomicU64,
    dir: Arc<PidSlotDirectory>,
    atoms: Arc<AtomTable>,
}

impl NetKernelRequests {
    fn answer_cookie(&self, req_id: u64, reply: CoreCookieReply) {
        let waiter = lock_dist(&self.cookies).remove(&req_id);
        if let Some(waiter) = waiter {
            let _ = waiter.send(reply);
        }
    }

    fn answer_address(&self, req_id: u64, address: Option<SocketAddr>) {
        let waiter = lock_dist(&self.addresses).remove(&req_id);
        if let Some(waiter) = waiter {
            let _ = waiter.send(address);
        }
    }

    /// Sends `{tag, Id, Peer}` to `net_kernel`, registering `waiter` under `Id`
    /// first. Returns `false`, registering nothing, when no `net_kernel` runs.
    fn ask<T>(
        &self,
        tag: &str,
        peer: &NodeName,
        waiters: &Mutex<HashMap<u64, tokio::sync::oneshot::Sender<T>>>,
        waiter: tokio::sync::oneshot::Sender<T>,
    ) -> bool {
        let Some(net_kernel) = self.dir.whereis_name(self.atoms.intern("net_kernel")) else {
            return false;
        };
        let req_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        lock_dist(waiters).insert(req_id, waiter);
        let request = self.atoms.intern(tag);
        let peer_atom = self.atoms.intern(peer.as_str());
        let payload = build_detached_tuple_on_fresh_owner(|owner| {
            alloc_tuple_on_owner(
                owner,
                &[
                    RawWord::atom(request),
                    RawWord::small(req_id as i64),
                    RawWord::atom(peer_atom),
                ],
            )
        });
        let _ = self.dir.send_signal(
            net_kernel,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
        true
    }
}

impl CorePeerResolver for NetKernelRequests {
    fn address_of(
        &self,
        peer: &NodeName,
    ) -> Pin<Box<dyn Future<Output = Option<SocketAddr>> + Send>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.ask("dreamvm_address_request", peer, &self.addresses, tx) {
            return Box::pin(std::future::ready(None));
        }
        Box::pin(async move { rx.await.ok().flatten() })
    }
}

impl CoreCookieResolver for NetKernelRequests {
    fn cookie_for(&self, peer: &NodeName) -> erly_dist::AcceptCookieFuture {
        use erly_dist::CookieResolverError;
        let (tx, rx) = tokio::sync::oneshot::channel();
        if !self.ask("dreamvm_cookie_request", peer, &self.cookies, tx) {
            return Box::pin(std::future::ready(Ok(None)));
        }
        Box::pin(async move {
            match rx.await {
                Ok(CoreCookieReply::Cookie(cookie)) => Ok(Some(cookie)),
                Ok(CoreCookieReply::Absent) => Ok(Some("nocookie".to_owned())),
                Ok(CoreCookieReply::Default) => Ok(None),
                Ok(CoreCookieReply::Invalid) => Err(CookieResolverError::InvalidCookie),
                Ok(CoreCookieReply::Unavailable) | Err(_) => Err(CookieResolverError::Unavailable),
            }
        })
    }
}

#[derive(Default)]
struct DistState {
    node: Option<Arc<CoreDreamNode>>,
    longnames: Option<bool>,
    /// The accept loop and EPMD lease of an on-demand node.
    runtime: Option<CoreDistributionRuntime>,
    /// A boot node not yet accepting connections.
    boot_bound: Option<BoundNode>,
    /// A boot node kernel's `net_kernel` has not yet bound and registered.
    boot_prepared: Option<(PreparedNode, bool)>,
    /// The accept loop and EPMD lease of the boot node.
    boot_runtime: Option<CoreDistributionRuntime>,
    /// The `net_kernel` process and attempt that own an in-flight bring-up.
    starting: Option<(RawWord, u64)>,
    /// The listening node an on-demand bring-up is binding and registering.
    pending: Option<PendingNode>,
    /// The identity an on-demand node replaced, restored when it stops.
    replaced_identity: Option<VmIdentity>,
    /// Whether the installed node may still record its identity, cleared when it
    /// stops so that a late handshake or dial cannot rename the VM it left.
    naming: Option<Arc<AtomicBool>>,
    /// Nodes this VM has known under earlier identities and connections, which
    /// `nodes(known)` keeps after the node that knew them is gone (OTP retains a
    /// node entry while anything refers to it).
    known_before: std::collections::BTreeSet<String>,
    /// `net_kernel:monitor_nodes/1,2` subscriptions. OTP keeps them per process,
    /// independent of distribution, so they reach every node this VM later runs as.
    node_monitors: Vec<(RawWord, CoreMonitorNodesOpts)>,
}

impl DistSlot {
    /// Has `node` drop the rows of monitors its peers end themselves.
    fn retire_monitors_with(
        node: &CoreDreamNode,
        monitors: &Arc<Mutex<HashMap<u64, RemoteMonitor>>>,
    ) {
        let monitors = Arc::clone(monitors);
        node.set_monitors_retired_listener(Arc::new(move |refs| {
            let mut rows = lock_any(&monitors);
            refs.iter()
                .copied()
                .filter(|mon_ref_id| rows.remove(mon_ref_id).is_some())
                .collect()
        }));
    }

    fn node(&self) -> Option<Arc<CoreDreamNode>> {
        lock_dist(&self.state).node.clone()
    }

    fn longnames(&self) -> Option<bool> {
        lock_dist(&self.state).longnames
    }

    /// Records a `monitor_nodes` change and applies it to the current node, if any.
    fn monitor_nodes(
        &self,
        pid: RawWord,
        flag: bool,
        opts: CoreMonitorNodesOpts,
    ) -> Result<(), u32> {
        let mut state = lock_dist(&self.state);
        if flag {
            if state.node_monitors.len() >= MAX_MONITOR_NODES_SUBS
                || state
                    .node
                    .as_ref()
                    .is_some_and(|node| !node.monitor_nodes(pid, true, opts))
            {
                return Err(self.atoms.intern("system_limit"));
            }
            state.node_monitors.push((pid, opts));
        } else {
            state.node_monitors.retain(|&(p, o)| p != pid || o != opts);
            if let Some(node) = &state.node {
                node.monitor_nodes(pid, false, opts);
            }
        }
        Ok(())
    }

    /// Answers `{Ref, Result}` to the `dreamvm_net_kernel` caller.
    fn reply(&self, caller_pid: RawWord, ref_id: u64, result: DistReply) {
        let atoms = &self.atoms;
        let payload = build_detached_tuple_on_fresh_owner(|owner| {
            let result_w = match result {
                DistReply::Ok => RawWord::atom(ATOM_OK),
                DistReply::Listen(node_atom) => alloc_tuple_on_owner(
                    owner,
                    &[
                        RawWord::atom(atoms.intern("listen")),
                        RawWord::atom(node_atom),
                    ],
                ),
                DistReply::Connected(up) => RawWord::atom(if up { ATOM_TRUE } else { ATOM_FALSE }),
                DistReply::InfoMsg(text) => {
                    let text_w = alloc_charlist_on_owner(owner, text.as_bytes());
                    let reason = alloc_tuple_on_owner(
                        owner,
                        &[RawWord::atom(atoms.intern("info_msg")), text_w],
                    );
                    alloc_tuple_on_owner(owner, &[RawWord::atom(ATOM_ERROR), reason])
                }
                DistReply::Failed(text) => {
                    let text_w = alloc_charlist_on_owner(owner, text.as_bytes());
                    alloc_tuple_on_owner(owner, &[RawWord::atom(ATOM_ERROR), text_w])
                }
            };
            let ref_w = alloc_local_ref_on_owner(owner, ref_id);
            alloc_tuple_on_owner(owner, &[ref_w, result_w])
        });
        let _ = self.dir.send_signal(
            caller_pid,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
    }

    /// Publishes `started` as this VM's node, or reports why there is none.
    fn finish_start(
        &self,
        caller_pid: RawWord,
        attempt: u64,
        ref_id: u64,
        longnames: bool,
        started: Result<StartedNode, NodeStartError>,
    ) {
        let transition = lock_any(&self.transition);
        let reservation = (caller_pid, attempt);
        if lock_dist(&self.state).starting != Some(reservation) {
            return;
        }
        match started {
            Ok(started) => {
                // The reservation holds through publication, so that no second
                // start begins while this one installs.
                self.install(
                    &transition,
                    started,
                    longnames,
                    PeerResolution::NetKernel,
                    Some(reservation),
                );
                drop(transition);
                self.reply(caller_pid, ref_id, DistReply::Ok);
            }
            Err(error) => {
                self.release_start(Some(reservation));
                drop(transition);
                let reply = Self::start_error_reply(error);
                self.reply(caller_pid, ref_id, reply);
            }
        }
    }

    /// Ends `reservation`'s hold on starting a node, unless the start was
    /// already abandoned and another one took its place.
    fn release_start(&self, reservation: Option<(RawWord, u64)>) {
        let mut state = lock_dist(&self.state);
        if reservation.is_some() && state.starting == reservation {
            state.starting = None;
        }
    }

    /// Makes `started` this VM's node: `node()` and new pids name it, and its
    /// `monitor_nodes` subscribers hear it come up. The identity provider runs
    /// before the node is published, outside the state lock, under the
    /// `transition` lock the caller holds. The start `reservation` ends with the
    /// publication.
    fn install(
        &self,
        _transition: &std::sync::MutexGuard<'_, ()>,
        started: StartedNode,
        longnames: bool,
        resolution: PeerResolution,
        reservation: Option<(RawWord, u64)>,
    ) {
        let name = started.node.local_name().as_str().to_owned();
        let previous = self
            .atoms
            .resolve(self.dir.local_node_atom())
            .unwrap_or_else(|| "nonode@nohost".to_owned());
        let replaced = self.identity.current();
        // Recording the node's identity runs under `transition`, as stopping does,
        // so that a handshake or a dial that outlives the node cannot rename the VM
        // that replaced it.
        let active = Arc::new(AtomicBool::new(true));
        {
            let fence = (Arc::clone(&self.transition), Arc::clone(&active));
            let identity = Arc::clone(&self.identity);
            let nodes = Arc::clone(&self.nodes);
            let atoms = Arc::clone(&self.atoms);
            started
                .node
                .set_name_assigned_listener(Arc::new(move |name, creation| {
                    let _transition = lock_any(&fence.0);
                    if fence.1.load(Ordering::Acquire) {
                        nodes.set_local(name.as_str(), creation);
                        identity.adopt(VmIdentity::new(&atoms, name.as_str(), creation));
                    }
                }));
        }
        // A dynamic node's `node()` stays as it is until the first peer names it, as
        // `dist_util` calls `erlang:setnode/3` once the `named:` status arrives.
        if !started.node.awaits_dynamic_name() {
            let creation = started.node.creation();
            self.nodes.set_local(&name, creation);
            self.identity
                .adopt(VmIdentity::new(&self.atoms, &name, creation));
        }
        started.node.set_cookie_resolver(
            Arc::clone(&self.net_kernel_requests) as Arc<dyn CoreCookieResolver>
        );
        Self::retire_monitors_with(&started.node, &self.remote_monitors);
        if resolution == PeerResolution::NetKernel {
            started.node.set_peer_resolver(
                Arc::clone(&self.net_kernel_requests) as Arc<dyn CorePeerResolver>
            );
        }
        let mut state = lock_dist(&self.state);
        state.known_before.insert(previous);
        state.replaced_identity = Some(replaced);
        let requested = state.node_monitors.len();
        state
            .node_monitors
            .retain(|&(pid, opts)| started.node.monitor_nodes(pid, true, opts));
        if state.node_monitors.len() < requested {
            tracing::warn!("node monitor replay encountered a full subscription table");
        }
        started.node.notify_local_nodeup();
        state.node = Some(started.node);
        state.longnames = Some(longnames);
        state.runtime = Some(started.runtime);
        state.naming = Some(active);
        if reservation.is_some() && state.starting == reservation {
            state.starting = None;
        }
    }

    /// Holds `prepared` for `net_kernel` to bind and register, or reports why
    /// there is none.
    fn finish_prepare(
        &self,
        caller_pid: RawWord,
        attempt: u64,
        ref_id: u64,
        longnames: bool,
        prepared: Result<PreparedNode, NodeStartError>,
    ) {
        let mut state = lock_dist(&self.state);
        if state.starting != Some((caller_pid, attempt)) {
            return;
        }
        let reply = match prepared {
            Ok(prepared) => {
                let node_atom = self.atoms.intern(prepared.node.local_name().as_str());
                state.pending = Some(PendingNode {
                    prepared,
                    listener: None,
                    longnames,
                    resolution: PeerResolution::NetKernel,
                });
                DistReply::Listen(node_atom)
            }
            Err(error) => {
                state.starting = None;
                Self::start_error_reply(error)
            }
        };
        drop(state);
        self.reply(caller_pid, ref_id, reply);
    }

    fn start_error_reply(NodeStartError(text): NodeStartError) -> DistReply {
        tracing::warn!("net_kernel:start distribution bring-up failed: {text}");
        DistReply::Failed(text)
    }
}

/// What `net_kernel:start/1,2` hears back from the distribution owner.
enum DistReply {
    Ok,
    /// `net_kernel` binds and registers this node next.
    Listen(u32),
    /// Whether a `net_kernel:connect_node/1` attempt left the node connected.
    Connected(bool),
    /// The name was refused with this `error_logger:info_msg/1` text.
    InfoMsg(&'static str),
    /// The bring-up failed for this reason.
    Failed(String),
}

/// A signal waiting for its node's connection; `None` when the connection failed.
type OnConnection = Box<dyn FnOnce(Option<&CoreDreamNode>) + Send>;

enum PendingOperation {
    Callback(OnConnection),
    Send(Box<CorePeerCmd>),
}

enum ConnectionAdmission<T> {
    Ready(T),
    Queued,
    Unavailable(T),
    Full(T),
}

#[derive(Default)]
struct PendingConnections {
    by_peer: HashMap<NodeName, Vec<(usize, PendingOperation)>>,
    count: usize,
    bytes: usize,
    waiting_senders: HashSet<RawWord>,
}

impl PendingConnections {
    fn admit<T>(
        &mut self,
        peer: &NodeName,
        bytes: usize,
        op: T,
        into_pending: impl FnOnce(T) -> PendingOperation,
    ) -> ConnectionAdmission<T> {
        if self.count >= MAX_PEER_CMD_QUEUE || bytes > MAX_WIRE_FRAME_BYTES - self.bytes {
            return ConnectionAdmission::Full(op);
        }
        self.count += 1;
        self.bytes += bytes;
        self.by_peer
            .entry(peer.clone())
            .or_default()
            .push((bytes, into_pending(op)));
        ConnectionAdmission::Queued
    }

    async fn complete(
        pending: &Mutex<Self>,
        peer: &NodeName,
        node: Option<&CoreDreamNode>,
        dir: &PidSlotDirectory,
    ) {
        loop {
            let batch = {
                let mut pending = lock_any(pending);
                let Some(queue) = pending.by_peer.get_mut(peer) else {
                    return;
                };
                if queue.is_empty() {
                    pending.by_peer.remove(peer);
                    return;
                }
                // Keep the entry until all batches finish so new operations cannot overtake.
                core::mem::take(queue)
            };
            let count = batch.len();
            let mut bytes = 0;
            for (charge, op) in batch {
                bytes += charge;
                match op {
                    PendingOperation::Callback(op) => op(node),
                    PendingOperation::Send(cmd) => {
                        if let Some(node) = node
                            && let Err(error) = node.send_pending_vm_command(peer, *cmd).await
                        {
                            tracing::debug!(%peer, %error, "pending distribution send ended before peer admission");
                        }
                    }
                }
            }
            let waiting_senders = {
                let mut pending = lock_any(pending);
                pending.count -= count;
                pending.bytes -= bytes;
                core::mem::take(&mut pending.waiting_senders)
            };
            for pid in waiting_senders {
                let _ = dir.send_signal(pid, SignalEnvelope::PollHome);
            }
        }
    }
}

fn lock_any<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_dist<T>(state: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn alloc_charlist_on_owner(owner: &mut RegionOwner, bytes: &[u8]) -> RawWord {
    let mut list = RawWord::NIL;
    for &b in bytes.iter().rev() {
        list = alloc_cons_on_owner(owner, RawWord::small(i64::from(b)), list);
    }
    list
}

impl NodeVmHooks {
    /// The node this VM runs as, if distributed.
    pub fn node(&self) -> Option<Arc<CoreDreamNode>> {
        self.dist.node()
    }

    /// Starts accepting on a boot node whose `net_kernel` child never attached
    /// (a boot without OTP's `net_sup`). Must run inside the Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns the listener error when the accept loop cannot start.
    pub fn ensure_boot_accepting(&self) -> Result<(), DistNodeError> {
        let mut state = lock_dist(&self.dist.state);
        if let Some(bound) = state.boot_bound.take() {
            state.boot_runtime = Some(bound.accept()?.runtime);
        }
        Ok(())
    }

    /// Ends every distribution runtime still running when the VM exits. Returns
    /// whether one ran and whether it owned an embedded EPMD.
    pub async fn finish_shutdown(&self) -> Option<bool> {
        let runtimes: Vec<CoreDistributionRuntime> = {
            let mut state = lock_dist(&self.dist.state);
            state.boot_bound = None;
            state.boot_prepared = None;
            state.starting = None;
            state.pending = None;
            [state.boot_runtime.take(), state.runtime.take()]
                .into_iter()
                .flatten()
                .collect()
        };
        let mut ran = None;
        for runtime in runtimes {
            let embedded = runtime
                .epmd_lease()
                .is_some_and(|l| l.ownership() == EpmdOwnership::Embedded);
            runtime.finish_shutdown().await;
            ran = Some(ran.unwrap_or(false) || embedded);
        }
        ran
    }

    /// Synchronously aborts any remaining distribution runtime and signals its
    /// EPMD lease when teardown runs on a single-threaded Tokio reactor that
    /// cannot block waiting for a background task on itself.
    pub fn abort_shutdown(&self) {
        let mut state = lock_dist(&self.dist.state);
        state.boot_bound = None;
        state.boot_prepared = None;
        state.starting = None;
        state.pending = None;
        let _ = state.boot_runtime.take();
        let _ = state.runtime.take();
    }
}

impl NodeVmHooks {
    /// A send to a busy connection (`erts_dsig_prepare` / `erts_dsig_send`):
    /// `nosuspend` refuses it, and otherwise the sender suspends, reporting
    /// `busy_dist_port` to the system monitors, and re-runs the send once the
    /// connection drains. `None` when the connection is not busy.
    fn busy_status(
        &self,
        node: &CoreDreamNode,
        peer: &NodeName,
        caller_pid: RawWord,
        nosuspend: bool,
    ) -> Option<Result<&'static str, u32>> {
        if !node.is_busy(peer, caller_pid) {
            return None;
        }
        if nosuspend {
            return Some(Ok("nosuspend"));
        }
        if !node.suspend_if_busy(peer, caller_pid) {
            return None;
        }
        self.report_busy_dist_port(caller_pid, peer);
        Some(Err(ERR_SENDER_SUSPENDED))
    }

    /// `{monitor, Pid, busy_dist_port, Node}` to each `busy_dist_port` system
    /// monitor. DREAM's connections have no controller port, so the event names
    /// the peer node where OTP names the connection's port.
    fn report_busy_dist_port(&self, pid: RawWord, peer: &NodeName) {
        use dreamvm_core_actor::port_trace::{tuple_term, word};
        use dreamvm_core_actor::trace_registry::MONITOR_BUSY_DIST_PORT;
        if self.dir.monitor_flags.get() & MONITOR_BUSY_DIST_PORT == 0 {
            return;
        }
        let receivers = self
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .busy_receivers(true);
        let node = RawWord::atom(self.dist.atoms.intern(peer.as_str()));
        for receiver in receivers {
            let payload = tuple_term(&[
                word(RawWord::atom(self.dist.atoms.intern("monitor"))),
                word(pid),
                word(RawWord::atom(self.dist.atoms.intern("busy_dist_port"))),
                word(node),
            ]);
            let _ = self
                .dir
                .send_signal(receiver, SignalEnvelope::Message { from: pid, payload });
        }
    }

    /// Whether signals to `peer` go out now: connected (or routed via a live
    /// `Core` uplink in `hub_tier` mode), with nothing queued ahead of them
    /// behind an auto-connect.
    fn is_up(&self, node: &CoreDreamNode, peer: &NodeName) -> bool {
        let ready = if node.should_route_via_core(peer) {
            node.has_connected_core_uplink()
        } else {
            node.is_connected(peer)
        };
        ready
            && !lock_any(&self.awaiting_connection)
                .by_peer
                .contains_key(peer)
    }

    /// Runs `op` on the connection (or `hub_tier` Core relay) to `peer`,
    /// auto-connecting first as `erts_dsig_prepare` does. It runs at once when
    /// the connection is up, and otherwise after the connection attempt, in the
    /// order signals were sent, so the calling scheduler never waits. `op` gets
    /// `None` when there is no connection.
    fn on_connection(
        &self,
        peer: &NodeName,
        bytes: usize,
        op: impl FnOnce(Option<&CoreDreamNode>) + Send + 'static,
    ) {
        let Some(node) = self.node() else {
            return op(None);
        };
        let outcome = self.admit_connection(&node, peer, true, op, |pending, op| {
            pending.admit(peer, bytes, op, |op| {
                PendingOperation::Callback(Box::new(op))
            })
        });
        match outcome {
            ConnectionAdmission::Ready(op) => op(Some(&node)),
            ConnectionAdmission::Full(op) | ConnectionAdmission::Unavailable(op) => op(None),
            ConnectionAdmission::Queued => {}
        }
    }

    fn admit_connection<T>(
        &self,
        node: &Arc<CoreDreamNode>,
        peer: &NodeName,
        may_start: bool,
        op: T,
        admit: impl FnOnce(&mut PendingConnections, T) -> ConnectionAdmission<T>,
    ) -> ConnectionAdmission<T> {
        let mut awaiting = lock_any(&self.awaiting_connection);
        if awaiting.by_peer.contains_key(peer) {
            return admit(&mut awaiting, op);
        }
        let route_via_core = node.should_route_via_core(peer);
        if *peer == node.local_name()
            || (!route_via_core && node.is_connected(peer))
            || (route_via_core && node.has_connected_core_uplink())
        {
            return ConnectionAdmission::Ready(op);
        }
        let Some(rt) = self.tokio_handle.as_ref().filter(|_| may_start) else {
            return ConnectionAdmission::Unavailable(op);
        };
        let outcome = admit(&mut awaiting, op);
        if !matches!(outcome, ConnectionAdmission::Queued) {
            return outcome;
        }
        drop(awaiting);
        let awaiting = Arc::clone(&self.awaiting_connection);
        let dir = Arc::clone(&self.dir);
        let node = Arc::clone(node);
        let peer = peer.clone();
        rt.spawn(async move {
            let connected = if route_via_core {
                node.connect_topology_uplinks().await.unwrap_or(0) > 0
                    || node.has_connected_core_uplink()
            } else {
                node.connect_node(&peer).await.unwrap_or(false)
            };
            PendingConnections::complete(&awaiting, &peer, connected.then_some(&*node), &dir).await;
        });
        outcome
    }

    fn send_remote(
        &self,
        node: &Arc<CoreDreamNode>,
        peer: &NodeName,
        caller_pid: RawWord,
        noconnect: bool,
        nosuspend: bool,
        make_cmd: impl FnOnce() -> CorePeerCmd,
    ) -> Result<&'static str, u32> {
        let mut cmd;
        if !self.is_up(node, peer) {
            // The not-connected path needs the command up front: its byte
            // estimate feeds admission and a queued send keeps it.
            cmd = make_cmd();
            let bytes = estimate_cmd_bytes(&cmd);
            let can_wait = !nosuspend && bytes <= MAX_WIRE_FRAME_BYTES;
            let outcome = self.admit_connection(node, peer, !noconnect, cmd, |pending, cmd| {
                let outcome = pending.admit(peer, bytes, cmd, |cmd| {
                    PendingOperation::Send(Box::new(cmd))
                });
                // Register under the admission lock so a completing batch cannot miss this sender.
                if can_wait && matches!(outcome, ConnectionAdmission::Full(_)) {
                    pending.waiting_senders.insert(caller_pid);
                }
                outcome
            });
            match outcome {
                ConnectionAdmission::Ready(ready) => cmd = ready,
                ConnectionAdmission::Queued => return Ok("ok"),
                ConnectionAdmission::Unavailable(_) => {
                    return Ok(if noconnect { "noconnect" } else { "ok" });
                }
                ConnectionAdmission::Full(_) if nosuspend => return Ok("nosuspend"),
                ConnectionAdmission::Full(_) if can_wait => {
                    self.report_busy_dist_port(caller_pid, peer);
                    return Err(ERR_SENDER_SUSPENDED);
                }
                ConnectionAdmission::Full(_) => return Err(self.dist.atoms.intern("system_limit")),
            }
            if let Some(status) = self.busy_status(node, peer, caller_pid, nosuspend) {
                return status;
            }
        } else {
            // A busy connection refuses the send without it, so detach the
            // payload only once the send can proceed.
            if let Some(status) = self.busy_status(node, peer, caller_pid, nosuspend) {
                return status;
            }
            cmd = make_cmd();
        }
        match node.send_vm_command(peer, cmd, TxAdmission::Admit) {
            Ok(()) => Ok("ok"),
            Err(DistNodeError::TxQueueFull { .. }) if nosuspend => Ok("nosuspend"),
            Err(DistNodeError::TxQueueFull { .. }) => self
                .busy_status(node, peer, caller_pid, false)
                .unwrap_or_else(|| {
                    // Capacity returned before the sender could register for a wakeup.
                    let _ = self.dir.send_signal(caller_pid, SignalEnvelope::PollHome);
                    Err(ERR_SENDER_SUSPENDED)
                }),
            Err(DistNodeError::NotConnected { .. }) => {
                Ok(if noconnect { "noconnect" } else { "ok" })
            }
            Err(_) => Err(self.dist.atoms.intern("system_limit")),
        }
    }

    fn resolve_slot_peer(&self, slot: NodeSlot) -> Option<NodeName> {
        let (name, _creation) = self.nodes_table.resolve(slot)?;
        NodeName::parse(&name).ok()
    }
}

fn read_ext_pid_from_owner(owner: &RegionOwner, word: RawWord) -> Option<(NodeSlot, u64)> {
    if (word.0 & TAG_MASK) != TAG_BOXED {
        return None;
    }
    owner
        .with_turn_read(word, |read, _| {
            let idx = (word.0 >> 5) as usize;
            let tail = read.space_slice(word.0).get(idx..idx + 2)?;
            let hdr = tail.first()?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID
                || (HeaderWord(hdr).flags() & 0b11) != EXT_KIND_PID
            {
                return None;
            }
            let id_ser = tail.get(1)?.0;
            let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
            Some((slot, id_ser))
        })
        .flatten()
}

fn read_ext_ref_from_owner(owner: &RegionOwner, word: RawWord) -> Option<RemoteWireRef> {
    if (word.0 & TAG_MASK) != TAG_BOXED {
        return None;
    }
    owner
        .with_turn_read(word, |read, _| {
            let idx = (word.0 >> 5) as usize;
            RemoteWireRef::from_words(read.space_slice(word.0).get(idx..)?)
        })
        .flatten()
}

fn unpack_proper_list_owner(owner: &RegionOwner, list_w: RawWord) -> Option<Vec<RawWord>> {
    owner
        .with_turn_read(list_w, |read, bw| {
            let mut cur = bw;
            let mut out = Vec::new();
            let mut steps = 0usize;
            while !cur.raw().is_nil() {
                if steps > 65_536 || cur.raw().tag() != TAG_CONS {
                    return None;
                }
                let (h, t) = read.as_cons(cur)?;
                out.push(h.raw());
                cur = t;
                steps += 1;
            }
            Some(out)
        })
        .flatten()
}

pub(crate) fn build_detached_tuple_on_fresh_owner(
    words_fn: impl FnOnce(&mut RegionOwner) -> RawWord,
) -> DetachedTerm {
    let mut owner = RegionOwner::with_capacity(128, 32);
    let root = words_fn(&mut owner);
    DetachedTerm::from_owner(&mut owner, root)
}

fn ensure_young_words(owner: &mut RegionOwner, needed: usize) {
    let required = owner.young_top + needed;
    if required > owner.young.len() {
        owner
            .young
            .resize(required.next_power_of_two().max(64), RawWord(0));
    }
}

/// A seq_trace token as it crosses the wire: `{Flags, Label, Serial, From, LastCnt}`.
pub(crate) fn wire_seq_token(token: &DetachedSeqTraceToken) -> DetachedTerm {
    build_detached_tuple_on_fresh_owner(|owner| {
        let label = token.label.materialize_into(owner);
        let sender = token.sender.materialize_into(owner);
        alloc_tuple_on_owner(
            owner,
            &[
                RawWord::small(i64::from(token.flags)),
                label,
                RawWord::small(token.serial as i64),
                sender,
                RawWord::small(token.lastcnt as i64),
            ],
        )
    })
}

/// `{seq_trace, Label, {Kind, {LastCnt, Serial}, From, To, Msg}}`, as
/// `seq_trace_output` reports an event (`erl_trace.c`), with a fourth
/// timestamp element when `token`'s flags ask for one, as `erl_tracer` appends
/// it. The event carries `token`'s label.
pub(crate) fn seq_trace_event(
    atoms: &AtomTable,
    token: &DetachedSeqTraceToken,
    kind: &str,
    (lastcnt, serial): (u64, u64),
    from: &DetachedTerm,
    to: &DetachedTerm,
    msg: &DetachedTerm,
) -> DetachedTerm {
    build_detached_tuple_on_fresh_owner(|owner| {
        let counters = alloc_tuple_on_owner(
            owner,
            &[
                RawWord::small(lastcnt as i64),
                RawWord::small(serial as i64),
            ],
        );
        let from_w = from.materialize_into(owner);
        let to_w = to.materialize_into(owner);
        let msg_w = msg.materialize_into(owner);
        let info = alloc_tuple_on_owner(
            owner,
            &[
                RawWord::atom(atoms.intern(kind)),
                counters,
                from_w,
                to_w,
                msg_w,
            ],
        );
        let label = token.label.materialize_into(owner);
        let seq_trace = RawWord::atom(atoms.intern("seq_trace"));
        match dreamvm_core_actor::TraceStamp::for_seq_token(token.flags) {
            Some(stamp) => {
                let stamp = stamp.alloc(owner);
                alloc_tuple_on_owner(owner, &[seq_trace, label, info, stamp])
            }
            None => alloc_tuple_on_owner(owner, &[seq_trace, label, info]),
        }
    })
}

fn alloc_local_ref_on_owner(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
    ensure_young_words(owner, 2);
    let top = owner.young_top;
    owner.young[top] = RawWord::local_ref_header();
    owner.young[top + 1] = RawWord(ref_id);
    owner.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

pub(crate) fn alloc_tuple_on_owner(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    ensure_young_words(owner, 1 + elems.len());
    owner.try_alloc_tuple(elems).unwrap_or(RawWord::NIL)
}

fn alloc_cons_on_owner(owner: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
    ensure_young_words(owner, 2);
    owner.try_alloc_cons(head, tail).unwrap_or(RawWord::NIL)
}

impl CoreSubsystemHooks for NodeVmHooks {
    fn on_actor_exit(
        &self,
        dead_pid: RawWord,
        _reason_atom: u32,
        reason: &DetachedTerm,
        seq_token: Option<&DetachedSeqTraceToken>,
    ) {
        let starting = |state: &DistState| state.starting.is_some_and(|(pid, _)| pid == dead_pid);
        lock_dist(&self.dist.state)
            .node_monitors
            .retain(|&(pid, _)| pid != dead_pid);
        if starting(&lock_dist(&self.dist.state)) {
            // The `net_kernel` bringing a node up died before publishing it, as
            // OTP's half-started distribution dies with its `net_kernel`: the
            // listener and EPMD lease close, and a later start begins afresh.
            // Publication validates its reservation and installs under
            // `transition`, so ending it there keeps a start from being
            // published after it was validated but before it was installed.
            let _transition = lock_any(&self.dist.transition);
            let mut state = lock_dist(&self.dist.state);
            if starting(&state) {
                state.starting = None;
                state.pending = None;
            }
        }
        lock_any(&self.awaiting_connection)
            .waiting_senders
            .remove(&dead_pid);
        let released: Vec<(u64, RemoteMonitor)> = {
            let mut rows = lock_any(&self.dist.remote_monitors);
            let ended: Vec<u64> = rows
                .iter()
                .filter(|(_, row)| row.watcher == dead_pid)
                .map(|(&mon_ref_id, _)| mon_ref_id)
                .collect();
            ended
                .into_iter()
                .filter_map(|mon_ref_id| rows.remove(&mon_ref_id).map(|row| (mon_ref_id, row)))
                .collect()
        };
        if let Some(node) = self.node() {
            for (mon_ref_id, row) in released.into_iter().filter(|(_, row)| row.armed) {
                row.release(&node, dead_pid, mon_ref_id);
            }
            node.notify_local_process_exit(dead_pid, reason.clone(), seq_token.cloned());
        }
    }

    fn dist_is_alive(&self) -> bool {
        self.node().is_some()
    }

    fn dist_remote_monitor_target(&self, mon_ref_id: u64) -> Option<DetachedTerm> {
        let RemoteMonitor { peer, target, .. } = lock_any(&self.dist.remote_monitors)
            .get(&mon_ref_id)
            .cloned()?;
        let target = target?;
        let mut slab = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
        let root = match target {
            CoreMonitorTarget::Pid {
                node_slot,
                packed_id_serial,
            } => crate::core_node::alloc_external_pid_into_slab(
                &mut slab,
                node_slot,
                packed_id_serial,
            ),
            CoreMonitorTarget::RegisteredName { name_atom } => crate::core_node::alloc_slab_tuple(
                &mut slab,
                &[
                    RawWord::atom(name_atom),
                    RawWord::atom(self.dist.atoms.intern(peer.as_str())),
                ],
            ),
        };
        Some(crate::core_dist::detached_slab_to_term(slab, root))
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.dist.longnames()
    }

    fn dist_get_net_ticktime(&self) -> u64 {
        self.node()
            .map_or(60, |n| n.net_ticktime().as_secs().max(1))
    }

    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        let Some(node) = self.node() else {
            return "ignored";
        };
        let clamped = secs.max(1);
        if node.net_ticktime().as_secs() == clamped {
            return "unchanged";
        }
        node.set_net_ticktime(Duration::from_secs(clamped));
        "change_initiated"
    }

    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        let kinds: Vec<NodeVisibility> = match filter_words {
            None => vec![NodeVisibility::Visible],
            Some(words) => {
                let mut v = Vec::with_capacity(words.len());
                for &w in words {
                    let a = w.as_atom().ok_or(ATOM_BADARG)?;
                    let kind = match atoms.resolve(a).as_deref() {
                        Some("visible") => NodeVisibility::Visible,
                        Some("hidden") => NodeVisibility::Hidden,
                        Some("connected") => NodeVisibility::Connected,
                        Some("this") => NodeVisibility::This,
                        Some("known") => NodeVisibility::Known,
                        _ => return Err(ATOM_BADARG),
                    };
                    v.push(kind);
                }
                v
            }
        };
        let mut out: Vec<u32> = if let Some(node) = self.node() {
            node.nodes_list(&kinds)
                .into_iter()
                .map(|n| atoms.intern(n.as_str()))
                .collect()
        } else if kinds
            .iter()
            .any(|k| matches!(k, NodeVisibility::This | NodeVisibility::Known))
        {
            let cur = self.dir.local_node_atom();
            vec![if cur != 0 {
                cur
            } else {
                atoms.intern("nonode@nohost")
            }]
        } else {
            Vec::new()
        };
        if kinds.contains(&NodeVisibility::Known) {
            let before = lock_dist(&self.dist.state).known_before.clone();
            for name in before {
                let atom = atoms.intern(&name);
                if !out.contains(&atom) {
                    out.push(atom);
                }
            }
        }
        Ok(out)
    }

    fn dist_connect_node(
        &self,
        caller_pid: RawWord,
        reply_ref_id: u64,
        node_atom: u32,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if self.node().is_none() {
            return Err(atoms.intern("not_supported"));
        }
        let peer = atoms
            .resolve(node_atom)
            .filter(|name| name != "nonode@nohost")
            .and_then(|name| NodeName::parse(&name).ok());
        let Some(peer) = peer else {
            self.dist
                .reply(caller_pid, reply_ref_id, DistReply::Connected(false));
            return Ok(());
        };
        let dist = Arc::clone(&self.dist);
        self.on_connection(&peer, 0, move |node| {
            dist.reply(
                caller_pid,
                reply_ref_id,
                DistReply::Connected(node.is_some()),
            );
        });
        Ok(())
    }

    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return Ok(atoms.intern("ignored"));
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Ok(atoms.intern("false"));
        };
        if name_str == node.local_name().as_str() {
            return Ok(atoms.intern("ignored"));
        }
        let Ok(peer) = NodeName::parse(&name_str) else {
            return Ok(atoms.intern("false"));
        };
        if node.begin_disconnect(&peer, rt).is_none() {
            return Ok(atoms.intern("false"));
        }
        Ok(atoms.intern("true"))
    }

    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: &[RawWord],
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let [map_w] = *opts
            && let Some(parsed) = parse_monitor_nodes_map(heap, atoms, map_w)?
        {
            return self.dist.monitor_nodes(caller_pid, flag, parsed);
        }
        let parsed = parse_monitor_nodes_list(heap, atoms, opts)?;
        self.dist.monitor_nodes(caller_pid, flag, parsed)
    }

    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.dist_monitor_node_opts(caller_pid, node_atom, flag, false, atoms)
    }

    fn dist_monitor_node_opts(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        _allow_passive_connect: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return dreamvm_core_actor::monitor_node_when_not_alive(node_atom, atoms);
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Err(ATOM_BADARG);
        };
        match NodeName::parse(&name_str) {
            // `allow_passive_connect` only lets a node with `dist_auto_connect`
            // `never` connect for the watch; this node always auto-connects.
            Ok(peer) => {
                node.monitor_node(caller_pid, &peer, flag);
                // Arming a watch on a node that is not connected starts the
                // auto-connect it waits on (`erts_dsig_prepare`'s PENDING arm);
                // its failure is the watch's `nodedown`.
                if flag && !node.is_connected(&peer) && peer != node.local_name() {
                    if node.should_route_via_core(&peer) {
                        if !node.has_connected_core_uplink() {
                            rt.spawn(async move {
                                if node.connect_topology_uplinks().await.unwrap_or(0) == 0
                                    && !node.has_connected_core_uplink()
                                {
                                    node.fail_node_watches(&peer);
                                }
                            });
                        }
                    } else {
                        rt.spawn(async move {
                            if !node.connect_node(&peer).await.unwrap_or(false) {
                                node.fail_node_watches(&peer);
                            }
                        });
                    }
                }
            }
            Err(_) => {
                if flag {
                    let nodedown = atoms.intern("nodedown");
                    let payload = build_detached_tuple_on_fresh_owner(|owner| {
                        alloc_tuple_on_owner(
                            owner,
                            &[RawWord::atom(nodedown), RawWord::atom(node_atom)],
                        )
                    });
                    let _ = self.dir.send_signal(
                        caller_pid,
                        SignalEnvelope::Message {
                            from: RawWord::atom(node_atom),
                            payload,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn dist_send_remote_pid(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        self.send_remote(&node, &peer, caller_pid, noconnect, nosuspend, || {
            CorePeerCmd::SendPid {
                from_local_pid: Some(caller_pid),
                to_slot,
                remote_id_serial,
                payload: DetachedTerm::from_owner(heap, msg_word),
                trace_token: seq_token.as_ref().map(wire_seq_token),
            }
        })
    }

    fn dist_send_remote_alias(
        &self,
        caller_pid: RawWord,
        remote_alias_ref_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let wire_ref = read_ext_ref_from_owner(heap, remote_alias_ref_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(wire_ref.node_slot) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        self.send_remote(&node, &peer, caller_pid, noconnect, nosuspend, || {
            CorePeerCmd::AliasSend {
                from_local_pid: caller_pid,
                remote_alias_ref: wire_ref,
                payload: DetachedTerm::from_owner(heap, msg_word),
                trace_token: seq_token.as_ref().map(wire_seq_token),
            }
        })
    }

    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let Ok(peer) = NodeName::parse(&name_str) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        self.send_remote(&node, &peer, caller_pid, noconnect, nosuspend, || {
            CorePeerCmd::RegSend {
                from_local_pid: caller_pid,
                to_name_atom: reg_atom,
                payload: DetachedTerm::from_owner(heap, msg_word),
                trace_token: seq_token.as_ref().map(wire_seq_token),
            }
        })
    }

    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Err(ATOM_BADARG);
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let noconn = atoms.intern("noconnection");
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Err(noconn);
        };
        if self.is_up(&node, &peer) {
            match node.link(&peer, caller_pid, to_slot, remote_id_serial) {
                Ok(()) => return Ok(()),
                Err(DistNodeError::PeerChannelUnavailable { .. }) if trap_exit => {
                    let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
                    let _ = self.dir.send_signal(
                        caller_pid,
                        SignalEnvelope::RemoteExit {
                            link: dreamvm_core_actor::RemoteLink {
                                slot: to_slot,
                                id_serial: remote_id_serial,
                            },
                            sender: pid_det,
                            reason: DetachedTerm::immediate(RawWord::atom(noconn)),
                            linked: true,
                        },
                    );
                    return Ok(());
                }
                Err(_) if !trap_exit => return Err(noconn),
                Err(_) => {}
            }
        }
        // The link's `noconnection` exit when the connection is never made. The
        // caller recorded the link, so the exit acts through it: trapped as
        // `{'EXIT', Pid, noconnection}`, or taking the caller down.
        let dir = Arc::clone(&self.dir);
        let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
        let to = peer.clone();
        self.on_connection(&peer, estimate_detached_term_bytes(&pid_det), move |node| {
            if node.is_some_and(|n| n.link(&to, caller_pid, to_slot, remote_id_serial).is_ok()) {
                return;
            }
            let signal = SignalEnvelope::RemoteExit {
                link: dreamvm_core_actor::RemoteLink {
                    slot: to_slot,
                    id_serial: remote_id_serial,
                },
                sender: pid_det,
                reason: DetachedTerm::immediate(RawWord::atom(noconn)),
                linked: true,
            };
            let _ = dir.send_signal(caller_pid, signal);
        });
        Ok(())
    }

    fn dist_unlink_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        heap: &RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Ok(());
        };
        let Some((to_slot, remote_id_serial)) = read_ext_pid_from_owner(heap, remote_pid_word)
        else {
            return Ok(());
        };
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(());
        };
        if node.is_connected(&peer)
            || (node.should_route_via_core(&peer) && node.has_connected_core_uplink())
        {
            let unlink_id = self.next_unlink_id.fetch_add(1, Ordering::Relaxed);
            let _ = node.unlink_id(&peer, unlink_id, caller_pid, to_slot, remote_id_serial);
        }
        Ok(())
    }

    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        tag: Option<RawWord>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let tag = tag.map(|t| DetachedTerm::from_owner(heap, t));
        let tag_for_wire = tag.clone();
        let Some(node) = self.node() else {
            return Err(ATOM_BADARG);
        };
        let parsed: Option<(NodeName, CoreMonitorTarget)> =
            if let Some((slot, id_ser)) = read_ext_pid_from_owner(heap, target_word) {
                self.resolve_slot_peer(slot).map(|peer| {
                    (
                        peer,
                        CoreMonitorTarget::Pid {
                            node_slot: slot,
                            packed_id_serial: id_ser,
                        },
                    )
                })
            } else {
                heap.with_turn_read(target_word, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    let reg_a = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    let nd_a = read.tuple_element_1based(bw, 2)?.as_atom()?;
                    let nd_str = atoms.resolve(nd_a)?;
                    let peer = NodeName::parse(&nd_str).ok()?;
                    Some((peer, CoreMonitorTarget::RegisteredName { name_atom: reg_a }))
                })
                .flatten()
            };

        // `{Tag, Ref, process, Target, Reason}` straight back to the caller.
        let target_det = DetachedTerm::from_owner(heap, target_word);
        let down_bytes = estimate_detached_term_bytes(&target_det)
            .saturating_add(tag.as_ref().map_or(0, estimate_detached_term_bytes));
        let dir = Arc::clone(&self.dir);
        let send_down = move |reason: u32, from: RawWord| {
            let payload = build_detached_tuple_on_fresh_owner(|owner| {
                let tag_w = tag
                    .as_ref()
                    .map_or(RawWord::atom(ATOM_DOWN), |t| t.materialize_into(owner));
                let obj_w = target_det.materialize_into(owner);
                let ref_w = alloc_local_ref_on_owner(owner, mon_ref_id);
                alloc_tuple_on_owner(
                    owner,
                    &[
                        tag_w,
                        ref_w,
                        RawWord::atom(ATOM_PROCESS),
                        obj_w,
                        RawWord::atom(reason),
                    ],
                )
            });
            let _ = dir.send_signal(caller_pid, SignalEnvelope::Message { from, payload });
        };
        let noconnection = atoms.intern("noconnection");

        let Some((peer, mon_target)) = parsed else {
            send_down(noconnection, RawWord::nil());
            return Ok(());
        };
        // A pid of this node's earlier incarnation names no live process: OTP
        // answers `noproc` without touching distribution.
        if peer == node.local_name() {
            send_down(atoms.intern("noproc"), RawWord::nil());
            return Ok(());
        }

        let monitors = Arc::clone(&self.dist.remote_monitors);
        let peer_atom = RawWord::atom(atoms.intern(peer.as_str()));
        let to = peer.clone();
        let watch_tag = tag_for_wire;
        let bytes =
            down_bytes.saturating_add(watch_tag.as_ref().map_or(0, estimate_detached_term_bytes));
        lock_any(&monitors).insert(
            mon_ref_id,
            RemoteMonitor {
                peer: peer.clone(),
                target: Some(mon_target),
                watcher: caller_pid,
                armed: false,
            },
        );
        self.on_connection(&peer, bytes, move |node| {
            let setup = MonitorSetup {
                peer: &to,
                watcher: caller_pid,
                target: mon_target,
                mon_ref_id,
                tag: watch_tag,
            };
            if arm_remote_monitor(&monitors, node, setup) == Arming::Failed {
                send_down(noconnection, peer_atom);
            }
        });
        Ok(())
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        let row = lock_any(&self.dist.remote_monitors).remove(&mon_ref_id);
        // A row still awaiting its connection is cancelled by the removal.
        if let (Some(node), Some(row)) = (self.node(), row)
            && row.armed
        {
            row.release(&node, caller_pid, mon_ref_id);
        }
    }

    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<(), u32> {
        if self.node().is_none() {
            return Err(ATOM_BADARG);
        }
        // `exit/2` to a process alias on another node (`erts_dsig_send_exit2`).
        if let Some(wire_ref) = read_ext_ref_from_owner(heap, remote_pid_word) {
            let Some(peer) = self.resolve_slot_peer(wire_ref.node_slot) else {
                return Ok(());
            };
            let det = DetachedTerm::from_owner(heap, reason_word);
            let to = peer.clone();
            self.on_connection(&peer, estimate_detached_term_bytes(&det), move |node| {
                if let Some(node) = node {
                    let _ = node.alias_exit(&to, caller_pid, wire_ref, det);
                }
            });
            return Ok(());
        }
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(());
        };
        let det = DetachedTerm::from_owner(heap, reason_word);
        let to = peer.clone();
        self.on_connection(&peer, estimate_detached_term_bytes(&det), move |node| {
            if let Some(node) = node {
                let _ = node.exit2(&to, caller_pid, to_slot, remote_id_serial, det);
            }
        });
        Ok(())
    }

    fn dist_group_leader_remote(
        &self,
        caller_pid: RawWord,
        leader_word: RawWord,
        remote_pid_word: RawWord,
        heap: &mut RegionOwner,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Ok(());
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(());
        };
        // A pid of this node's earlier incarnation is not remote (`group_leader_2`).
        if peer == node.local_name() {
            return Err(ATOM_BADARG);
        }
        let leader = DetachedTerm::from_owner(heap, leader_word);
        let to = peer.clone();
        self.on_connection(&peer, estimate_detached_term_bytes(&leader), move |node| {
            if let Some(node) = node {
                let _ = node.group_leader(&to, caller_pid, to_slot, remote_id_serial, leader);
            }
        });
        Ok(())
    }

    fn dist_cookie_reply(&self, req_id: u64, reply: CoreCookieReply) {
        self.dist.net_kernel_requests.answer_cookie(req_id, reply);
    }

    fn dist_address_reply(&self, req_id: u64, address: Option<SocketAddr>) {
        self.dist
            .net_kernel_requests
            .answer_address(req_id, address);
    }

    fn dist_start(
        &self,
        caller_pid: RawWord,
        reply_ref_id: u64,
        request: CoreDistStartRequest,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let name = atoms.resolve(request.name_atom).ok_or(ATOM_BADARG)?;
        let qualified = match &self.dist.bringup {
            Some(bringup) => bringup.qualify(&name, request.longnames),
            None => Ok(name.clone()),
        };
        let qualified_name = match qualified {
            Ok(qualified) => qualified,
            Err(text) => {
                self.dist
                    .reply(caller_pid, reply_ref_id, DistReply::InfoMsg(text));
                return Ok(());
            }
        };
        let attempt = alloc_kernel_ref_id();
        {
            let mut state = lock_dist(&self.dist.state);
            if let Some((prepared, longnames)) = state.boot_prepared.take() {
                // A `-sname`/`-name` boot: `kernel_sup`'s own `net_sup` starts its
                // `net_kernel` child, which binds and registers the configured node
                // unless `-dist_listen false` requested outbound-only distribution.
                if prepared.node.local_name().as_str() != qualified_name {
                    state.boot_prepared = Some((prepared, longnames));
                    return Err(atoms.intern("already_started"));
                }
                if request.listen {
                    let node_atom = atoms.intern(&qualified_name);
                    state.starting = Some((caller_pid, attempt));
                    state.pending = Some(PendingNode {
                        prepared,
                        listener: None,
                        longnames,
                        resolution: PeerResolution::NetKernel,
                    });
                    drop(state);
                    self.dist
                        .reply(caller_pid, reply_ref_id, DistReply::Listen(node_atom));
                    return Ok(());
                }
            }
            if let Some(node) = &state.node {
                // A `-sname`/`-name` boot: `kernel_sup`'s own `net_sup` starts its
                // `net_kernel` child for the node the daemon already brought up.
                if node.local_name().as_str() != qualified_name {
                    return Err(atoms.intern("already_started"));
                }
                let node = Arc::clone(node);
                if let Some(bound) = state.boot_bound.take() {
                    let Some(rt) = &self.tokio_handle else {
                        return Err(atoms.intern("not_supported"));
                    };
                    let _enter = rt.enter();
                    match bound.accept() {
                        Ok(started) => state.boot_runtime = Some(started.runtime),
                        Err(error) => {
                            drop(state);
                            let text = format!("dist runtime startup failed: {error}");
                            tracing::warn!("boot node could not start accepting: {text}");
                            self.dist
                                .reply(caller_pid, reply_ref_id, DistReply::Failed(text));
                            return Ok(());
                        }
                    }
                }
                node.notify_local_nodeup();
                drop(state);
                self.dist.reply(caller_pid, reply_ref_id, DistReply::Ok);
                return Ok(());
            }
            if state.starting.is_some() {
                return Err(atoms.intern("already_started"));
            }
            if self.dist.bringup.is_none() || self.tokio_handle.is_none() {
                return Err(atoms.intern("not_supported"));
            }
            state.starting = Some((caller_pid, attempt));
        }
        let (Some(bringup), Some(rt)) = (&self.dist.bringup, &self.tokio_handle) else {
            return Err(atoms.intern("not_supported"));
        };
        let slot = Arc::clone(&self.dist);
        let bringup = Arc::clone(bringup);
        let options = NodeStartOptions {
            qualified_name,
            hidden: request.hidden,
            net_ticktime: Duration::from_millis(request.net_ticktime_ms),
            tick_intensity: request.tick_intensity,
            listen: request.listen,
            erl_epmd: request.erl_epmd,
        };
        rt.spawn(async move {
            if options.listen {
                let prepared = bringup.prepare(options).await;
                slot.finish_prepare(
                    caller_pid,
                    attempt,
                    reply_ref_id,
                    request.longnames,
                    prepared,
                );
            } else {
                let started = bringup.start_outbound(options).await;
                slot.finish_start(
                    caller_pid,
                    attempt,
                    reply_ref_id,
                    request.longnames,
                    started,
                );
            }
        });
        Ok(())
    }

    fn dist_take_boot_node(&self, caller_pid: RawWord, atoms: &AtomTable) -> Option<u32> {
        let mut state = lock_dist(&self.dist.state);
        if state.starting.is_some() {
            return None;
        }
        let (prepared, longnames) = state.boot_prepared.take()?;
        let node_atom = atoms.intern(prepared.node.local_name().as_str());
        state.starting = Some((caller_pid, alloc_kernel_ref_id()));
        state.pending = Some(PendingNode {
            prepared,
            listener: None,
            longnames,
            // No kernel runs `net_kernel`'s setup processes, whose resolution
            // needs `inet_db`, so the node resolves its peers natively.
            resolution: PeerResolution::Native,
        });
        Some(node_atom)
    }

    fn dist_listen(&self, first: u16, last: u16, atoms: &AtomTable) -> Result<u16, u32> {
        let mut state = lock_dist(&self.dist.state);
        let Some(pending) = state.pending.as_mut().filter(|p| p.listener.is_none()) else {
            return Err(ATOM_BADARG);
        };
        let (first, last) = if (first, last) == (0, 0) {
            pending.prepared.default_ports
        } else {
            (first, last)
        };
        let bind_ip = dist_listen_bind_ip(pending.prepared.node.local_name().host());
        let mut port = first;
        loop {
            match std::net::TcpListener::bind((bind_ip, port)) {
                Ok(listener) => {
                    let bound = listener.local_addr().map_err(|e| posix_atom(&e, atoms))?;
                    pending.listener = Some(listener);
                    return Ok(bound.port());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && port < last => port += 1,
                Err(e) => return Err(posix_atom(&e, atoms)),
            }
        }
    }

    fn dist_publish(&self, creation: u32, atoms: &AtomTable) -> Result<(), u32> {
        let Some(rt) = &self.tokio_handle else {
            return Err(atoms.intern("not_supported"));
        };
        let transition = lock_any(&self.dist.transition);
        let (pending, reservation) = {
            let mut state = lock_dist(&self.dist.state);
            (state.pending.take(), state.starting)
        };
        let Some(PendingNode {
            prepared,
            listener: Some(listener),
            longnames,
            resolution,
        }) = pending
        else {
            return Err(ATOM_BADARG);
        };
        let _enter = rt.enter();
        let started = prepared
            .node
            .adopt_listener(listener, creation)
            .and_then(|_| {
                CoreDistributionRuntime::start_arc(Arc::clone(&prepared.node), prepared.epmd_lease)
            });
        match started {
            Ok(runtime) => {
                if let (Some(bringup), Some(addr)) =
                    (&self.dist.bringup, prepared.node.listen_addr())
                {
                    bringup.listening(&prepared.node, addr);
                }
                let started = StartedNode {
                    node: prepared.node,
                    runtime,
                };
                self.dist
                    .install(&transition, started, longnames, resolution, reservation);
                Ok(())
            }
            Err(error) => {
                self.dist.release_start(reservation);
                tracing::warn!("net_kernel:start could not start accepting: {error}");
                Err(atoms.intern("accept_failed"))
            }
        }
    }

    fn dist_connection_id(&self, node_atom: u32, atoms: &AtomTable) -> Option<u64> {
        let node = self.node()?;
        let peer = NodeName::parse(&atoms.resolve(node_atom)?).ok()?;
        node.peer_connection_id(&peer)
    }

    fn dist_stop(&self) -> bool {
        let Some(rt) = &self.tokio_handle else {
            return false;
        };
        let transition = lock_any(&self.dist.transition);
        let (node, runtime, replaced) = {
            let mut state = lock_dist(&self.dist.state);
            let starting = state.starting.take();
            if state.pending.take().is_some() {
                // Abandoned between bring-up and publication: the listener and
                // EPMD lease close with it, and the VM was never renamed.
                return true;
            }
            let Some(runtime) = state.runtime.take() else {
                return starting.is_some();
            };
            if let Some(naming) = state.naming.take() {
                naming.store(false, Ordering::Release);
            }
            state.longnames = None;
            if let Some(node) = &state.node {
                let known = node.nodes_list(&[NodeVisibility::Known]);
                state
                    .known_before
                    .extend(known.into_iter().map(|n| n.as_str().to_owned()));
            }
            (state.node.take(), runtime, state.replaced_identity.take())
        };
        if let Some(identity) = replaced {
            self.dist
                .nodes
                .set_local(&identity.node_name, identity.creation);
            self.dist.identity.adopt(identity);
        }
        drop(transition);
        // Peers go down first; then the node itself, as OTP's `set_node_not_alive`.
        rt.spawn(async move {
            runtime.finish_shutdown().await;
            if let Some(node) = node {
                node.notify_local_nodedown();
            }
        });
        true
    }

    fn dist_spawn_request(
        &self,
        caller_pid: RawWord,
        group_leader: RawWord,
        node_atom: u32,
        mod_atom: u32,
        fun_atom: u32,
        arg_list_word: RawWord,
        opts_list_word: RawWord,
        is_spawn_opt: bool,
        seq_trace: Option<SpawnSeqTrace>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        let raw_args = unpack_proper_list_owner(heap, arg_list_word).ok_or(ATOM_BADARG)?;
        let Ok(arity) = u8::try_from(raw_args.len()) else {
            return Err(ATOM_BADARG);
        };
        let raw_opts = unpack_proper_list_owner(heap, opts_list_word).ok_or(ATOM_BADARG)?;

        // OTP's sender (`erts_internal_dist_spawn_request_4`, `dist.c:5826`) intercepts only
        // `{reply_tag, _}`, `{reply, _}`, `{monitor, _}` and `{link, _}`, and forwards every
        // other option VERBATIM: the receiver alone decides what it accepts. The intercepted
        // tuples are dropped from the wire list, `{monitor, _}` / `{link, _}` reappear as the
        // bare atoms at its head (`[link, monitor | Rest]`), and an invalid value answers a
        // local `badopt` spawn reply for `spawn_request` (`badarg` for `spawn_opt`).
        let mut mon_opt = false;
        let mut reply_mode = OutboundSpawnReplyMode::Yes;
        let mut reply_tag_det: Option<DetachedTerm> = None;
        let mut monitor_tag_det: Option<DetachedTerm> = None;
        let mut add_link = false;
        let mut add_monitor = false;
        let mut forwarded: Vec<RawWord> = Vec::with_capacity(raw_opts.len());
        let mut invalid_value = false;

        for opt in raw_opts {
            if let Some(a_id) = opt.as_atom() {
                if atoms.resolve(a_id).as_deref() == Some("monitor") {
                    mon_opt = true;
                }
                forwarded.push(opt);
                continue;
            }
            let Some((key, value)) = heap
                .with_turn_read(opt, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    Some((
                        read.tuple_element_1based(bw, 1)?.raw(),
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten()
            else {
                forwarded.push(opt);
                continue;
            };
            match key.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                Some("reply_tag") => {
                    if is_spawn_opt {
                        return Err(ATOM_BADARG);
                    }
                    reply_tag_det = Some(DetachedTerm::from_owner(heap, value));
                }
                Some("reply") => {
                    reply_mode = match value.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                        Some("yes") => OutboundSpawnReplyMode::Yes,
                        Some("no") => OutboundSpawnReplyMode::No,
                        Some("error_only") => OutboundSpawnReplyMode::ErrorOnly,
                        Some("success_only") => OutboundSpawnReplyMode::SuccessOnly,
                        _ if is_spawn_opt => return Err(ATOM_BADARG),
                        _ => {
                            invalid_value = true;
                            break;
                        }
                    };
                    if is_spawn_opt {
                        return Err(ATOM_BADARG);
                    }
                }
                Some("monitor") => match parse_monitor_opts(heap, atoms, value) {
                    Some(tag) => {
                        if tag.is_some() {
                            monitor_tag_det = tag;
                        }
                        mon_opt = true;
                        add_monitor = true;
                    }
                    None if is_spawn_opt => return Err(ATOM_BADARG),
                    None => {
                        invalid_value = true;
                        break;
                    }
                },
                Some("link") => {
                    if !link_opts_valid(heap, atoms, value) {
                        if is_spawn_opt {
                            return Err(ATOM_BADARG);
                        }
                        invalid_value = true;
                        break;
                    }
                    add_link = true;
                }
                _ => forwarded.push(opt),
            }
        }

        let mut wire_opts_words: Vec<RawWord> = Vec::with_capacity(forwarded.len() + 2);
        if add_link {
            wire_opts_words.push(RawWord::atom(atoms.intern("link")));
        }
        if add_monitor {
            wire_opts_words.push(RawWord::atom(atoms.intern("monitor")));
        }
        wire_opts_words.extend(forwarded);
        // The options a request goes out with once its watcher stopped wanting the
        // monitor while the connection was still being made.
        let unmonitored_opts_det = mon_opt.then(|| {
            let mut list_w = RawWord::nil();
            for &w in wire_opts_words.iter().rev() {
                let is_monitor =
                    w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("monitor");
                if !is_monitor {
                    list_w = alloc_cons_on_owner(heap, w, list_w);
                }
            }
            DetachedTerm::from_owner(heap, list_w)
        });

        let req_ref_id = alloc_kernel_ref_id();
        let args_det = DetachedTerm::from_owner(heap, arg_list_word);
        // A group leader on another node is a boxed external pid on the caller's heap.
        let group_leader = DetachedTerm::from_owner(heap, group_leader);
        let wire_opts_det = {
            let mut list_w = RawWord::nil();
            for &w in wire_opts_words.iter().rev() {
                list_w = alloc_cons_on_owner(heap, w, list_w);
            }
            DetachedTerm::from_owner(heap, list_w)
        };
        // `dsig_send_spawn_request` traces the request as two sends to the node:
        // the request with the options that go out, then the argument list.
        let trace_token = seq_trace.map(|seq| {
            if let Some(tracer) = seq.tracer {
                let node = RawWord::atom(node_atom);
                let request = build_detached_tuple_on_fresh_owner(|owner| {
                    let ref_w = alloc_local_ref_on_owner(owner, req_ref_id);
                    let mfa = alloc_tuple_on_owner(
                        owner,
                        &[
                            RawWord::atom(mod_atom),
                            RawWord::atom(fun_atom),
                            RawWord::small(i64::from(arity)),
                        ],
                    );
                    let opts_w = wire_opts_det.materialize_into(owner);
                    let gl_w = group_leader.materialize_into(owner);
                    alloc_tuple_on_owner(
                        owner,
                        &[
                            RawWord::atom(atoms.intern("spawn_request")),
                            ref_w,
                            caller_pid,
                            gl_w,
                            mfa,
                            opts_w,
                        ],
                    )
                });
                let token = &seq.token;
                for (serial, msg) in [(seq.first_serial, &request), (token.serial, &args_det)] {
                    let event = seq_trace_event(
                        atoms,
                        token,
                        "send",
                        (token.lastcnt, serial),
                        &DetachedTerm::immediate(caller_pid),
                        &DetachedTerm::immediate(node),
                        msg,
                    );
                    let _ = self.dir.send_signal(
                        tracer,
                        SignalEnvelope::Message {
                            from: caller_pid,
                            payload: event,
                        },
                    );
                }
            }
            wire_seq_token(&seq.token)
        });

        let dir = Arc::clone(&self.dir);
        let spawn_reply_atom = atoms.intern("spawn_reply");
        let error_tag = reply_tag_det.clone();
        let error_tag_bytes = error_tag.as_ref().map_or(0, estimate_detached_term_bytes);
        let send_error_reply = move |err_atom: u32| {
            if is_spawn_opt
                || matches!(
                    reply_mode,
                    OutboundSpawnReplyMode::Yes | OutboundSpawnReplyMode::ErrorOnly
                )
            {
                let payload = build_detached_tuple_on_fresh_owner(|owner| {
                    let tag_w = match error_tag {
                        Some(ref dt) => dt.materialize_into(owner),
                        None => RawWord::atom(spawn_reply_atom),
                    };
                    let ref_w = alloc_local_ref_on_owner(owner, req_ref_id);
                    alloc_tuple_on_owner(
                        owner,
                        &[
                            tag_w,
                            ref_w,
                            RawWord::atom(ATOM_ERROR),
                            RawWord::atom(err_atom),
                        ],
                    )
                });
                let _ = dir.send_signal(
                    caller_pid,
                    SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload,
                    },
                );
            }
        };

        if invalid_value {
            send_error_reply(atoms.intern("badopt"));
            return Ok((req_ref_id, mon_opt));
        }
        let noconn = atoms.intern("noconnection");
        if self.node().is_none() {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        }
        let Some(peer_str) = atoms.resolve(node_atom) else {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        };
        let Ok(peer) = NodeName::parse(&peer_str) else {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        };
        let to = peer.clone();
        let monitors = Arc::clone(&self.dist.remote_monitors);
        if mon_opt {
            // The row ends with the peer's `DOWN`, a refused request, or the
            // watcher's exit, as an explicit monitor's does.
            lock_any(&monitors).insert(
                req_ref_id,
                RemoteMonitor {
                    peer: peer.clone(),
                    target: None,
                    watcher: caller_pid,
                    armed: true,
                },
            );
        }
        let bytes = [&group_leader, &wire_opts_det, &args_det]
            .into_iter()
            .chain(reply_tag_det.as_ref())
            .chain(monitor_tag_det.as_ref())
            .chain(trace_token.as_ref())
            .map(estimate_detached_term_bytes)
            .fold(error_tag_bytes, usize::saturating_add);
        self.on_connection(&peer, bytes, move |node| {
            // A watcher that exited or demonitored while the connection was made
            // already ended its row, so the peer must not start a monitor for it.
            let wire_opts_det = match unmonitored_opts_det {
                Some(opts) if !lock_any(&monitors).contains_key(&req_ref_id) => opts,
                _ => wire_opts_det,
            };
            let requested = node.is_some_and(|n| {
                n.spawn_request_with_policy(
                    &to,
                    req_ref_id,
                    caller_pid,
                    group_leader,
                    mod_atom,
                    fun_atom,
                    arity,
                    wire_opts_det,
                    args_det,
                    reply_mode,
                    reply_tag_det,
                    monitor_tag_det,
                    trace_token,
                )
                .is_ok()
            });
            if !requested {
                lock_any(&monitors).remove(&req_ref_id);
                send_error_reply(noconn);
            }
        });
        Ok((req_ref_id, mon_opt))
    }
}

/// The list form of `net_kernel:monitor_nodes/2` options, as the wrapper in
/// `lib/kernel/src/net_kernel.erl` folds it: bare `nodedown_reason` and
/// `connection_id`, and `{node_type, visible | hidden | all}`, which may repeat
/// only with the same value. Booleans are map-form only, so a tuple such as
/// `{connection_id, false}` is an unknown option.
fn parse_monitor_nodes_list(
    heap: &RegionOwner,
    atoms: &AtomTable,
    opts: &[RawWord],
) -> Result<CoreMonitorNodesOpts, u32> {
    let mut parsed = CoreMonitorNodesOpts::bare();
    for &opt in opts {
        if let Some(a_id) = opt.as_atom() {
            match atoms.resolve(a_id).as_deref() {
                Some("nodedown_reason") => parsed.reason = true,
                Some("connection_id") => parsed.conn_id = true,
                _ => return Err(ATOM_BADARG),
            }
            continue;
        }
        let kv = heap
            .with_turn_read(opt, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.as_atom()?,
                    read.tuple_element_1based(bw, 2)?.as_atom()?,
                ))
            })
            .flatten()
            .ok_or(ATOM_BADARG)?;
        let node_type = match (
            atoms.resolve(kv.0).as_deref(),
            atoms.resolve(kv.1).as_deref(),
        ) {
            (Some("node_type"), Some("visible")) => CoreNodeTypeOpt::Visible,
            (Some("node_type"), Some("hidden")) => CoreNodeTypeOpt::Hidden,
            (Some("node_type"), Some("all")) => CoreNodeTypeOpt::All,
            _ => return Err(ATOM_BADARG),
        };
        if parsed.node_type != CoreNodeTypeOpt::None && parsed.node_type != node_type {
            return Err(ATOM_BADARG);
        }
        parsed.node_type = node_type;
    }
    Ok(parsed)
}

/// `net_kernel:monitor_nodes/2` with an options map: the checks of `dist.c:6740-6800`,
/// returning `Ok(None)` when `map_w` is not a map. The map selects map-shaped `Info`
/// unless it carries `list => true`, and every key must be one OTP knows.
fn parse_monitor_nodes_map(
    heap: &RegionOwner,
    atoms: &AtomTable,
    map_w: RawWord,
) -> Result<Option<CoreMonitorNodesOpts>, u32> {
    let Some(pairs) = heap
        .with_turn_read(map_w, |read, bw| {
            let hdr = read.space_slice(bw.raw().0).get(bw.raw().ptr_index())?.0;
            let sub = hdr & HDR_SUBTAG_MASK;
            (sub == dreamvm_core_word::HDR_FLATMAP || sub == dreamvm_core_word::HDR_HAMT_NODE)
                .then(|| dreamvm_core_heap::term_cmp::collect_map_pairs(read, map_w))
        })
        .flatten()
    else {
        return Ok(None);
    };
    let mut parsed = CoreMonitorNodesOpts::info_map(CoreNodeTypeOpt::None, false);
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    for (k, v) in pairs {
        match (name(k).as_deref(), name(v).as_deref()) {
            (Some("connection_id"), Some(b @ ("true" | "false"))) => parsed.conn_id = b == "true",
            (Some("node_type"), Some("visible")) => parsed.node_type = CoreNodeTypeOpt::Visible,
            (Some("node_type"), Some("hidden")) => parsed.node_type = CoreNodeTypeOpt::Hidden,
            (Some("node_type"), Some("all")) => parsed.node_type = CoreNodeTypeOpt::All,
            (Some("nodedown_reason"), Some(b @ ("true" | "false"))) => {
                parsed.reason = b == "true";
            }
            _ => return Err(ATOM_BADARG),
        }
    }
    Ok(Some(parsed))
}

/// `erts_monitor_opts/2` (`bif.c:697`): `Some(tag)` for a valid `{monitor, Opts}` list,
/// `None` when OTP answers `~0`.
fn parse_monitor_opts(
    heap: &mut RegionOwner,
    atoms: &AtomTable,
    opts: RawWord,
) -> Option<Option<DetachedTerm>> {
    let items = unpack_proper_list_owner(heap, opts)?;
    let mut tag = None;
    for item in items {
        if item.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("priority") {
            continue;
        }
        let (key, value) = heap
            .with_turn_read(item, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.raw(),
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten()?;
        match key.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
            Some("alias") => {
                let mode = value.as_atom().and_then(|a| atoms.resolve(a));
                if !matches!(
                    mode.as_deref(),
                    Some("explicit_unalias" | "demonitor" | "reply_demonitor")
                ) {
                    return None;
                }
            }
            Some("tag") => tag = Some(DetachedTerm::from_owner(heap, value)),
            _ => return None,
        }
    }
    Some(tag)
}

/// `erts_link_opts/2` (`bif.c:670`): a proper list of `priority` atoms.
fn link_opts_valid(heap: &mut RegionOwner, atoms: &AtomTable, opts: RawWord) -> bool {
    unpack_proper_list_owner(heap, opts).is_some_and(|items| {
        items
            .iter()
            .all(|w| w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("priority"))
    })
}

/// Bind loopback-only when the node's host part names loopback (`127.x.x.x` or `localhost`).
fn dist_listen_bind_ip(host: &str) -> std::net::Ipv4Addr {
    if host.eq_ignore_ascii_case("localhost") {
        return std::net::Ipv4Addr::LOCALHOST;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>()
        && ip.is_loopback()
    {
        return ip;
    }
    std::net::Ipv4Addr::UNSPECIFIED
}

/// The POSIX reason atom `inet` reports for a listen failure. Only the three
/// common listen errors are named individually; every other `io::ErrorKind`
/// falls back to `einval`.
fn posix_atom(error: &std::io::Error, atoms: &AtomTable) -> u32 {
    let name = match error.kind() {
        std::io::ErrorKind::AddrInUse => "eaddrinuse",
        std::io::ErrorKind::AddrNotAvailable => "eaddrnotavail",
        std::io::ErrorKind::PermissionDenied => "eacces",
        _ => "einval",
    };
    atoms.intern(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_dist::CoreDistPeer;

    struct TestIdentity(Mutex<VmIdentity>);

    impl NodeVmIdentity for TestIdentity {
        fn current(&self) -> VmIdentity {
            lock_any(&self.0).clone()
        }

        fn adopt(&self, identity: VmIdentity) {
            *lock_any(&self.0) = identity;
        }
    }

    fn hooks() -> NodeVmHooks {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let identity = Arc::new(TestIdentity(Mutex::new(VmIdentity::new(
            &atoms,
            "nonode@nohost",
            0,
        ))));
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        NodeVmHooks::new(
            NodeVmParts {
                dir,
                atoms,
                nodes: Arc::new(NodeIdentityTable::new()),
                identity,
            },
            None,
            None,
            tokio::runtime::Handle::try_current().ok(),
        )
    }

    #[test]
    fn monitor_disable_clears_all_exact_replay_subscriptions() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        let bare = CoreMonitorNodesOpts::bare();
        let with_reason = CoreMonitorNodesOpts {
            reason: true,
            ..bare
        };
        hooks.dist.monitor_nodes(pid, true, bare).unwrap();
        hooks.dist.monitor_nodes(pid, true, bare).unwrap();
        hooks.dist.monitor_nodes(pid, true, with_reason).unwrap();
        hooks.dist.monitor_nodes(pid, false, bare).unwrap();
        assert_eq!(
            lock_dist(&hooks.dist.state).node_monitors,
            [(pid, with_reason)]
        );
    }

    fn monitor_row(watcher: RawWord, armed: bool) -> RemoteMonitor {
        RemoteMonitor {
            peer: NodeName::parse("peer@localhost").unwrap(),
            target: Some(CoreMonitorTarget::RegisteredName { name_atom: 1 }),
            watcher,
            armed,
        }
    }

    fn setup<'a>(peer: &'a NodeName, watcher: RawWord, mon_ref_id: u64) -> MonitorSetup<'a> {
        MonitorSetup {
            peer,
            watcher,
            target: CoreMonitorTarget::RegisteredName { name_atom: 1 },
            mon_ref_id,
            tag: None,
        }
    }

    #[test]
    fn demonitor_before_the_connection_cancels_the_pending_monitor() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        let peer = NodeName::parse("peer@localhost").unwrap();
        lock_any(&hooks.dist.remote_monitors).insert(7, monitor_row(pid, false));
        assert!(hooks.dist_remote_monitor_target(7).is_some());

        hooks.dist_demonitor_remote(pid, 7);

        assert!(lock_any(&hooks.dist.remote_monitors).is_empty());
        assert_eq!(
            arm_remote_monitor(&hooks.dist.remote_monitors, None, setup(&peer, pid, 7)),
            Arming::Cancelled,
            "the connection arriving later arms nothing"
        );
        assert!(hooks.dist_remote_monitor_target(7).is_none());
    }

    #[test]
    fn a_pending_monitor_without_a_connection_ends_with_its_row() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        let peer = NodeName::parse("peer@localhost").unwrap();
        lock_any(&hooks.dist.remote_monitors).insert(8, monitor_row(pid, false));
        assert_eq!(
            arm_remote_monitor(&hooks.dist.remote_monitors, None, setup(&peer, pid, 8)),
            Arming::Failed
        );
        assert!(lock_any(&hooks.dist.remote_monitors).is_empty());
    }

    #[test]
    fn a_watcher_that_exits_takes_its_monitor_rows_with_it() {
        let hooks = hooks();
        let (dead, alive) = (RawWord::pid(1, 0), RawWord::pid(2, 0));
        {
            let mut rows = lock_any(&hooks.dist.remote_monitors);
            rows.insert(1, monitor_row(dead, false));
            rows.insert(2, monitor_row(dead, true));
            rows.insert(3, monitor_row(alive, true));
        }
        hooks.on_actor_exit(
            dead,
            0,
            &DetachedTerm::immediate(RawWord::atom(hooks.dist.atoms.intern("normal"))),
            None,
        );
        let rows = lock_any(&hooks.dist.remote_monitors);
        assert_eq!(rows.keys().copied().collect::<Vec<_>>(), [3]);
    }

    fn local_node(hooks: &NodeVmHooks, name: &str) -> Arc<CoreDreamNode> {
        Arc::new(
            CoreDreamNode::start(
                NodeName::parse(name).unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap(),
        )
    }

    /// The reasons of the `{'DOWN', Ref, process, Object, Reason}` messages queued
    /// for the process in `slot_idx` of scheduler `sched`.
    fn down_reasons(hooks: &NodeVmHooks, (sched, slot_idx): (u16, u32)) -> Vec<String> {
        let mut signals = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
        hooks.dir.shards[usize::from(sched)]
            .slot_arc(slot_idx)
            .unwrap()
            .drain_into(&mut signals);
        signals
            .iter()
            .filter_map(|signal| match signal {
                SignalEnvelope::Message { payload, .. } => payload.with_read(|read, root| {
                    let head = read.tuple_element_1based(root, 1)?.raw().as_atom()?;
                    let reason = read.tuple_element_1based(root, 5)?.raw().as_atom()?;
                    (hooks.dist.atoms.resolve(head).as_deref() == Some("DOWN"))
                        .then(|| hooks.dist.atoms.resolve(reason))
                        .flatten()
                }),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_monitor_lost_with_its_connection_ends_once_and_leaves_no_row() {
        let hooks = hooks();
        let node = local_node(&hooks, "local@localhost");
        DistSlot::retire_monitors_with(&node, &hooks.dist.remote_monitors);
        let peer = NodeName::parse("peer@localhost").unwrap();
        let queue = node.insert_test_peer(peer.clone(), 4);
        let (sched, watcher, slot_idx) = hooks.dir.reserve_pid_on(0);
        lock_any(&hooks.dist.remote_monitors).insert(7, monitor_row(watcher, false));

        // The request is queued, so the monitor is armed, and the connection
        // ends before its task applies the request.
        assert_eq!(
            arm_remote_monitor(
                &hooks.dist.remote_monitors,
                Some(&node),
                setup(&peer, watcher, 7)
            ),
            Arming::Armed
        );
        assert!(lock_any(&hooks.dist.remote_monitors)[&7].armed);
        drop(queue);

        assert!(lock_any(&hooks.dist.remote_monitors).is_empty());
        assert_eq!(down_reasons(&hooks, (sched, slot_idx)), ["noconnection"]);
    }

    #[test]
    fn a_demonitored_monitor_lost_with_its_connection_stays_silent() {
        let hooks = hooks();
        let node = local_node(&hooks, "local@localhost");
        DistSlot::retire_monitors_with(&node, &hooks.dist.remote_monitors);
        lock_dist(&hooks.dist.state).node = Some(Arc::clone(&node));
        let peer = NodeName::parse("peer@localhost").unwrap();
        let queue = node.insert_test_peer(peer.clone(), 4);
        let (sched, watcher, slot_idx) = hooks.dir.reserve_pid_on(0);
        lock_any(&hooks.dist.remote_monitors).insert(7, monitor_row(watcher, false));
        arm_remote_monitor(
            &hooks.dist.remote_monitors,
            Some(&node),
            setup(&peer, watcher, 7),
        );

        hooks.dist_demonitor_remote(watcher, 7);
        drop(queue);

        assert!(down_reasons(&hooks, (sched, slot_idx)).is_empty());
    }

    /// A `spawn_monitor` request to a peer, and both ends' distribution engines
    /// for the connection, driven by hand the way its tasks drive them.
    struct SpawnMonitorRig {
        hooks: NodeVmHooks,
        node: Arc<CoreDreamNode>,
        queue: tokio::sync::mpsc::Receiver<crate::core_node::QueuedPeerCmd>,
        local: CoreDistPeer,
        remote: CoreDistPeer,
        remote_atoms: Arc<AtomTable>,
        remote_nodes: NodeIdentityTable,
        remote_dir: Arc<PidSlotDirectory>,
        watcher: RawWord,
    }

    impl SpawnMonitorRig {
        fn new() -> Self {
            Self::with_connection(false)
        }

        /// A request made while the connection to its peer is still being made,
        /// when `connecting`; the request waits for [`Self::connected`].
        fn with_connection(connecting: bool) -> Self {
            let hooks = hooks();
            let node = local_node(&hooks, "local@localhost");
            DistSlot::retire_monitors_with(&node, &hooks.dist.remote_monitors);
            lock_dist(&hooks.dist.state).node = Some(Arc::clone(&node));
            let peer = NodeName::parse("peer@localhost").unwrap();
            let queue = node.insert_test_peer(peer.clone(), 8);
            let (_, watcher, _) = hooks.dir.reserve_pid_on(0);
            if connecting {
                lock_any(&hooks.awaiting_connection)
                    .by_peer
                    .entry(peer.clone())
                    .or_default();
            }
            let atoms = Arc::clone(&hooks.dist.atoms);
            let mut heap = RegionOwner::with_capacity(64, 8);
            let monitor = RawWord::atom(atoms.intern("monitor"));
            let opts = alloc_cons_on_owner(&mut heap, monitor, RawWord::NIL);
            let (req_ref, monitored) = hooks
                .dist_spawn_request(
                    watcher,
                    watcher,
                    atoms.intern(peer.as_str()),
                    atoms.intern("m"),
                    atoms.intern("f"),
                    RawWord::NIL,
                    opts,
                    false,
                    None,
                    &mut heap,
                    &atoms,
                )
                .unwrap();
            assert!(monitored);
            {
                let rows = lock_any(&hooks.dist.remote_monitors);
                assert_eq!(rows.keys().copied().collect::<Vec<_>>(), [req_ref]);
                assert!(rows[&req_ref].armed && rows[&req_ref].target.is_none());
            }
            assert!(hooks.dist_remote_monitor_target(req_ref).is_none());

            let local = CoreDistPeer::new(
                node.vm_identity(),
                peer.as_str(),
                1,
                erly_dist::DFlags::default(),
                &atoms,
                &hooks.nodes_table,
            );
            let remote_atoms = Arc::new(AtomTable::with_bootstrap());
            let remote_nodes = NodeIdentityTable::new();
            let remote_dir = PidSlotDirectory::new(
                1,
                remote_atoms.intern("kill"),
                remote_atoms.intern("killed"),
                remote_atoms.intern("noproc"),
            );
            let remote = CoreDistPeer::new(
                VmIdentity::new(&remote_atoms, peer.as_str(), 1),
                "local@localhost",
                node.vm_identity().creation,
                erly_dist::DFlags::default(),
                &remote_atoms,
                &remote_nodes,
            );
            Self {
                hooks,
                node,
                queue,
                local,
                remote,
                remote_atoms,
                remote_nodes,
                remote_dir,
                watcher,
            }
        }

        /// The connection the request waited on is made, and the request goes out.
        async fn connected(&self) {
            let peer = NodeName::parse("peer@localhost").unwrap();
            PendingConnections::complete(
                &self.hooks.awaiting_connection,
                &peer,
                Some(&self.node),
                &self.hooks.dir,
            )
            .await;
        }

        /// The watcher ends, as the VM reports it to the hooks.
        fn watcher_exits(&self) {
            let reason =
                DetachedTerm::immediate(RawWord::atom(self.hooks.dist.atoms.intern("normal")));
            self.hooks.on_actor_exit(self.watcher, 0, &reason, None);
        }

        /// The connection's task applies what is queued, and the remote engine
        /// reads what that wrote.
        fn carry_queue_to_remote(&mut self) -> Vec<crate::core_dist::CoreDistEvent> {
            while let Ok(queued) = self.queue.try_recv() {
                self.node.apply_test_cmd(&mut self.local, queued).unwrap();
            }
            let wire = self.local.drain_wire_bytes();
            self.remote_reads(&wire)
        }

        fn remote_reads(&mut self, wire: &[u8]) -> Vec<crate::core_dist::CoreDistEvent> {
            self.remote
                .feed_wire_bytes(
                    wire,
                    &self.remote_atoms,
                    &self.remote_nodes,
                    &self.remote_dir,
                )
                .unwrap()
                .events
        }

        /// The remote spawns a child that the request monitors, and answers.
        fn remote_replies(&mut self, events: &[crate::core_dist::CoreDistEvent]) {
            let [
                crate::core_dist::CoreDistEvent::SpawnRequest {
                    request_ref,
                    from_slot,
                    from_id_serial,
                    ..
                },
            ] = events
            else {
                panic!("expected the spawn request, got {events:?}");
            };
            let (_, child, _) = self.remote_dir.reserve_pid_on(0);
            self.remote.register_inbound_spawn_relations(
                *request_ref,
                *from_slot,
                *from_id_serial,
                2,
                child,
            );
            self.remote
                .send_dop_spawn_reply(
                    *request_ref,
                    *from_slot,
                    *from_id_serial,
                    2,
                    Ok(child),
                    None,
                    &self.remote_atoms,
                    &self.remote_nodes,
                )
                .unwrap();
            let reply = self.remote.drain_wire_bytes();
            self.local
                .feed_wire_bytes(
                    &reply,
                    &self.hooks.dist.atoms,
                    &self.hooks.nodes_table,
                    &self.hooks.dir,
                )
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_watcher_that_exits_before_the_spawn_reply_ends_the_monitor_it_made() {
        let mut rig = SpawnMonitorRig::new();
        rig.watcher_exits();
        assert!(lock_any(&rig.hooks.dist.remote_monitors).is_empty());

        // The request and the watcher's release reach the peer, which has not
        // answered yet, so the monitor names no child to end.
        let events = rig.carry_queue_to_remote();
        assert!(rig.local.take_retired_monitors().is_empty());
        rig.remote_replies(&events);
        assert_eq!(rig.remote.active_inbound_monitor_count(), 1);

        // The reply arrives to a watcher that is gone: it ends the monitor.
        assert_eq!(rig.local.active_local_monitor_count(), 0);
        let release = rig.local.drain_wire_bytes();
        assert!(
            !release.is_empty(),
            "the reply releases the child's monitor"
        );
        rig.remote_reads(&release);
        assert_eq!(rig.remote.active_inbound_monitor_count(), 0);
        assert!(rig.local.take_retired_monitors().is_empty());
    }

    #[tokio::test]
    async fn a_watcher_that_exits_while_the_connection_is_made_asks_for_no_monitor() {
        let mut rig = SpawnMonitorRig::with_connection(true);
        rig.watcher_exits();
        rig.connected().await;

        let events = rig.carry_queue_to_remote();
        let [crate::core_dist::CoreDistEvent::SpawnRequest { opts, .. }] = events.as_slice() else {
            panic!("expected the spawn request, got {events:?}");
        };
        assert!(!opts.monitor, "no watcher is left to monitor the child");
        assert!(lock_any(&rig.hooks.dist.remote_monitors).is_empty());
    }

    #[tokio::test]
    async fn a_watcher_that_stays_while_the_connection_is_made_keeps_its_monitor() {
        let mut rig = SpawnMonitorRig::with_connection(true);
        rig.connected().await;

        let events = rig.carry_queue_to_remote();
        let [crate::core_dist::CoreDistEvent::SpawnRequest { opts, .. }] = events.as_slice() else {
            panic!("expected the spawn request, got {events:?}");
        };
        assert!(opts.monitor);
        assert_eq!(lock_any(&rig.hooks.dist.remote_monitors).len(), 1);
    }

    #[tokio::test]
    async fn a_watcher_that_exits_after_the_spawn_reply_ends_the_monitor_it_made() {
        let mut rig = SpawnMonitorRig::new();
        let events = rig.carry_queue_to_remote();
        rig.remote_replies(&events);
        assert_eq!(rig.local.active_local_monitor_count(), 1);
        assert_eq!(rig.remote.active_inbound_monitor_count(), 1);

        rig.watcher_exits();
        assert!(lock_any(&rig.hooks.dist.remote_monitors).is_empty());
        let events = rig.carry_queue_to_remote();
        assert!(!events.is_empty());
        assert_eq!(rig.local.active_local_monitor_count(), 0);
        assert_eq!(rig.remote.active_inbound_monitor_count(), 0);
    }

    /// An identity provider that asks the hooks for their node, as a VM embedding
    /// them may.
    struct ReentrantIdentity {
        inner: TestIdentity,
        hooks: std::sync::OnceLock<Arc<DistSlot>>,
        seen_nodes: Mutex<Vec<bool>>,
        /// Whether a node start was reserved at each call, as a second start
        /// would find it.
        seen_starting: Mutex<Vec<bool>>,
    }

    impl ReentrantIdentity {
        fn observe(&self) {
            let slot = self.hooks.get().expect("the hooks are installed");
            lock_any(&self.seen_nodes).push(slot.node().is_some());
            lock_any(&self.seen_starting).push(lock_dist(&slot.state).starting.is_some());
        }
    }

    impl NodeVmIdentity for ReentrantIdentity {
        fn current(&self) -> VmIdentity {
            self.observe();
            self.inner.current()
        }

        fn adopt(&self, identity: VmIdentity) {
            self.observe();
            self.inner.adopt(identity);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_identity_provider_may_ask_for_the_node_while_it_starts_and_stops() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let identity = Arc::new(ReentrantIdentity {
            inner: TestIdentity(Mutex::new(VmIdentity::new(&atoms, "nonode@nohost", 0))),
            hooks: std::sync::OnceLock::new(),
            seen_nodes: Mutex::new(Vec::new()),
            seen_starting: Mutex::new(Vec::new()),
        });
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let hooks = NodeVmHooks::new(
            NodeVmParts {
                dir: Arc::clone(&dir),
                atoms: Arc::clone(&atoms),
                nodes: Arc::clone(&nodes),
                identity: Arc::clone(&identity) as Arc<dyn NodeVmIdentity>,
            },
            None,
            None,
            Some(tokio::runtime::Handle::current()),
        );
        identity.hooks.set(Arc::clone(&hooks.dist)).ok().unwrap();
        let (_, caller, _) = dir.reserve_pid_on(0);
        let node = local_node(&hooks, "app@127.0.0.1");
        let started = StartedNode {
            runtime: CoreDistributionRuntime::outbound_only(Arc::clone(&node), None),
            node,
        };
        lock_dist(&hooks.dist.state).starting = Some((caller, 1));

        // A hung provider call would hang the test, so the start runs on a
        // thread the test can give up on.
        let slot = Arc::clone(&hooks.dist);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            slot.finish_start(caller, 1, 0, true, Ok(started));
            done.send(()).ok();
        });
        finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the provider runs outside the state lock");
        assert!(hooks.node().is_some());
        assert!(hooks.dist_stop());
        assert!(hooks.node().is_none());
        // `current` and `adopt` at the start, then `adopt` of the replaced identity.
        assert_eq!(*lock_any(&identity.seen_nodes), [false, false, false]);
        // A second start is refused while the first installs, and not after.
        assert_eq!(*lock_any(&identity.seen_starting), [true, true, false]);
        assert!(lock_dist(&hooks.dist.state).starting.is_none());
    }

    #[tokio::test]
    async fn a_failed_start_releases_its_reservation() {
        let hooks = hooks();
        let (_, caller, _) = hooks.dir.reserve_pid_on(0);
        lock_dist(&hooks.dist.state).starting = Some((caller, 1));
        hooks.dist.finish_start(
            caller,
            1,
            0,
            true,
            Err(NodeStartError("refused".to_owned())),
        );
        assert!(lock_dist(&hooks.dist.state).starting.is_none());
    }

    #[tokio::test]
    async fn a_late_dynamic_name_cannot_rename_a_vm_whose_node_stopped() {
        let hooks = hooks();
        let identity = &hooks.dist.identity;
        let (_, caller, _) = hooks.dir.reserve_pid_on(0);
        let node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("undefined@127.0.0.1").unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap()
            .with_dynamic_name(),
        );
        let started = StartedNode {
            runtime: CoreDistributionRuntime::outbound_only(Arc::clone(&node), None),
            node: Arc::clone(&node),
        };
        lock_dist(&hooks.dist.state).starting = Some((caller, 1));
        hooks.dist.finish_start(caller, 1, 0, false, Ok(started));
        // Until a peer names it, the VM keeps its identity.
        assert_eq!(identity.current().node_name, "nonode@nohost");

        assert!(hooks.dist_stop());
        // The naming handshake outlived the node: it names the node it was
        // dialled from, and the VM keeps the identity that stop restored.
        let late = NodeName::parse("late@127.0.0.1").unwrap();
        assert!(node.name_dynamic_node_for_test(late, 9));
        assert_eq!(identity.current().node_name, "nonode@nohost");
        assert_eq!(hooks.nodes_table.local().unwrap().0, "nonode@nohost");
    }

    #[tokio::test]
    async fn a_dial_from_a_stopped_node_cannot_rename_the_vm() {
        let hooks = hooks();
        let identity = &hooks.dist.identity;
        let (_, caller, _) = hooks.dir.reserve_pid_on(0);
        let node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("stopped@127.0.0.1").unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap(),
        );
        let started = StartedNode {
            runtime: CoreDistributionRuntime::outbound_only(Arc::clone(&node), None),
            node: Arc::clone(&node),
        };
        lock_dist(&hooks.dist.state).starting = Some((caller, 1));
        hooks.dist.finish_start(caller, 1, 0, false, Ok(started));
        assert_eq!(identity.current().node_name, "stopped@127.0.0.1");

        assert!(hooks.dist_stop());
        // A dial that began on the node before it stopped syncs the node table
        // from the node it holds, and the VM keeps the identity that stop restored.
        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), node.connect_node(&peer))
            .await;
        assert_eq!(identity.current().node_name, "nonode@nohost");
        assert_eq!(hooks.nodes_table.local().unwrap().0, "nonode@nohost");
    }

    #[test]
    fn monitor_nodes_list_options_follow_the_otp_wrapper() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        let atoms = &hooks.dist.atoms;
        let mut heap = RegionOwner::with_capacity(64, 8);
        let atom = |name: &str| RawWord::atom(atoms.intern(name));
        let mut pair =
            |key: &str, value: &str| alloc_tuple_on_owner(&mut heap, &[atom(key), atom(value)]);
        let visible = pair("node_type", "visible");
        let also_visible = pair("node_type", "visible");
        let hidden = pair("node_type", "hidden");
        let connection_false = pair("connection_id", "false");
        let reason_false = pair("nodedown_reason", "false");
        let list_map = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[(atom("list"), atom("true"))],
                )
            })
            .and_then(|(res, _)| res.ok())
            .unwrap();
        let refused = Err(ATOM_BADARG);

        // Conflicting repeats, and booleans outside the map form, are refused
        // before anything is registered.
        for opts in [
            &[visible, hidden][..],
            &[connection_false],
            &[reason_false],
            &[list_map],
        ] {
            assert_eq!(
                hooks.dist_monitor_nodes(pid, true, opts, &heap, atoms),
                refused
            );
        }
        assert!(lock_dist(&hooks.dist.state).node_monitors.is_empty());

        // The same value may repeat, beside the bare options.
        let ok = hooks.dist_monitor_nodes(
            pid,
            true,
            &[
                visible,
                also_visible,
                atom("connection_id"),
                atom("nodedown_reason"),
            ],
            &heap,
            atoms,
        );
        assert_eq!(ok, Ok(()));
        let subs = lock_dist(&hooks.dist.state).node_monitors.clone();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].1.node_type, CoreNodeTypeOpt::Visible);
        assert!(subs[0].1.conn_id && subs[0].1.reason && !subs[0].1.info_map);
    }

    #[test]
    fn offline_monitor_admission_is_bounded_and_reports_refusal() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        let atoms = &hooks.dist.atoms;
        let heap = RegionOwner::with_capacity(8, 8);
        let limit = crate::MAX_MONITOR_NODES_SUBS;
        lock_dist(&hooks.dist.state)
            .node_monitors
            .resize(limit, (pid, CoreMonitorNodesOpts::bare()));
        assert_eq!(
            hooks.dist_monitor_nodes(pid, true, &[], &heap, atoms),
            Err(atoms.intern("system_limit"))
        );
        assert_eq!(lock_dist(&hooks.dist.state).node_monitors.len(), limit);
    }

    #[tokio::test]
    async fn stopping_distribution_invalidates_starting_only_state() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        lock_dist(&hooks.dist.state).starting = Some((pid, 1));
        assert!(hooks.dist_stop());
        assert!(lock_dist(&hooks.dist.state).starting.is_none());

        lock_dist(&hooks.dist.state).starting = Some((pid, 2));
        hooks
            .dist
            .finish_prepare(pid, 1, 0, false, Err(NodeStartError("retired".into())));
        assert_eq!(lock_dist(&hooks.dist.state).starting, Some((pid, 2)));

        hooks.abort_shutdown();
        assert!(lock_dist(&hooks.dist.state).starting.is_none());

        lock_dist(&hooks.dist.state).starting = Some((pid, 3));
        assert_eq!(hooks.finish_shutdown().await, None);
        assert!(lock_dist(&hooks.dist.state).starting.is_none());
    }

    #[test]
    fn a_start_is_not_abandoned_while_it_publishes() {
        let hooks = hooks();
        let pid = RawWord::pid(1, 0);
        lock_dist(&hooks.dist.state).starting = Some((pid, 1));
        let reason = DetachedTerm::immediate(RawWord::atom(hooks.dist.atoms.intern("killed")));
        let (done, exited) = std::sync::mpsc::channel();
        let publishing = lock_any(&hooks.dist.transition);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                hooks.on_actor_exit(pid, 0, &reason, None);
                done.send(()).unwrap();
            });
            // The start validated its reservation and is installing under
            // `transition`: the exit waits for it instead of clearing it.
            assert!(
                exited
                    .recv_timeout(std::time::Duration::from_millis(100))
                    .is_err()
            );
            assert_eq!(lock_dist(&hooks.dist.state).starting, Some((pid, 1)));
            drop(publishing);
            exited
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        });
        assert!(lock_dist(&hooks.dist.state).starting.is_none());
    }

    #[tokio::test]
    async fn pending_callbacks_run_unlocked_and_keep_per_peer_order() {
        let pending = Arc::new(Mutex::new(PendingConnections::default()));
        let peer = NodeName::parse("peer@localhost").unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let during = Arc::clone(&pending);
        let to = peer.clone();
        let marks = Arc::clone(&seen);
        let first: OnConnection = Box::new(move |_| {
            lock_any(&marks).push(1);
            let mut pending = during.try_lock().expect("completion must release the map");
            assert!(
                pending.by_peer.contains_key(&to),
                "the peer still owns its queue"
            );
            let third: OnConnection = Box::new(move |_| lock_any(&marks).push(3));
            assert!(matches!(
                pending.admit(&to, 1, third, PendingOperation::Callback),
                ConnectionAdmission::Queued
            ));
        });
        let marks = Arc::clone(&seen);
        let second: OnConnection = Box::new(move |_| lock_any(&marks).push(2));
        for op in [first, second] {
            assert!(matches!(
                lock_any(&pending).admit(&peer, 1, op, PendingOperation::Callback),
                ConnectionAdmission::Queued
            ));
        }
        PendingConnections::complete(&pending, &peer, None, &hooks().dir).await;
        assert_eq!(*lock_any(&seen), [1, 2, 3]);
        let pending = lock_any(&pending);
        assert!(pending.by_peer.is_empty());
        assert_eq!((pending.count, pending.bytes), (0, 0));
    }

    #[test]
    fn pending_operations_share_count_and_byte_limits_across_peers() {
        let mut pending = PendingConnections::default();
        let a = NodeName::parse("a@localhost").unwrap();
        let b = NodeName::parse("b@localhost").unwrap();
        let callback = |()| PendingOperation::Callback(Box::new(|_| {}));
        assert!(matches!(
            pending.admit(&a, MAX_WIRE_FRAME_BYTES, (), callback),
            ConnectionAdmission::Queued
        ));
        assert!(matches!(
            pending.admit(&b, 1, (), callback),
            ConnectionAdmission::Full(())
        ));
        for _ in 1..MAX_PEER_CMD_QUEUE {
            assert!(matches!(
                pending.admit(&a, 0, (), callback),
                ConnectionAdmission::Queued
            ));
        }
        assert!(matches!(
            pending.admit(&b, 0, (), callback),
            ConnectionAdmission::Full(())
        ));
        assert_eq!(pending.by_peer.len(), 1);
    }

    #[tokio::test]
    async fn a_full_pending_queue_suspends_and_wakes_a_sender() {
        let hooks = hooks();
        let peer = NodeName::parse("peer@localhost").unwrap();
        let node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("local@localhost").unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap(),
        );
        let (sched, pid, slot_idx) = hooks.dir.reserve_pid_on(0);
        let (_, other_pid, other_slot_idx) = hooks.dir.reserve_pid_on(0);
        {
            let mut pending = lock_any(&hooks.awaiting_connection);
            for _ in 0..MAX_PEER_CMD_QUEUE {
                assert!(matches!(
                    pending.admit(&peer, 0, (), |()| PendingOperation::Callback(Box::new(
                        |_| {}
                    ))),
                    ConnectionAdmission::Queued
                ));
            }
        }
        let send = || CorePeerCmd::RegSend {
            from_local_pid: pid,
            to_name_atom: 0,
            payload: DetachedTerm::immediate(RawWord::small(1)),
            trace_token: None,
        };
        assert_eq!(
            hooks.send_remote(&node, &peer, other_pid, false, true, send),
            Ok("nosuspend")
        );
        assert_eq!(
            hooks.send_remote(&node, &peer, pid, false, false, send),
            Err(ERR_SENDER_SUSPENDED)
        );
        PendingConnections::complete(&hooks.awaiting_connection, &peer, None, &hooks.dir).await;

        let mut signals = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
        let shard = &hooks.dir.shards[usize::from(sched)];
        shard
            .slot_arc(other_slot_idx)
            .unwrap()
            .drain_into(&mut signals);
        assert!(signals.is_empty());
        shard.slot_arc(slot_idx).unwrap().drain_into(&mut signals);
        assert!(matches!(signals.as_slice(), [SignalEnvelope::PollHome]));
    }

    #[test]
    fn connected_busy_send_refusal_skips_command_factory() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hooks = hooks();
        let peer = NodeName::parse("peer@localhost").unwrap();
        let node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("local@localhost").unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap(),
        );
        let _rx = node.insert_busy_test_peer(peer.clone());
        let (_, pid, _) = hooks.dir.reserve_pid_on(0);
        let (_, other_pid, _) = hooks.dir.reserve_pid_on(0);

        let factory_calls = AtomicUsize::new(0);
        let send = || {
            factory_calls.fetch_add(1, Ordering::Relaxed);
            CorePeerCmd::RegSend {
                from_local_pid: pid,
                to_name_atom: 0,
                payload: DetachedTerm::immediate(RawWord::small(1)),
                trace_token: None,
            }
        };

        assert_eq!(
            hooks.send_remote(&node, &peer, other_pid, false, true, send),
            Ok("nosuspend")
        );
        assert_eq!(
            hooks.send_remote(&node, &peer, pid, false, false, send),
            Err(ERR_SENDER_SUSPENDED)
        );
        assert_eq!(
            factory_calls.load(Ordering::Relaxed),
            0,
            "connected busy refusal must not construct or detach the send payload"
        );
    }

    #[test]
    fn dist_listen_binds_loopback_for_localhost_and_127_0_0_1() {
        assert_eq!(
            dist_listen_bind_ip("127.0.0.1"),
            std::net::Ipv4Addr::LOCALHOST
        );
        assert_eq!(
            dist_listen_bind_ip("127.0.0.2"),
            std::net::Ipv4Addr::new(127, 0, 0, 2)
        );
        assert_eq!(
            dist_listen_bind_ip("localhost"),
            std::net::Ipv4Addr::LOCALHOST
        );
        assert_eq!(
            dist_listen_bind_ip("LOCALHOST"),
            std::net::Ipv4Addr::LOCALHOST
        );
        assert_eq!(
            dist_listen_bind_ip("node.example.internal"),
            std::net::Ipv4Addr::UNSPECIFIED
        );

        let hooks = hooks();
        let node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("app@127.0.0.1").unwrap(),
                "cookie",
                Arc::clone(&hooks.dist.atoms),
                Arc::clone(&hooks.nodes_table),
                Arc::clone(&hooks.dir),
            )
            .unwrap(),
        );
        lock_dist(&hooks.dist.state).pending = Some(PendingNode {
            prepared: PreparedNode {
                node,
                epmd_lease: None,
                default_ports: (0, 0),
            },
            listener: None,
            longnames: true,
            resolution: PeerResolution::NetKernel,
        });

        let port = hooks.dist_listen(0, 0, &hooks.dist.atoms).unwrap();
        assert_ne!(port, 0);
        let state = lock_dist(&hooks.dist.state);
        let bound = state
            .pending
            .as_ref()
            .and_then(|p| p.listener.as_ref())
            .unwrap()
            .local_addr()
            .unwrap();
        assert_eq!(
            bound.ip(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        );
    }

    #[tokio::test]
    async fn boot_prepared_switches_to_outbound_only_when_dist_listen_is_false() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct OutboundProbe {
            atoms: Arc<AtomTable>,
            nodes: Arc<NodeIdentityTable>,
            dir: Arc<PidSlotDirectory>,
            outbound_called: Arc<AtomicBool>,
        }

        impl NodeBringup for OutboundProbe {
            fn qualify(&self, name: &str, _longnames: bool) -> Result<String, &'static str> {
                Ok(if name.contains('@') {
                    name.to_owned()
                } else {
                    format!("{name}@127.0.0.1")
                })
            }

            fn start_outbound(
                &self,
                options: NodeStartOptions,
            ) -> Pin<Box<dyn Future<Output = Result<StartedNode, NodeStartError>> + Send + '_>>
            {
                assert!(!options.listen);
                self.outbound_called.store(true, Ordering::SeqCst);
                let atoms = Arc::clone(&self.atoms);
                let nodes = Arc::clone(&self.nodes);
                let dir = Arc::clone(&self.dir);
                Box::pin(async move {
                    let node = Arc::new(
                        CoreDreamNode::start(
                            NodeName::parse(&options.qualified_name).unwrap(),
                            "cookie",
                            atoms,
                            nodes,
                            dir,
                        )
                        .unwrap(),
                    );
                    let runtime = CoreDistributionRuntime::outbound_only(Arc::clone(&node), None);
                    Ok(StartedNode { node, runtime })
                })
            }

            fn prepare(
                &self,
                _options: NodeStartOptions,
            ) -> Pin<Box<dyn Future<Output = Result<PreparedNode, NodeStartError>> + Send + '_>>
            {
                panic!("prepare must not run when listen is false")
            }

            fn listening(&self, _node: &CoreDreamNode, _listen_addr: SocketAddr) {
                panic!("outbound-only node must not bind a listener")
            }
        }

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let identity = Arc::new(TestIdentity(Mutex::new(VmIdentity::new(
            &atoms,
            "nonode@nohost",
            0,
        ))));
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let prepared_node = Arc::new(
            CoreDreamNode::start(
                NodeName::parse("remsh@127.0.0.1").unwrap(),
                "cookie",
                Arc::clone(&atoms),
                Arc::clone(&nodes),
                Arc::clone(&dir),
            )
            .unwrap(),
        );
        let outbound_called = Arc::new(AtomicBool::new(false));
        let bringup = Arc::new(OutboundProbe {
            atoms: Arc::clone(&atoms),
            nodes: Arc::clone(&nodes),
            dir: Arc::clone(&dir),
            outbound_called: Arc::clone(&outbound_called),
        });
        let hooks = NodeVmHooks::new(
            NodeVmParts {
                dir: Arc::clone(&dir),
                atoms: Arc::clone(&atoms),
                nodes,
                identity,
            },
            Some(BootNode::Prepared {
                prepared: PreparedNode {
                    node: prepared_node,
                    epmd_lease: None,
                    default_ports: (0, 0),
                },
                longnames: true,
            }),
            Some(bringup),
            Some(tokio::runtime::Handle::current()),
        );

        let (_, caller_pid, _) = hooks.dir.reserve_pid_on(0);
        let req = CoreDistStartRequest {
            name_atom: atoms.intern("remsh@127.0.0.1"),
            longnames: true,
            hidden: true,
            net_ticktime_ms: 60_000,
            tick_intensity: 4,
            listen: false,
            erl_epmd: false,
        };
        hooks.dist_start(caller_pid, 7, req, &atoms).unwrap();

        for _ in 0..50 {
            if hooks.node().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(outbound_called.load(Ordering::SeqCst));
        let started = hooks.node().expect("outbound node installed");
        assert!(started.listen_addr().is_none());
    }
}
