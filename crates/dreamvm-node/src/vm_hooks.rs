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
//! use dreamvm_node::{NodeVmHooks, NodeVmIdentity, NodeVmParts};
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

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use dreamvm_distribution::core_dist::{CoreMonitorTarget, OutboundSpawnReplyMode, RemoteWireRef};
use erly_symbols::NodeName;

use crate::core_node::{
    CoreCookieResolver, CoreDistributionRuntime, CoreDreamNode, CoreMonitorNodesOpts,
    CoreNodeError, CoreNodeTypeOpt, CoreNodesKind, CorePeerResolver, TxAdmission,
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
    pub fn accept(self) -> Result<StartedNode, CoreNodeError> {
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
pub struct NodeVmHooks {
    dir: Arc<PidSlotDirectory>,
    dist: Arc<DistSlot>,
    tokio_handle: Option<tokio::runtime::Handle>,
    nodes_table: Arc<NodeIdentityTable>,
    remote_monitors: Arc<Mutex<HashMap<u64, (NodeName, CoreMonitorTarget)>>>,
    /// Signals to nodes whose auto-connect is in flight, in send order.
    awaiting_connection: Arc<Mutex<HashMap<NodeName, Vec<OnConnection>>>>,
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
        if let Some(node) = &state.node {
            node.set_cookie_resolver(
                Arc::clone(&net_kernel_requests) as Arc<dyn CoreCookieResolver>
            );
        }
        Self {
            dir: Arc::clone(&parts.dir),
            dist: Arc::new(DistSlot {
                state: Mutex::new(state),
                bringup,
                dir: parts.dir,
                nodes: Arc::clone(&parts.nodes),
                identity: parts.identity,
                atoms: parts.atoms,
                net_kernel_requests,
            }),
            tokio_handle: tokio,
            nodes_table: parts.nodes,
            remote_monitors: Arc::new(Mutex::new(HashMap::new())),
            awaiting_connection: Arc::new(Mutex::new(HashMap::new())),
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
    bringup: Option<Arc<dyn NodeBringup>>,
    dir: Arc<PidSlotDirectory>,
    nodes: Arc<NodeIdentityTable>,
    identity: Arc<dyn NodeVmIdentity>,
    atoms: Arc<AtomTable>,
    net_kernel_requests: Arc<NetKernelRequests>,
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
    fn cookie_for(&self, peer: &NodeName) -> erly_erldist::AcceptCookieFuture {
        use erly_erldist::CookieResolverError;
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
    /// The `net_kernel` process whose on-demand bring-up is in flight.
    starting: Option<RawWord>,
    /// The listening node an on-demand bring-up is binding and registering.
    pending: Option<PendingNode>,
    /// The identity an on-demand node replaced, restored when it stops.
    replaced_identity: Option<VmIdentity>,
    /// Nodes this VM has known under earlier identities and connections, which
    /// `nodes(known)` keeps after the node that knew them is gone (OTP retains a
    /// node entry while anything refers to it).
    known_before: std::collections::BTreeSet<String>,
    /// `net_kernel:monitor_nodes/1,2` subscriptions. OTP keeps them per process,
    /// independent of distribution, so they reach every node this VM later runs as.
    node_monitors: Vec<(RawWord, CoreMonitorNodesOpts)>,
}

impl DistSlot {
    fn node(&self) -> Option<Arc<CoreDreamNode>> {
        lock_dist(&self.state).node.clone()
    }

    fn longnames(&self) -> Option<bool> {
        lock_dist(&self.state).longnames
    }

    /// Records a `monitor_nodes` change and applies it to the current node, if any.
    fn monitor_nodes(&self, pid: RawWord, flag: bool, opts: CoreMonitorNodesOpts) {
        let mut state = lock_dist(&self.state);
        if flag {
            state.node_monitors.push((pid, opts));
        } else if let Some(at) = state
            .node_monitors
            .iter()
            .position(|&(p, o)| p == pid && o == opts)
        {
            state.node_monitors.remove(at);
        }
        if let Some(node) = &state.node {
            let _ = node.monitor_nodes(pid, flag, opts);
        }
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
        ref_id: u64,
        longnames: bool,
        started: Result<StartedNode, NodeStartError>,
    ) {
        let mut state = lock_dist(&self.state);
        if state.starting != Some(caller_pid) {
            // The `net_kernel` that asked died while the node was starting.
            return;
        }
        state.starting = None;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                drop(state);
                let reply = Self::start_error_reply(error);
                self.reply(caller_pid, ref_id, reply);
                return;
            }
        };
        self.install(&mut state, started, longnames, PeerResolution::NetKernel);
        drop(state);
        self.reply(caller_pid, ref_id, DistReply::Ok);
    }

    /// Makes `started` this VM's node: `node()` and new pids name it, and its
    /// `monitor_nodes` subscribers hear it come up.
    fn install(
        &self,
        state: &mut DistState,
        started: StartedNode,
        longnames: bool,
        resolution: PeerResolution,
    ) {
        let name = started.node.local_name().as_str().to_owned();
        if let Some(previous) = self.atoms.resolve(self.dir.local_node_atom()) {
            state.known_before.insert(previous);
        } else {
            state.known_before.insert("nonode@nohost".to_owned());
        }
        state.replaced_identity = Some(self.identity.current());
        if started.node.awaits_dynamic_name() {
            // `node()` stays as it is until the first peer names the node, as
            // `dist_util` calls `erlang:setnode/3` once the `named:` status arrives.
            let identity = Arc::clone(&self.identity);
            let nodes = Arc::clone(&self.nodes);
            let atoms = Arc::clone(&self.atoms);
            started
                .node
                .set_name_assigned_listener(Arc::new(move |name, creation| {
                    nodes.set_local(name.as_str(), creation);
                    identity.adopt(VmIdentity::new(&atoms, name.as_str(), creation));
                }));
        } else {
            let creation = started.node.creation();
            self.nodes.set_local(&name, creation);
            self.identity
                .adopt(VmIdentity::new(&self.atoms, &name, creation));
        }
        started.node.set_cookie_resolver(
            Arc::clone(&self.net_kernel_requests) as Arc<dyn CoreCookieResolver>
        );
        if resolution == PeerResolution::NetKernel {
            started.node.set_peer_resolver(
                Arc::clone(&self.net_kernel_requests) as Arc<dyn CorePeerResolver>
            );
        }
        for &(pid, opts) in &state.node_monitors {
            let _ = started.node.monitor_nodes(pid, true, opts);
        }
        started.node.notify_local_nodeup();
        state.node = Some(started.node);
        state.longnames = Some(longnames);
        state.runtime = Some(started.runtime);
    }

    /// Holds `prepared` for `net_kernel` to bind and register, or reports why
    /// there is none.
    fn finish_prepare(
        &self,
        caller_pid: RawWord,
        ref_id: u64,
        longnames: bool,
        prepared: Result<PreparedNode, NodeStartError>,
    ) {
        let mut state = lock_dist(&self.state);
        if state.starting != Some(caller_pid) {
            // The `net_kernel` that asked died while the node was being prepared.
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
    pub fn ensure_boot_accepting(&self) -> Result<(), CoreNodeError> {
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
    pub(crate) fn abort_shutdown(&self) {
        let mut state = lock_dist(&self.dist.state);
        state.boot_bound = None;
        state.boot_prepared = None;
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
        if !node.is_busy(peer) {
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
        ready && !lock_any(&self.awaiting_connection).contains_key(peer)
    }

    /// Whether an auto-connect to `peer` is in flight. `noconnect` only stops a
    /// send from starting one: like OTP's pending dist entry, an attempt in
    /// flight still queues it.
    fn is_connecting(&self, peer: &NodeName) -> bool {
        lock_any(&self.awaiting_connection).contains_key(peer)
    }

    /// Runs `op` on the connection (or `hub_tier` Core relay) to `peer`,
    /// auto-connecting first as `erts_dsig_prepare` does. It runs at once when
    /// the connection is up, and otherwise after the connection attempt, in the
    /// order signals were sent, so the calling scheduler never waits. `op` gets
    /// `None` when there is no connection.
    fn on_connection(
        &self,
        peer: &NodeName,
        op: impl FnOnce(Option<&CoreDreamNode>) + Send + 'static,
    ) {
        let Some(node) = self.node() else {
            return op(None);
        };
        let mut awaiting = lock_any(&self.awaiting_connection);
        if let Some(queued) = awaiting.get_mut(peer) {
            queued.push(Box::new(op));
            return;
        }
        let route_via_core = node.should_route_via_core(peer);
        if *peer == node.local_name()
            || (!route_via_core && node.is_connected(peer))
            || (route_via_core && node.has_connected_core_uplink())
        {
            drop(awaiting);
            return op(Some(&node));
        }
        let Some(rt) = &self.tokio_handle else {
            drop(awaiting);
            return op(None);
        };
        awaiting.insert(peer.clone(), vec![Box::new(op)]);
        drop(awaiting);
        let awaiting = Arc::clone(&self.awaiting_connection);
        let peer = peer.clone();
        rt.spawn(async move {
            let connected = if route_via_core {
                node.connect_topology_uplinks().await.unwrap_or(0) > 0
                    || node.has_connected_core_uplink()
            } else {
                node.connect_node(&peer).await.unwrap_or(false)
            };
            let mut awaiting = lock_any(&awaiting);
            for op in awaiting.remove(&peer).unwrap_or_default() {
                op(connected.then_some(&*node));
            }
        });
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
/// `seq_trace_output` reports an event (`erl_trace.c`).
pub(crate) fn seq_trace_event(
    atoms: &AtomTable,
    label: &DetachedTerm,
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
        let label = label.materialize_into(owner);
        alloc_tuple_on_owner(
            owner,
            &[RawWord::atom(atoms.intern("seq_trace")), label, info],
        )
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
        {
            let mut state = lock_dist(&self.dist.state);
            state.node_monitors.retain(|&(pid, _)| pid != dead_pid);
            if state.starting == Some(dead_pid) {
                // The `net_kernel` bringing a node up died before publishing it, as
                // OTP's half-started distribution dies with its `net_kernel`: the
                // listener and EPMD lease close, and a later start begins afresh.
                state.starting = None;
                state.pending = None;
            }
        }
        if let Some(node) = self.node() {
            node.notify_local_process_exit(dead_pid, reason.clone(), seq_token.cloned());
        }
    }

    fn dist_is_alive(&self) -> bool {
        self.node().is_some()
    }

    fn dist_remote_monitor_target(&self, mon_ref_id: u64) -> Option<DetachedTerm> {
        let (peer, target) = lock_any(&self.remote_monitors).get(&mon_ref_id).cloned()?;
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
        Some(dreamvm_distribution::core_dist::detached_slab_to_term(
            slab, root,
        ))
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
        let kinds: Vec<CoreNodesKind> = match filter_words {
            None => vec![CoreNodesKind::Visible],
            Some(words) => {
                let mut v = Vec::with_capacity(words.len());
                for &w in words {
                    let a = w.as_atom().ok_or(ATOM_BADARG)?;
                    let kind = match atoms.resolve(a).as_deref() {
                        Some("visible") => CoreNodesKind::Visible,
                        Some("hidden") => CoreNodesKind::Hidden,
                        Some("connected") => CoreNodesKind::Connected,
                        Some("this") => CoreNodesKind::This,
                        Some("known") => CoreNodesKind::Known,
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
            .any(|k| matches!(k, CoreNodesKind::This | CoreNodesKind::Known))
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
        if kinds.contains(&CoreNodesKind::Known) {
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
        self.on_connection(&peer, move |node| {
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
        let Some(disconnect) = node.begin_disconnect(&peer) else {
            return Ok(atoms.intern("false"));
        };
        rt.spawn(async move { disconnect.finish(&node).await });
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
            self.dist.monitor_nodes(caller_pid, flag, parsed);
            return Ok(());
        }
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
            match (
                atoms.resolve(kv.0).as_deref(),
                atoms.resolve(kv.1).as_deref(),
            ) {
                (Some("node_type"), Some("visible")) => parsed.node_type = CoreNodeTypeOpt::Visible,
                (Some("node_type"), Some("hidden")) => parsed.node_type = CoreNodeTypeOpt::Hidden,
                (Some("node_type"), Some("all")) => parsed.node_type = CoreNodeTypeOpt::All,
                (Some("connection_id"), Some("true")) => parsed.conn_id = true,
                (Some("connection_id"), Some("false")) => parsed.conn_id = false,
                (Some("nodedown_reason"), Some("true")) => parsed.reason = true,
                (Some("nodedown_reason"), Some("false")) => parsed.reason = false,
                _ => return Err(ATOM_BADARG),
            }
        }
        self.dist.monitor_nodes(caller_pid, flag, parsed);
        Ok(())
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
        let det = DetachedTerm::from_owner(heap, msg_word);
        let tok = seq_token.as_ref().map(wire_seq_token);
        if !self.is_up(&node, &peer) {
            if noconnect && !self.is_connecting(&peer) {
                return Ok("noconnect");
            }
            let to = peer.clone();
            self.on_connection(&peer, move |node| {
                if let Some(node) = node {
                    let _ = node.send_detached_to_pid_from_with(
                        &to,
                        Some(caller_pid),
                        to_slot,
                        remote_id_serial,
                        det,
                        tok,
                        TxAdmission::Admit,
                    );
                }
            });
            return Ok("ok");
        }
        if let Some(status) = self.busy_status(&node, &peer, caller_pid, nosuspend) {
            return status;
        }
        match node.send_detached_to_pid_from_with(
            &peer,
            Some(caller_pid),
            to_slot,
            remote_id_serial,
            det,
            tok,
            TxAdmission::Admit,
        ) {
            Ok(()) => Ok("ok"),
            // The command queue filled between the check and the send.
            Err(CoreNodeError::TxQueueFull { .. }) => self
                .busy_status(&node, &peer, caller_pid, nosuspend)
                .unwrap_or(Ok("ok")),
            Err(_) => Ok("ok"),
        }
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
        let det = DetachedTerm::from_owner(heap, msg_word);
        let tok = seq_token.as_ref().map(wire_seq_token);
        if !self.is_up(&node, &peer) {
            if noconnect && !self.is_connecting(&peer) {
                return Ok("noconnect");
            }
            let to = peer.clone();
            self.on_connection(&peer, move |node| {
                if let Some(node) = node {
                    let _ = node.alias_send_with(
                        &to,
                        caller_pid,
                        wire_ref,
                        det,
                        tok,
                        TxAdmission::Admit,
                    );
                }
            });
            return Ok("ok");
        }
        if let Some(status) = self.busy_status(&node, &peer, caller_pid, nosuspend) {
            return status;
        }
        match node.alias_send_with(&peer, caller_pid, wire_ref, det, tok, TxAdmission::Admit) {
            Ok(()) => Ok("ok"),
            // The command queue filled between the check and the send.
            Err(CoreNodeError::TxQueueFull { .. }) => self
                .busy_status(&node, &peer, caller_pid, nosuspend)
                .unwrap_or(Ok("ok")),
            Err(_) => Ok("ok"),
        }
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
        let det = DetachedTerm::from_owner(heap, msg_word);
        let tok = seq_token.as_ref().map(wire_seq_token);
        if !self.is_up(&node, &peer) {
            if noconnect && !self.is_connecting(&peer) {
                return Ok("noconnect");
            }
            let to = peer.clone();
            self.on_connection(&peer, move |node| {
                if let Some(node) = node {
                    let _ = node.reg_send_detached_with(
                        &to,
                        caller_pid,
                        reg_atom,
                        det,
                        tok,
                        TxAdmission::Admit,
                    );
                }
            });
            return Ok("ok");
        }
        if let Some(status) = self.busy_status(&node, &peer, caller_pid, nosuspend) {
            return status;
        }
        match node.reg_send_detached_with(&peer, caller_pid, reg_atom, det, tok, TxAdmission::Admit)
        {
            Ok(()) => Ok("ok"),
            // The command queue filled between the check and the send.
            Err(CoreNodeError::TxQueueFull { .. }) => self
                .busy_status(&node, &peer, caller_pid, nosuspend)
                .unwrap_or(Ok("ok")),
            Err(_) => Ok("ok"),
        }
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
            if node
                .link(&peer, caller_pid, to_slot, remote_id_serial)
                .is_ok()
            {
                return Ok(());
            }
            if !trap_exit {
                return Err(noconn);
            }
        }
        // The link's `noconnection` exit when the connection is never made. The
        // caller recorded the link, so the exit acts through it: trapped as
        // `{'EXIT', Pid, noconnection}`, or taking the caller down.
        let dir = Arc::clone(&self.dir);
        let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
        let to = peer.clone();
        self.on_connection(&peer, move |node| {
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

        let monitors = Arc::clone(&self.remote_monitors);
        let peer_atom = RawWord::atom(atoms.intern(peer.as_str()));
        let to = peer.clone();
        let watch_tag = tag_for_wire;
        self.on_connection(&peer, move |node| {
            let armed = node.is_some_and(|n| {
                n.monitor_p(&to, caller_pid, mon_target, mon_ref_id, watch_tag)
                    .is_ok()
            });
            if armed {
                lock_any(&monitors).insert(mon_ref_id, (to, mon_target));
            } else {
                send_down(noconnection, peer_atom);
            }
        });
        Ok(())
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        let entry = self
            .remote_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&mon_ref_id);
        if let (Some(node), Some((peer, target))) = (self.node(), entry) {
            let _ = node.demonitor_p(&peer, caller_pid, target, mon_ref_id);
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
            self.on_connection(&peer, move |node| {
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
        self.on_connection(&peer, move |node| {
            if let Some(node) = node {
                let _ = node.exit2(&to, caller_pid, to_slot, remote_id_serial, det);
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
        {
            let mut state = lock_dist(&self.dist.state);
            if let Some((prepared, longnames)) = state.boot_prepared.take() {
                // A `-sname`/`-name` boot: `kernel_sup`'s own `net_sup` starts its
                // `net_kernel` child, which binds and registers the configured node.
                if prepared.node.local_name().as_str() != qualified_name || !request.listen {
                    state.boot_prepared = Some((prepared, longnames));
                    return Err(atoms.intern("already_started"));
                }
                let node_atom = atoms.intern(&qualified_name);
                state.starting = Some(caller_pid);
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
            state.starting = Some(caller_pid);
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
                slot.finish_prepare(caller_pid, reply_ref_id, request.longnames, prepared);
            } else {
                let started = bringup.start_outbound(options).await;
                slot.finish_start(caller_pid, reply_ref_id, request.longnames, started);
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
        state.starting = Some(caller_pid);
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
        let mut port = first;
        loop {
            match std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)) {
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
        let mut state = lock_dist(&self.dist.state);
        let Some(PendingNode {
            prepared,
            listener: Some(listener),
            longnames,
            resolution,
        }) = state.pending.take()
        else {
            return Err(ATOM_BADARG);
        };
        state.starting = None;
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
                    .install(&mut state, started, longnames, resolution);
                Ok(())
            }
            Err(error) => {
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
        let (node, runtime, replaced) = {
            let mut state = lock_dist(&self.dist.state);
            if state.pending.take().is_some() {
                // Abandoned between bring-up and publication: the listener and
                // EPMD lease close with it, and the VM was never renamed.
                state.starting = None;
                return true;
            }
            let Some(runtime) = state.runtime.take() else {
                return false;
            };
            state.longnames = None;
            if let Some(node) = &state.node {
                let known = node.nodes_list(&[CoreNodesKind::Known]);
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
                        &token.label,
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
        self.on_connection(&peer, move |node| {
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
                send_error_reply(noconn);
            }
        });
        Ok((req_ref_id, mon_opt))
    }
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
            (Some("list"), Some("true")) => parsed.info_map = false,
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

/// The POSIX reason atom `inet` reports for a listen failure.
fn posix_atom(error: &std::io::Error, atoms: &AtomTable) -> u32 {
    let name = match error.kind() {
        std::io::ErrorKind::AddrInUse => "eaddrinuse",
        std::io::ErrorKind::AddrNotAvailable => "eaddrnotavail",
        std::io::ErrorKind::PermissionDenied => "eacces",
        _ => "einval",
    };
    atoms.intern(name)
}
