//! Shared routing and registry state for an async [`crate::Node`].
//!
//! `NodeCore` is held behind `Arc<tokio::sync::Mutex<NodeCore>>` so multiple
//! tokio tasks (the per-peer drive tasks, the public API methods) can share it
//! safely. Per ADR 0028, `tokio::sync::Mutex` is used because lock holds span
//! `.await` points in the drive loop.

use std::collections::{HashMap, VecDeque};

use rizer_erldist::{DFlags, DistMessage, MonitorTarget};
use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::config::NodeMode;
use crate::error::NodeError;
use crate::identity::ProcessRegistry;
use crate::mailbox::{
    AsyncMailbox, MailboxEvent, MailboxManager, MailboxOptions, MailboxOverflowPolicy,
};
use crate::names::NamedProcessRegistry;

// ---------------------------------------------------------------------------
// PeerSender
// ---------------------------------------------------------------------------

/// Sender half of an async peer connection, held in the peer registry.
///
/// The drive task owns the full `DistConnection`; the core only holds the
/// outbound MPSC sender so it can push messages without requiring the drive
/// task to yield its connection.
pub(crate) struct PeerSender {
    pub(crate) tx: tokio::sync::mpsc::UnboundedSender<DistMessage>,
    /// Negotiated capability flags. Retained for Mode B/C when we need to
    /// inspect dflags for conditional protocol message encoding.
    #[allow(dead_code)]
    pub(crate) dflags: DFlags,
    /// Peer creation counter from the handshake.
    #[allow(dead_code)]
    pub(crate) creation: u32,
    pub(crate) direction: crate::events::PeerDirection,
}

// ---------------------------------------------------------------------------
// NodeCore
// ---------------------------------------------------------------------------

/// Shared routing and registry state for an async [`crate::Node`].
///
/// All mutable state lives here. Lock granularity: every public API call
/// acquires the mutex for its entire duration. The drive loop drops the lock
/// before awaiting the adapter's `poll()`.
pub(crate) struct NodeCore {
    pub(crate) name: NodeName,
    /// Creation counter. Retained for Mode B/C outbound message encoding.
    #[allow(dead_code)]
    pub(crate) creation: u32,
    /// Node visibility mode. Retained for Mode B/C acceptor predicate.
    #[allow(dead_code)]
    pub(crate) mode: NodeMode,
    pub(crate) process_registry: ProcessRegistry,
    pub(crate) named_processes: NamedProcessRegistry,
    pub(crate) mailbox_manager: MailboxManager,
    pub(crate) mailbox_overflow_default: MailboxOverflowPolicy,
    /// Per-peer outbound senders, keyed by peer name. Drive tasks register here
    /// after a successful handshake and deregister on close.
    pub(crate) peer_senders: HashMap<NodeName, PeerSender>,
    /// Consumer-facing events queued during routing (disconnects, etc.).
    pub(crate) pending_events: VecDeque<crate::events::NodeEvent>,
}

impl NodeCore {
    pub(crate) fn new(
        name: NodeName,
        creation: u32,
        mode: NodeMode,
        mailbox_overflow_default: MailboxOverflowPolicy,
    ) -> Self {
        let node_atom =
            Atom::from_utf8(name.as_str().as_bytes()).expect("NodeName is always valid UTF-8");
        Self {
            name: name.clone(),
            creation,
            mode,
            process_registry: ProcessRegistry::new(node_atom, creation),
            named_processes: NamedProcessRegistry::new(),
            mailbox_manager: MailboxManager::new(),
            mailbox_overflow_default,
            peer_senders: HashMap::new(),
            pending_events: VecDeque::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Pid / ref allocation
    // -----------------------------------------------------------------------

    pub(crate) fn local_pid(&mut self) -> Pid {
        self.process_registry.allocate_pid()
    }

    pub(crate) fn local_ref(&mut self) -> Ref {
        self.process_registry.allocate_ref()
    }

    /// Whether `pid` was allocated by this node.
    pub(crate) fn is_local_pid(&self, pid: &Pid) -> bool {
        NodeName::parse(pid.node().as_str())
            .map(|n| n == self.name)
            .unwrap_or(false)
    }

    // -----------------------------------------------------------------------
    // Name registry
    // -----------------------------------------------------------------------

    pub(crate) fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.named_processes.register_name(name, pid)
    }

    pub(crate) fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.named_processes.unregister_name(name)
    }

