//! [`Node`] -- the tokio async BEAM distribution node.
//!
//! At v0.1 this is **Mode A only**: initiator-only. The node does not bind a
//! TCP listener or register with EPMD. It connects outbound to peers, drives
//! them in per-peer tokio tasks, and exposes async mailboxes per local pid.
//!
//! Mode B (accept inbound connections from a listener) and Mode C (visible
//! cluster member with EPMD registration) are deferred until the async
//! acceptor-path handshake bug in `rizer-erldist-tokio` is fixed. See
//! `docs/crates/rizer-node-tokio.md` Out-of-scope section.

use std::sync::Arc;
use std::time::Duration;

use rizer_erldist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole, MonitorTarget};
use rizer_erldist_tokio::{ConnectOptions, connect, connect_at};
use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid, Ref};
use tokio::sync::Mutex;

use crate::config::{NodeConfig, NodeMode};
use crate::conn::{PeerConnError, run_peer_task};
use crate::core::{NodeCore, PeerSender};
use crate::error::NodeError;
use crate::events::{NodeEvent, PeerDirection};
use crate::gen_call::GenCallEnvelope;
use crate::mailbox::{AsyncMailbox, MailboxEvent, MailboxOptions};
use crate::send_target::SendTarget;

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

/// A tokio async Rust-side BEAM distribution node (Mode A, initiator-only).
///
/// `Node` is `Clone`: each clone refers to the same shared `NodeCore`. Clone
/// to share the node handle between tasks without `Arc`-wrapping at the call
/// site.
///
/// Drive loop: each peer runs in its own tokio task (spawned by
/// [`Node::connect_to`] or [`Node::connect_to_addr`]). The core mutex is held
/// briefly for routing and registration; it is NOT held while awaiting I/O.
///
/// See `docs/crates/rizer-node-tokio.md` for full scope and design notes.
#[derive(Clone)]
pub struct Node {
    /// Cached node name; authoritative copy lives in `NodeCore`.
    name: NodeName,
    /// Cached creation; mirrors `NodeCore`.
    creation: u32,
    /// Distribution flags for outbound handshakes.
    dflags: DFlags,
    /// Cookie for dist authentication.
    cookie: String,
    /// Net tick time threaded to `ConnectOptions`.
    net_ticktime: Duration,
    /// EPMD socket address for outbound lookups.
    epmd_address: std::net::SocketAddr,
    /// Shared routing + registry state.
    core: Arc<Mutex<NodeCore>>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("name", &self.name)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// Build a Mode-A node from `config`.
    ///
    /// No listener is bound; no EPMD registration happens. Use
    /// [`Node::connect_to`] to establish outbound connections.
    pub fn new(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let dflags = mode_dflags(config.mode);
        let core = NodeCore::new(
            config.name.clone(),
            config.creation,
            config.mode,
            config.mailbox_overflow_default,
        );
        Ok(Self {
            name: config.name,
            creation: config.creation,
            dflags,
            cookie: config.cookie,
            net_ticktime: config.net_ticktime,
            epmd_address: config.epmd_address,
            core: Arc::new(Mutex::new(core)),
        })
    }

    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    // -----------------------------------------------------------------------
    // Pid / ref allocation
    // -----------------------------------------------------------------------

    /// Allocate a fresh local pid.
    pub async fn local_pid(&self) -> Pid {
        self.core.lock().await.local_pid()
    }

    /// Allocate a fresh local reference.
    pub async fn local_ref(&self) -> Ref {
        self.core.lock().await.local_ref()
    }

    // -----------------------------------------------------------------------
    // Name registry
    // -----------------------------------------------------------------------

