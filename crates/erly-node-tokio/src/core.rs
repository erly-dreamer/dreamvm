//! Shared routing and registry state for an async [`crate::Node`].
//!
//! `NodeCore` is held behind `Arc<tokio::sync::Mutex<NodeCore>>` so multiple
//! tokio tasks (the per-peer drive tasks, the public API methods) can share it
//! safely. Per ADR 0028, `tokio::sync::Mutex` is used because lock holds span
//! `.await` points in the drive loop.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use erly_erldist::{DFlags, DistMessage, MonitorTarget};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// MonitorEntry
// ---------------------------------------------------------------------------

/// A registered monitor: from_pid is watching target.
struct MonitorEntry {
    from: Pid,
    target: MonitorTarget,
}

use crate::config::NodeMode;
use crate::error::NodeError;
use crate::events::{NodeDownReason, PeerDirection};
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
    pub(crate) token: u64,
    pub(crate) tx: tokio::sync::mpsc::UnboundedSender<DistMessage>,
    pub(crate) task_abort: Option<tokio::task::AbortHandle>,
    /// Negotiated capability flags. Retained for Mode B/C when we need to
    /// inspect dflags for conditional protocol message encoding.
    #[allow(dead_code)]
    pub(crate) dflags: DFlags,
    /// Peer creation counter from the handshake.
    #[allow(dead_code)]
    pub(crate) creation: u32,
    pub(crate) direction: PeerDirection,
}

impl PeerSender {
    fn abort_task(&self) {
        if let Some(handle) = &self.task_abort {
            handle.abort();
        }
    }
}

pub(crate) enum RegisterPeer {
    Inserted,
    Existing(tokio::sync::mpsc::UnboundedSender<DistMessage>),
}