    pub(crate) fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.named_processes.whereis(name)
    }

    pub(crate) fn registered_names(&self) -> Vec<Atom> {
        self.named_processes.registered_names()
    }

    // -----------------------------------------------------------------------
    // Peer registry
    // -----------------------------------------------------------------------

    pub(crate) fn peers(&self) -> Vec<NodeName> {
        let mut names: Vec<NodeName> = self.peer_senders.keys().cloned().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }

    pub(crate) fn peer_count(&self) -> usize {
        self.peer_senders.len()
    }

    /// Register a newly-established peer connection. Called by the drive task
    /// after handshake completes.
    pub(crate) fn register_peer(&mut self, name: NodeName, sender: PeerSender) {
        // If a slot already exists (e.g. a stale connection), clean up first.
        if self.peer_senders.contains_key(&name) {
            self.push_peer_disconnected(name.clone(), crate::events::NodeDownReason::Closed);
        }
        let direction = sender.direction;
        self.peer_senders.insert(name.clone(), sender);
        self.pending_events
            .push_back(crate::events::NodeEvent::PeerConnected {
                node: name,
                direction,
            });
    }

    /// Deregister a peer that closed or errored. Called by the drive task.
    pub(crate) fn deregister_peer(
        &mut self,
        name: &NodeName,
        reason: crate::events::NodeDownReason,
    ) {
        if self.peer_senders.remove(name).is_some() {
            self.push_peer_disconnected(name.clone(), reason);
            self.on_peer_disconnect(name);
        }
    }

    fn push_peer_disconnected(&mut self, node: NodeName, reason: crate::events::NodeDownReason) {
        self.pending_events
            .push_back(crate::events::NodeEvent::PeerDisconnected { node, reason });
    }

    /// Deliver monitor DOWN messages when a peer goes away.
    fn on_peer_disconnect(&mut self, _peer: &NodeName) {
        // v0.1: link/monitor registries are out of scope for the Mode-A
        // initiator-only build. The hook is here so the drive task's deregister
        // path is correct and monitor support can land without restructuring.
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    pub(crate) fn send_to_peer_tx(
        &self,
        peer: &NodeName,
        msg: DistMessage,
    ) -> Result<(), NodeError> {
        if let Some(entry) = self.peer_senders.get(peer) {
            // send fails only if the receiver (drive task) is gone; treat as
            // peer-not-connected (the drive task deregisters before closing).
            entry
                .tx
                .send(msg)
                .map_err(|_| NodeError::PeerNotConnected { node: peer.clone() })
        } else {
            Err(NodeError::PeerNotConnected { node: peer.clone() })
        }
    }

    // -----------------------------------------------------------------------
    // Mailbox
    // -----------------------------------------------------------------------

    pub(crate) fn subscribe(&mut self, pid: Pid) -> Option<AsyncMailbox> {
        if !self.is_local_pid(&pid) {
            return None;
        }
        let policy = self.mailbox_overflow_default.clone();
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        Some(self.mailbox_manager.subscribe(pid, options))
    }

    pub(crate) fn subscribe_with_options(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Option<AsyncMailbox> {
        if !self.is_local_pid(&pid) {
            return None;
        }
        Some(self.mailbox_manager.subscribe(pid, options))
    }

    /// Allocate a local pid and subscribe its mailbox atomically.
    pub(crate) fn spawn_local(&mut self, options: MailboxOptions) -> (Pid, AsyncMailbox) {
        let pid = self.process_registry.allocate_pid();
        let mailbox = self.mailbox_manager.subscribe(pid.clone(), options);
        (pid, mailbox)
    }

    /// Allocate a pid, subscribe a mailbox, and register it under `name` -- all
    /// in one locked call, matching `rizer-node-blocking`'s `spawn_local_named`.
    pub(crate) fn spawn_local_named(
        &mut self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, AsyncMailbox), NodeError> {
        let pid = self.process_registry.allocate_pid();
        let mailbox = self.mailbox_manager.subscribe(pid.clone(), options);
        self.named_processes.register_name(name, pid.clone())?;
        Ok((pid, mailbox))
    }

    /// Unsubscribe a pid's mailbox slot. Used by NodePeerHandle drop cleanup
    /// when Mode B/C hosted clients land.
    #[allow(dead_code)]
    pub(crate) fn unsubscribe_pid(&mut self, pid: &Pid) {
        self.mailbox_manager.unsubscribe(pid);
    }

    /// Deliver a message to a local pid's mailbox.
    ///
    /// Silently drops if the pid is not subscribed (matches OTP `!` semantics).
    pub(crate) fn deliver_local(&self, pid: &Pid, event: MailboxEvent) {
        self.mailbox_manager.enqueue(pid, event);
    }

    // -----------------------------------------------------------------------
    // gen:call
    // -----------------------------------------------------------------------

    /// Send a gen:call reply for `envelope`.
    ///
    /// Routes via `AliasSend` (OTP 24+ alias path) or `Send` with a 2-tuple
    /// for the legacy path. Mirrors `NodeCore::reply_gen_call` in
    /// `rizer-node-blocking`.
    pub(crate) fn reply_gen_call(
        &mut self,
        envelope: &crate::gen_call::GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        use rizer_erldist::DistMessage;
        let from_node = match NodeName::parse(envelope.from_pid.node().as_str()).ok() {
            Some(n) => n,
            None => return Ok(()),
        };

        match &envelope.tag {
            crate::gen_call::GenCallTag::Mref(mref) => {
                let reply_msg = Term::Tuple(vec![Term::Reference(mref.clone()), reply]);
                let msg = DistMessage::Send {
                    to: envelope.from_pid.clone(),
                    message: reply_msg,
                    trace_token: None,
                };
                // Fire-and-forget if peer gone.
                let _ = self.send_to_peer_tx(&from_node, msg);
            }
            crate::gen_call::GenCallTag::Alias(alias_ref) => {
                let alias_atom = crate::gen_call::alias_atom();
                let alias_term = Term::List {
                    elements: vec![Term::Atom(alias_atom)],
                    tail: Box::new(Term::Reference(alias_ref.clone())),
                };
                let reply_msg = Term::Tuple(vec![alias_term, reply]);
                let self_pid = self.process_registry.allocate_pid();
                let msg = DistMessage::AliasSend {
                    from: self_pid,
                    alias: alias_ref.clone(),
                    message: reply_msg,
                    trace_token: None,
                };
                let _ = self.send_to_peer_tx(&from_node, msg);
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Monitor (stubs -- Mode A has no inbound; outbound monitor support is
    // deferred to the Mode B/C buildout when link/monitor registries land)
    // -----------------------------------------------------------------------

    pub(crate) fn monitor(&mut self, _from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        // Outbound monitor wire-send: deferred; log intent for completeness.
        match &target {
            MonitorTarget::Pid(to_pid) => {
                if let Ok(node) = NodeName::parse(to_pid.node().as_str()) {
                    // Would send MonitorP to peer here when monitor registry lands.
                    let _ = node;
                }
            }
            MonitorTarget::Name(_) => {}
        }
        Ok(ref_)
    }

    // -----------------------------------------------------------------------
    // Pending events
    // -----------------------------------------------------------------------

    pub(crate) fn take_pending_events(&mut self) -> Vec<crate::events::NodeEvent> {
        self.pending_events.drain(..).collect()
    }
}