    /// Register a name -> pid mapping.
    pub async fn register_name(&self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.core.lock().await.register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    pub async fn unregister_name(&self, name: Atom) -> Result<(), NodeError> {
        self.core.lock().await.unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub async fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.core.lock().await.whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub async fn registered_names(&self) -> Vec<Atom> {
        self.core.lock().await.registered_names()
    }

    // -----------------------------------------------------------------------
    // Peer info
    // -----------------------------------------------------------------------

    /// All currently-connected peer names, sorted alphabetically.
    pub async fn peers(&self) -> Vec<NodeName> {
        self.core.lock().await.peers()
    }

    /// Number of currently-connected peers.
    pub async fn peer_count(&self) -> usize {
        self.core.lock().await.peer_count()
    }

    // -----------------------------------------------------------------------
    // Mailboxes
    // -----------------------------------------------------------------------

    /// Subscribe to messages for `pid` using the node's default overflow policy.
    ///
    /// Returns `None` if `pid` was not allocated by this node (foreign pid).
    pub async fn subscribe(&self, pid: Pid) -> Option<AsyncMailbox> {
        self.core.lock().await.subscribe(pid)
    }

    /// Subscribe to messages for `pid` with fully-specified `options`.
    pub async fn subscribe_with_options(
        &self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Option<AsyncMailbox> {
        self.core.lock().await.subscribe_with_options(pid, options)
    }

    /// Allocate a local pid and subscribe its mailbox atomically.
    pub async fn spawn_local(&self, options: MailboxOptions) -> (Pid, AsyncMailbox) {
        self.core.lock().await.spawn_local(options)
    }

    /// Allocate a pid, subscribe a mailbox, and register it under `name` --
    /// atomically from the caller's perspective.
    pub async fn spawn_local_named(
        &self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, AsyncMailbox), NodeError> {
        self.core.lock().await.spawn_local_named(name, options)
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Send `message` to `target`.
    ///
    /// Fire-and-forget for `LocalPid` / `RemotePid` / `RemoteName` (matches
    /// OTP `!` semantics). `LocalName` returns `Err` if the name is not
    /// registered.
    pub async fn send(&self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        let mut core = self.core.lock().await;
        match target {
            SendTarget::LocalPid(pid) => {
                core.deliver_local(&pid, MailboxEvent::Message(message));
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let pid = core
                    .named_processes
                    .whereis(&name)
                    .ok_or(NodeError::NameNotRegistered { name })?;
                core.deliver_local(&pid, MailboxEvent::Message(message));
                Ok(())
            }
            SendTarget::RemotePid(pid) => {
                if let Some(node) = pid_node_name(&pid) {
                    let msg = rizer_erldist::DistMessage::Send {
                        to: pid,
                        message,
                        trace_token: None,
                    };
                    // Silently drop if peer gone.
                    let _ = core.send_to_peer_tx(&node, msg);
                }
                Ok(())
            }
            SendTarget::RemoteName { node, name } => {
                let self_pid = core.process_registry.allocate_pid();
                let msg = rizer_erldist::DistMessage::RegSend {
                    from: self_pid,
                    to_name: name,
                    message,
                    trace_token: None,
                };
                let _ = core.send_to_peer_tx(&node, msg);
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // gen:call reply
    // -----------------------------------------------------------------------

    /// Reply to a decoded `'$gen_call'` envelope.
    pub async fn reply_gen_call(
        &self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        self.core.lock().await.reply_gen_call(envelope, reply)
    }

    // -----------------------------------------------------------------------
    // Monitor / demonitor / exit
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// At v0.1 (Mode A) this allocates a reference and records the entry in
    /// the monitor registry. `MonitorDown` events are fired for local-pid
    /// targets when `Node::exit` is called on that pid.
    pub async fn monitor(&self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        self.core.lock().await.monitor(from, target)
    }

    /// Remove a monitor by reference.
    ///
    /// Suppresses future `MonitorDown` for the given ref. At v0.1 (Mode A)
    /// no wire DemonitorP is sent for remote monitors.
    pub async fn demonitor(&self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.core.lock().await.demonitor(from, ref_)
    }

    /// Send an exit signal to `to`.
    ///
    /// For a local subscribed pid: if `trap_exit = true`, delivers
    /// `MailboxEvent::Exit`; otherwise delivers `MailboxEvent::Killed` and
    /// fires `MonitorDown` to all watchers of that pid.
    ///
    /// For a remote pid: sends `DistMessage::Exit2` if the peer is connected.
    /// At v0.1 (Mode A) remote exits are silently dropped if no peer is live.
    pub async fn exit(&self, to: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.lock().await.exit(to, reason)
    }

    // -----------------------------------------------------------------------
    // Pending events (polling API)
    // -----------------------------------------------------------------------

    /// Drain and return any queued consumer-facing events.
    pub async fn take_pending_events(&self) -> Vec<NodeEvent> {
        self.core.lock().await.take_pending_events()
    }

    // -----------------------------------------------------------------------
    // Outbound connect
    // -----------------------------------------------------------------------

    /// Connect to `peer` by EPMD lookup.
    ///
    /// Resolves the peer's TCP address via EPMD, performs the async dist
    /// handshake, registers the peer in `NodeCore`, and spawns a per-peer
    /// drive task on the current tokio runtime. Returns a handle to the peer.
    pub async fn connect_to(&self, peer: NodeName) -> Result<NodePeerHandle, NodeError> {
        let identity = self.handshake_identity();
        let opts = self.connect_options();
        let conn = connect(&identity, &peer, &self.cookie, &opts)
            .await
            .map_err(|e| NodeError::ConnectFailed {
                node: peer.clone(),
                reason: e.to_string(),
            })?;

        self.register_and_spawn_peer(peer, conn).await
    }

    /// Connect to `peer` at an explicit socket address, bypassing EPMD.
    ///
    /// Useful for tests that do not have a running EPMD daemon.
    pub async fn connect_to_addr(
        &self,
        peer: NodeName,
        addr: std::net::SocketAddr,
    ) -> Result<NodePeerHandle, NodeError> {
        let identity = self.handshake_identity();
        let opts = self.connect_options();
        let conn = connect_at(addr, &identity, &peer, &self.cookie, &opts)
            .await
            .map_err(|e| NodeError::ConnectFailed {
                node: peer.clone(),
                reason: e.to_string(),
            })?;

        self.register_and_spawn_peer(peer, conn).await
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            epmd_address: self.epmd_address,
            net_ticktime: self.net_ticktime,
            ..ConnectOptions::default()
        }
    }

    fn handshake_identity(&self) -> HandshakeIdentity {
        HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        )
    }

    async fn register_and_spawn_peer(
        &self,
        peer_name: NodeName,
        conn: rizer_erldist_tokio::DistConnection,
    ) -> Result<NodePeerHandle, NodeError> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = PeerSender {
            tx: tx.clone(),
            dflags: conn.negotiated_flags(),
            creation: conn.peer().creation,
            direction: PeerDirection::Outbound,
        };

        {
            let mut core = self.core.lock().await;
            core.register_peer(peer_name.clone(), sender);
        }

        let core = Arc::clone(&self.core);
        let peer_name_task = peer_name.clone();
        tokio::spawn(async move {
            run_peer_task(peer_name_task, conn, rx, core).await;
        });

        Ok(NodePeerHandle { peer_name, tx })
    }
}

// ---------------------------------------------------------------------------
// NodePeerHandle
// ---------------------------------------------------------------------------

/// Handle to a connected peer. Obtained from [`Node::connect_to`].
pub struct NodePeerHandle {
    /// The peer node name.
    pub peer_name: NodeName,
    tx: tokio::sync::mpsc::UnboundedSender<rizer_erldist::DistMessage>,
}

impl NodePeerHandle {
    /// The connected peer's node name.
    pub fn peer(&self) -> &NodeName {
        &self.peer_name
    }

    /// Send a raw `DistMessage` to this peer.
    ///
    /// Returns `Err` if the peer's drive task has exited.
    pub fn send_raw(&self, msg: rizer_erldist::DistMessage) -> Result<(), PeerConnError> {
        self.tx
            .send(msg)
            .map_err(|_| PeerConnError("peer drive task closed".to_string()))
    }

    /// Whether the peer drive task is still running.
    pub fn is_connected(&self) -> bool {
        !self.tx.is_closed()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mode_dflags(mode: NodeMode) -> DFlags {
    let flags = DFlags::default();
    if mode == NodeMode::Visible {
        return flags.set(DFlag::Published);
    }
    flags
}

/// Parse the node atom of a `Pid` as a `NodeName`.
///
/// Returns `None` if the atom does not parse as `name@host` (e.g. `nonode@nohost`
/// or a synthetic atom).
pub(crate) fn pid_node_name(pid: &Pid) -> Option<NodeName> {
    NodeName::parse(pid.node().as_str()).ok()
}