static NEXT_PEER_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_peer_token() -> u64 {
    NEXT_PEER_TOKEN.fetch_add(1, Ordering::Relaxed)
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
    /// Active monitors: ref -> (from_pid, target). Keyed by the monitor ref
    /// returned to the caller. `MonitorDown` events are fired here when
    /// a local pid is removed via `exit`.
    monitor_registry: HashMap<Ref, MonitorEntry>,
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
            monitor_registry: HashMap::new(),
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
    ///
    /// Matches OTP's `dec_is_this_node` check (external.c:3107-3113, used at
    /// external.c:3159 in `dec_pid`): both the node sysname AND the creation
    /// counter must match. A pid with the right name but a stale creation
    /// belongs to a previous incarnation of this node and must not be treated
    /// as local.
    pub(crate) fn is_local_pid(&self, pid: &Pid) -> bool {
        NodeName::parse(pid.node().as_str())
            .map(|n| n == self.name && pid.creation() == self.creation)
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
    pub(crate) fn register_peer(&mut self, name: NodeName, sender: PeerSender) -> RegisterPeer {
        if sender.direction == PeerDirection::Outbound
            && let Some(current) = self.peer_senders.get(&name)
        {
            return RegisterPeer::Existing(current.tx.clone());
        }

        if let Some(old) = self.peer_senders.remove(&name) {
            old.abort_task();
            self.push_peer_disconnected(name.clone(), NodeDownReason::Closed);
            self.on_peer_disconnect(&name);
        }
        let direction = sender.direction;
        self.peer_senders.insert(name.clone(), sender);
        self.pending_events
            .push_back(crate::events::NodeEvent::PeerConnected {
                node: name,
                direction,
            });
        RegisterPeer::Inserted
    }

    pub(crate) fn attach_peer_task(
        &mut self,
        name: &NodeName,
        token: u64,
        abort: tokio::task::AbortHandle,
    ) -> bool {
        let Some(current) = self.peer_senders.get_mut(name) else {
            return false;
        };
        if current.token != token {
            return false;
        }
        current.task_abort = Some(abort);
        true
    }

    pub(crate) fn is_peer_current(&self, name: &NodeName, token: u64) -> bool {
        self.peer_senders
            .get(name)
            .is_some_and(|current| current.token == token)
    }

    /// Deregister a peer that closed or errored. Called by the drive task.
    pub(crate) fn deregister_peer(&mut self, name: &NodeName, token: u64, reason: NodeDownReason) {
        let Some(current) = self.peer_senders.get(name) else {
            return;
        };
        if current.token != token {
            return;
        }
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
    /// in one locked call, matching `erly-node-blocking`'s `spawn_local_named`.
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
    /// `erly-node-blocking`.
    pub(crate) fn reply_gen_call(
        &mut self,
        envelope: &crate::gen_call::GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        use erly_erldist::DistMessage;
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
                let self_pid = self.process_registry.peek_or_synthetic_pid(&self.name);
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
    // Monitor / demonitor / exit
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a reference and records the entry in the monitor registry.
    /// At v0.1 (Mode A) the wire-send for remote monitors is deferred; only
    /// local-pid monitors fire `MonitorDown` events (via `exit`).
    pub(crate) fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        self.monitor_registry
            .insert(ref_.clone(), MonitorEntry { from, target });
        Ok(ref_)
    }

    /// Remove a monitor by reference.
    ///
    /// If the target was a remote pid, no wire DemonitorP is sent at v0.1
    /// (Mode A). Removing a local monitor suppresses the pending `MonitorDown`
    /// that would fire if the process exits later.
    pub(crate) fn demonitor(&mut self, _from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.monitor_registry.remove(&ref_);
        Ok(())
    }

    /// Send an exit signal to `to`.
    ///
    /// For a local subscribed pid:
    /// - If `trap_exit = true` on the mailbox: deliver `MailboxEvent::Exit`.
    /// - Otherwise: deliver `MailboxEvent::Killed` (the mailbox closes).
    ///
    /// Fires `MailboxEvent::MonitorDown` to any `from` pid that was monitoring
    /// the exiting pid.
    ///
    /// For a remote pid: deferred at v0.1 (Mode A has no outbound `Exit2` path
    /// without a peer connection; silently dropped if no peer is connected).
    pub(crate) fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        if self.is_local_pid(&to) {
            // Check if the target has a mailbox with trap_exit.
            // The MailboxManager's slot carries the trap_exit flag.
            let traps = self.mailbox_manager.trap_exit_for(&to);
            if traps {
                self.mailbox_manager.enqueue(
                    &to,
                    crate::mailbox::MailboxEvent::Exit {
                        from: self.process_registry.peek_or_synthetic_pid(&self.name),
                        reason: reason.clone(),
                    },
                );
            } else {
                self.mailbox_manager.enqueue(
                    &to,
                    crate::mailbox::MailboxEvent::Killed {
                        reason: reason.clone(),
                    },
                );
            }
            // Fire MonitorDown to all watchers of this pid.
            self.fire_monitor_down_for_pid(&to, reason);
        } else if let Ok(node) = NodeName::parse(to.node().as_str()) {
            // Outbound Exit2: silently drop if not connected (Mode A).
            if self.peer_senders.contains_key(&node) {
                let from_pid = self.process_registry.peek_or_synthetic_pid(&self.name);
                let msg = DistMessage::Exit2 {
                    from: from_pid,
                    to,
                    reason,
                    trace_token: None,
                };
                let _ = self.send_to_peer_tx(&node, msg);
            }
        }
        Ok(())
    }

    /// Fire `MonitorDown` events to all pids that were watching `exited_pid`.
    fn fire_monitor_down_for_pid(&mut self, exited_pid: &Pid, reason: Term) {
        // Collect refs where target == Pid(exited_pid).
        let firing: Vec<Ref> = self
            .monitor_registry
            .iter()
            .filter(|(_, entry)| matches!(&entry.target, MonitorTarget::Pid(p) if p == exited_pid))
            .map(|(r, _)| r.clone())
            .collect();

        for ref_ in firing {
            if let Some(entry) = self.monitor_registry.remove(&ref_) {
                // Local-pid monitors only (the filter at `firing` ensures
                // `entry.target` is `MonitorTarget::Pid(_)`); the `Object`
                // term in the `'DOWN'` 5-tuple is the pid itself.
                let target_term = match entry.target {
                    MonitorTarget::Pid(p) => Term::Pid(p),
                    MonitorTarget::Name(name) => {
                        // Unreachable per the filter above, but be defensive
                        // so future Mode B/C wiring that fires named-target
                        // DOWNs through this helper does not silently produce
                        // the wrong term shape.
                        //
                        // OTP builds a `{Name, Node}` 2-tuple for the `Object`
                        // field of the 'DOWN' 5-tuple when monitoring a
                        // registered name (erl_proc_sig_queue.c:2866-2884,
                        // `TUPLE2(name, node)`). A bare atom is wrong.
                        debug_assert!(false, "fire_monitor_down_for_pid invoked with Name target",);
                        let node_atom = Term::Atom(
                            Atom::from_utf8(self.name.as_str().as_bytes())
                                .expect("NodeName is always valid UTF-8"),
                        );
                        Term::Tuple(vec![Term::Atom(name), node_atom])
                    }
                };
                self.mailbox_manager.enqueue(
                    &entry.from,
                    crate::mailbox::MailboxEvent::MonitorDown {
                        ref_,
                        target: target_term,
                        reason: reason.clone(),
                    },
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Pending events
    // -----------------------------------------------------------------------

    pub(crate) fn take_pending_events(&mut self) -> Vec<crate::events::NodeEvent> {
        self.pending_events.drain(..).collect()
    }
}

impl Drop for NodeCore {
    fn drop(&mut self) {
        for sender in self.peer_senders.values() {
            sender.abort_task();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_name(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid node name")
    }

    fn core() -> NodeCore {
        NodeCore::new(
            node_name("local@127.0.0.1"),
            1,
            NodeMode::Hidden,
            MailboxOverflowPolicy::Unbounded,
        )
    }

    fn sender(token: u64, direction: PeerDirection) -> PeerSender {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        PeerSender {
            token,
            tx,
            task_abort: None,
            dflags: DFlags::default(),
            creation: 1,
            direction,
        }
    }

    #[test]
    fn outbound_register_reuses_existing_peer_slot() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        assert!(matches!(
            core.register_peer(peer.clone(), sender(1, PeerDirection::Inbound)),
            RegisterPeer::Inserted
        ));

        let existing = match core.register_peer(peer.clone(), sender(2, PeerDirection::Outbound)) {
            RegisterPeer::Existing(tx) => tx,
            RegisterPeer::Inserted => panic!("outbound registration should reuse existing peer"),
        };

        assert!(core.is_peer_current(&peer, 1));
        assert!(!core.is_peer_current(&peer, 2));
        assert_eq!(core.peer_count(), 1);
        assert!(existing.same_channel(&core.peer_senders[&peer].tx));
    }

    #[test]
    fn inbound_register_replaces_existing_peer_slot() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        assert!(matches!(
            core.register_peer(peer.clone(), sender(1, PeerDirection::Outbound)),
            RegisterPeer::Inserted
        ));
        assert!(matches!(
            core.register_peer(peer.clone(), sender(2, PeerDirection::Inbound)),
            RegisterPeer::Inserted
        ));

        assert!(!core.is_peer_current(&peer, 1));
        assert!(core.is_peer_current(&peer, 2));
        assert_eq!(core.peer_count(), 1);
        assert_eq!(core.peer_senders[&peer].direction, PeerDirection::Inbound);
    }
}
