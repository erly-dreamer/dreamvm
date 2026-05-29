//! Shared routing and registry state for an async [`crate::Node`].
//!
//! `NodeCore` is held behind `Arc<tokio::sync::Mutex<NodeCore>>` so multiple
//! tokio tasks (the per-peer drive tasks, the public API methods) can share it
//! safely. Per ADR 0028, `tokio::sync::Mutex` is used because lock holds span
//! `.await` points in the drive loop.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use erly_erldist::{
    DFlag, DFlags, DistMessage, MonitorTarget, SpawnOption, SpawnReplyFlags, SpawnResult,
};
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
use crate::events::{NodeDownReason, NodeEvent, PeerDirection};
use crate::identity::ProcessRegistry;
use crate::mailbox::{
    AsyncMailbox, MailboxEvent, MailboxManager, MailboxOptions, MailboxOverflowPolicy,
};
use crate::names::NamedProcessRegistry;
use crate::outbound_capture::{CapturedMessage, CapturedSend};
use crate::spawn::{
    SpawnDecision, SpawnHandler, SpawnMfa, SpawnOpts, SpawnRequest, SpawnRequestHandle,
    SpawnResponse,
};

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
    pub(crate) spawn_handler: Option<Arc<dyn SpawnHandler>>,
    /// Per-peer outbound senders, keyed by peer name. Drive tasks register here
    /// after a successful handshake and deregister on close.
    pub(crate) peer_senders: HashMap<NodeName, PeerSender>,
    /// Consumer-facing events queued during routing (disconnects, etc.).
    pub(crate) pending_events: VecDeque<crate::events::NodeEvent>,
    /// Active monitors: ref -> (from_pid, target). Keyed by the monitor ref
    /// returned to the caller. `MonitorDown` events are fired here when
    /// a local pid is removed via `exit`.
    monitor_registry: HashMap<Ref, MonitorEntry>,
    /// Target node for named-remote monitors (`MonitorTarget::Name` entries
    /// established via [`NodeCore::monitor_named`] for the outbound
    /// `erlang:monitor(process, {Name, Node})` form). Keyed by the monitor
    /// ref. `MonitorTarget::Name` carries no node field, so this side-map
    /// records which peer the name lives on; `on_peer_disconnect` consults it
    /// to fire `{'DOWN', Ref, process, {Name, Node}, noconnection}` to the
    /// local watcher when that peer disconnects. Mirrors
    /// `erly-node-blocking`'s `MonitorRegistry::named_target_node`.
    named_target_node: HashMap<Ref, NodeName>,
    /// Outbound-capture queue. `None` until a consumer calls
    /// [`crate::Node::enable_outbound_capture`]; once `Some`, a remote send with
    /// no live peer sender is queued here as a [`CapturedSend`] instead of being
    /// dropped, so a consumer running its own transport under a Mode-A node can
    /// re-emit it. See `outbound_capture.rs`.
    outbound_capture: Option<VecDeque<CapturedSend>>,
}

impl NodeCore {
    pub(crate) fn new(
        name: NodeName,
        creation: u32,
        mode: NodeMode,
        mailbox_overflow_default: MailboxOverflowPolicy,
        spawn_handler: Option<Arc<dyn SpawnHandler>>,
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
            spawn_handler,
            peer_senders: HashMap::new(),
            pending_events: VecDeque::new(),
            monitor_registry: HashMap::new(),
            named_target_node: HashMap::new(),
            outbound_capture: None,
        }
    }

    /// Enable outbound capture: from now on a remote send with no live peer
    /// sender is queued instead of dropped. Idempotent.
    pub(crate) fn enable_outbound_capture(&mut self) {
        if self.outbound_capture.is_none() {
            self.outbound_capture = Some(VecDeque::new());
        }
    }

    /// Drain every queued [`CapturedSend`]. Empty when capture is disabled or
    /// nothing was captured.
    pub(crate) fn drain_captured_outbound(&mut self) -> Vec<CapturedSend> {
        match &mut self.outbound_capture {
            Some(q) => q.drain(..).collect(),
            None => Vec::new(),
        }
    }

    /// Queue a captured send if capture is enabled and the message maps to a
    /// supported shape (`Send` -> `ToPid`, `RegSend` -> `ToName`). Returns
    /// `true` if it was captured. Other `DistMessage` shapes (spawn replies,
    /// monitor / exit signals) have no peer transport on a Mode-A node either;
    /// they are not part of the pg outbound seam and are left to drop, exactly
    /// as before capture existed.
    fn capture_outbound(&mut self, peer: &NodeName, msg: &DistMessage) -> bool {
        let Some(queue) = self.outbound_capture.as_mut() else {
            return false;
        };
        let message = match msg {
            DistMessage::Send { to, message, .. } => CapturedMessage::ToPid {
                to: to.clone(),
                payload: message.clone(),
            },
            DistMessage::RegSend {
                from,
                to_name,
                message,
                ..
            } => CapturedMessage::ToName {
                from: from.clone(),
                to_name: to_name.clone(),
                payload: message.clone(),
            },
            _ => return false,
        };
        queue.push_back(CapturedSend {
            peer: peer.clone(),
            message,
        });
        true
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

    /// Whether `pid` refers to a live process from this node's perspective.
    ///
    /// For a local pid (same node atom AND creation), returns whether it
    /// currently has a subscribed mailbox. For a remote pid, returns `true`:
    /// liveness of remote pids is the responsibility of the owning node.
    pub(crate) fn is_process_alive(&self, pid: &Pid) -> bool {
        if self.is_local_pid(pid) {
            self.mailbox_manager.contains(pid)
        } else {
            true
        }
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

    /// Deliver monitor DOWN signals when a peer node disconnects.
    ///
    /// Mirrors OTP `dist.c:304-324` `monitor_connection_down`: for every
    /// monitor whose origin (the local watcher) was monitoring a process on
    /// the now-disconnected peer, fire `{'DOWN', Ref, process, Object,
    /// noconnection}` to the watcher and remove the entry. The reason atom is
    /// `am_noconnection` (`dist.c:320`).
    ///
    /// The registry records `from` (the local watcher) and `target`. Three
    /// cases mirror `erly-node-blocking::on_peer_disconnect`:
    ///
    /// 1. `MonitorTarget::Pid` whose target pid lives on `peer`: our local
    ///    watcher was monitoring a remote pid. Fire `DOWN noconnection` with the
    ///    pid as the object.
    /// 2. Named-remote (`MonitorTarget::Name` with `named_target_node == peer`):
    ///    our local watcher was monitoring `{Name, peer}` via `monitor_named`.
    ///    Fire `DOWN noconnection` with the `{Name, peer}` 2-tuple object
    ///    (`erlang:monitor(process, {Name, Node})` semantics; OTP delivers
    ///    `am_noconnection`, `dist.c` `monitor_connection_down`).
    /// 3. Inbound named (`MonitorTarget::Name`, `from.node == peer`): the peer's
    ///    pid was watching one of our local names. Clean up silently on
    ///    disconnect -- the peer is gone, no DOWN is owed (matches OTP's
    ///    target-side `erts_proc_sig_send_demonitor`, `dist.c:318`).
    fn on_peer_disconnect(&mut self, peer: &NodeName) {
        let noconnection =
            Term::Atom(Atom::from_utf8(b"noconnection").expect("noconnection is valid UTF-8"));

        let all_refs: Vec<Ref> = self.monitor_registry.keys().cloned().collect();
        for ref_ in all_refs {
            let Some(entry) = self.monitor_registry.get(&ref_) else {
                continue;
            };
            match &entry.target {
                // Case 1: outbound pid monitor whose target lives on `peer`.
                MonitorTarget::Pid(p) => {
                    if NodeName::parse(p.node().as_str()).is_ok_and(|node| node == *peer) {
                        let from = entry.from.clone();
                        self.named_target_node.remove(&ref_);
                        if let Some(entry) = self.monitor_registry.remove(&ref_)
                            && self.is_local_pid(&from)
                        {
                            self.fire_local_monitor_down(
                                &from,
                                ref_,
                                entry.target,
                                None,
                                noconnection.clone(),
                            );
                        }
                    }
                }
                MonitorTarget::Name(_) => {
                    // Case 2: outbound named-remote monitor whose recorded
                    // target node is the disconnected peer.
                    if self.named_target_node.get(&ref_) == Some(peer) {
                        let from = entry.from.clone();
                        self.named_target_node.remove(&ref_);
                        if let Some(entry) = self.monitor_registry.remove(&ref_)
                            && self.is_local_pid(&from)
                        {
                            self.fire_local_monitor_down(
                                &from,
                                ref_,
                                entry.target,
                                Some(peer),
                                noconnection.clone(),
                            );
                        }
                    } else if NodeName::parse(entry.from.node().as_str())
                        .is_ok_and(|node| node == *peer)
                    {
                        // Case 3: inbound named monitor; clean up silently.
                        self.named_target_node.remove(&ref_);
                        self.monitor_registry.remove(&ref_);
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    pub(crate) fn send_to_peer_tx(
        &mut self,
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
            // No peer sender. On a Mode-A node with outbound capture enabled,
            // queue the send for the consumer's own transport instead of
            // dropping it; otherwise it stays peer-not-connected as before.
            if self.capture_outbound(peer, &msg) {
                Ok(())
            } else {
                Err(NodeError::PeerNotConnected { node: peer.clone() })
            }
        }
    }

    pub(crate) fn dispatch_spawn_request(&mut self, peer: &NodeName, msg: DistMessage) {
        let DistMessage::SpawnRequest {
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
            arg_list,
            options,
            trace_token,
        } = msg
        else {
            return;
        };
        let opts = decode_spawn_opts(group_leader, options);
        let request = SpawnRequest {
            from: from.clone(),
            ref_: request_id.clone(),
            mfa: SpawnMfa {
                module: module.clone(),
                function: function.clone(),
                arity,
            },
            args: arg_list,
            opts: SpawnOpts {
                link: opts.link,
                monitor: opts.monitor,
                group_leader: opts.group_leader.clone(),
                priority: opts.priority.clone(),
                max_heap_size: opts.max_heap_size,
                other: opts.other.clone(),
            },
            trace_token,
        };

        let response = if let Some(handler) = self.spawn_handler.as_ref().map(Arc::clone) {
            let fallback = SpawnDecision::Reply(SpawnResponse::default_refused());
            let decision =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.handle(request)))
                    .unwrap_or(fallback);
            match decision {
                SpawnDecision::Reply(response) => response,
                SpawnDecision::Defer(handle) => {
                    let fingerprint = format!("{peer}:{request_id}");
                    self.pending_events
                        .push_back(NodeEvent::SpawnRequestDeferred {
                            from,
                            ref_: request_id,
                            fingerprint,
                        });
                    let _ = handle;
                    return;
                }
            }
        } else {
            self.pending_events.push_back(NodeEvent::SpawnRequest {
                from: from.clone(),
                ref_: request_id.clone(),
                mfa: SpawnMfa {
                    module,
                    function,
                    arity,
                },
                opts: SpawnOpts {
                    link: opts.link,
                    monitor: opts.monitor,
                    group_leader: opts.group_leader.clone(),
                    priority: opts.priority.clone(),
                    max_heap_size: opts.max_heap_size,
                    other: opts.other.clone(),
                },
            });
            SpawnResponse::default_refused()
        };

        let handle =
            SpawnRequestHandle::new(peer.clone(), request_id, from, opts.link, opts.monitor);
        self.send_spawn_reply(&handle, response);
    }

    pub(crate) fn send_spawn_reply(
        &mut self,
        handle: &SpawnRequestHandle,
        response: SpawnResponse,
    ) {
        let (result, flags) = match &response {
            SpawnResponse::Accepted { pid } => {
                if handle.monitor {
                    self.monitor_registry.insert(
                        handle.request_id.clone(),
                        MonitorEntry {
                            from: handle.to.clone(),
                            target: MonitorTarget::Pid(pid.clone()),
                        },
                    );
                }
                (
                    SpawnResult::Spawned(pid.clone()),
                    SpawnReplyFlags::from_raw(
                        (handle.link as u64) | ((handle.monitor as u64) << 1),
                    ),
                )
            }
            SpawnResponse::Refused { reason } => (
                SpawnResult::Error(reason.clone()),
                SpawnReplyFlags::from_raw(0),
            ),
        };
        let msg = DistMessage::SpawnReply {
            request_id: handle.request_id.clone(),
            to: handle.to.clone(),
            flags,
            result,
            trace_token: None,
        };
        let _ = self.send_to_peer_tx(&handle.peer, msg);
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

    /// Unsubscribe a pid's mailbox slot.
    ///
    /// Currently unwired: no teardown path owns a set of pids to reclaim.
    /// `NodePeerHandle` tracks only a peer name and an mpsc sender, not the
    /// pids a future Mode B/C hosted client would want torn down with the
    /// connection. Wiring this into handle `Drop` / `deregister_peer` is
    /// blocked on that hosted-client design (see `docs/crates/erly-node-tokio.md`
    /// Deferred: "Mailbox-slot cleanup on peer/handle teardown"). The primitive
    /// stays so that becomes a wiring step, not a new method.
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

    /// Establish a monitor from `from` (a local pid) to the registered name
    /// `name` on the peer node `target_node`.
    ///
    /// This is the outbound `erlang:monitor(process, {Name, Node})` form.
    /// `MonitorTarget::Name` carries no node field, so the target node is
    /// recorded separately in `named_target_node`; `on_peer_disconnect`
    /// consults it to fire `{'DOWN', Ref, process, {Name, Node}, noconnection}`
    /// to `from` when `target_node` disconnects.
    ///
    /// The wire-send of `DistMessage::MonitorP` to the peer is deferred at v0.1
    /// (Mode A), consistent with [`NodeCore::monitor`]: the monitor is recorded
    /// locally and the `noconnection` DOWN fires on nodedown. If `target_node`
    /// is not currently connected, the entry is still recorded; a DOWN fires if
    /// that peer later connects and disconnects.
    pub(crate) fn monitor_named(
        &mut self,
        from: Pid,
        name: Atom,
        target_node: NodeName,
    ) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        self.named_target_node
            .insert(ref_.clone(), target_node.clone());
        self.monitor_registry.insert(
            ref_.clone(),
            MonitorEntry {
                from,
                target: MonitorTarget::Name(name),
            },
        );
        Ok(ref_)
    }

    /// Remove a monitor by reference.
    ///
    /// If the target was a remote pid, no wire DemonitorP is sent at v0.1
    /// (Mode A). Removing a local monitor suppresses the pending `MonitorDown`
    /// that would fire if the process exits later. Also clears any
    /// `named_target_node` side-map entry recorded by `monitor_named`.
    pub(crate) fn demonitor(&mut self, _from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.named_target_node.remove(&ref_);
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
            let from = self.process_registry.peek_or_synthetic_pid(&self.name);
            if traps {
                self.mailbox_manager.enqueue(
                    &to,
                    crate::mailbox::MailboxEvent::Exit {
                        from,
                        reason: reason.clone(),
                    },
                );
            } else {
                self.mailbox_manager.enqueue(
                    &to,
                    crate::mailbox::MailboxEvent::Killed {
                        from,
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

    /// Deliver an inbound exit signal (from a peer) to a local pid.
    ///
    /// Unlike [`NodeCore::exit`], which synthesises the local node pid as the
    /// sender, this carries the wire `from` -- the remote process that sent
    /// the exit. Used by the inbound `AltactSigSend`/`Exit2` routing path.
    ///
    /// Mirrors OTP's signal-queue exit handling
    /// (`erl_proc_sig_queue.c:4738-4769`):
    ///
    /// - A trapping process receives `{'EXIT', From, Reason}` as a message
    ///   (delivered here as [`MailboxEvent::Exit`]), for any reason.
    /// - `kill` bypasses `trap_exit` unconditionally and terminates the
    ///   process; the reason is rewritten to `killed` before propagation.
    /// - `normal` sent to a non-trapping process is ignored (no
    ///   `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag on a plain exit signal).
    /// - Any other reason terminates a non-trapping process, delivered as
    ///   [`MailboxEvent::Killed`].
    ///
    /// Silently drops if `to` is not a subscribed local pid (OTP delivers a
    /// signal to a non-existent process as a no-op).
    pub(crate) fn deliver_inbound_exit(&mut self, to: &Pid, from: Pid, reason: Term) {
        if !self.is_local_pid(to) || !self.mailbox_manager.contains(to) {
            return;
        }

        let is_kill = matches!(&reason, Term::Atom(a) if a.as_str() == "kill");
        let is_normal = matches!(&reason, Term::Atom(a) if a.as_str() == "normal");
        let traps = self.mailbox_manager.trap_exit_for(to);

        // `kill` bypasses trap_exit (erl_proc_sig_queue.c:4740).
        if traps && !is_kill {
            self.mailbox_manager.enqueue(
                to,
                crate::mailbox::MailboxEvent::Exit {
                    from,
                    reason: reason.clone(),
                },
            );
            return;
        }

        // Non-trapping (or kill): `normal` is ignored (no NORMAL_KILLS flag on
        // a plain exit signal, erl_proc_sig_queue.c:4758-4762).
        if is_normal {
            return;
        }

        // Translate `kill` -> `killed` before propagating
        // (erl_proc_sig_queue.c:4767-4768).
        let kill_reason = if is_kill {
            Term::Atom(Atom::from_utf8(b"killed").expect("static atom"))
        } else {
            reason
        };
        self.mailbox_manager.enqueue(
            to,
            crate::mailbox::MailboxEvent::Killed {
                from,
                reason: kill_reason.clone(),
            },
        );
        // Fire MonitorDown to all watchers of the terminated pid.
        self.fire_monitor_down_for_pid(to, kill_reason);
    }

    /// Fire monitor-down signals to all pids that were watching `exited_pid`.
    fn fire_monitor_down_for_pid(&mut self, exited_pid: &Pid, reason: Term) {
        let firing: Vec<Ref> = self
            .monitor_registry
            .iter()
            .filter(|(_, entry)| matches!(&entry.target, MonitorTarget::Pid(p) if p == exited_pid))
            .map(|(r, _)| r.clone())
            .collect();

        for ref_ in firing {
            if let Some(entry) = self.monitor_registry.remove(&ref_) {
                if self.is_local_pid(&entry.from) {
                    self.fire_local_monitor_down(
                        &entry.from,
                        ref_,
                        entry.target,
                        None,
                        reason.clone(),
                    );
                } else if let Ok(peer) = NodeName::parse(entry.from.node().as_str()) {
                    self.send_remote_monitor_down(
                        &peer,
                        MonitorTarget::Pid(exited_pid.clone()),
                        entry.from,
                        ref_,
                        reason.clone(),
                    );
                }
            }
        }
    }

    fn fire_local_monitor_down(
        &mut self,
        from: &Pid,
        ref_: Ref,
        target: MonitorTarget,
        target_node: Option<&NodeName>,
        reason: Term,
    ) {
        // For a named monitor the DOWN object is `{Name, Node}`. `target_node`
        // is `Some(peer)` for an outbound named-remote monitor (recorded by
        // `monitor_named`); otherwise the name lives on this node, so the
        // object uses the local node sysname.
        let node = target_node.unwrap_or(&self.name);
        let target_term = monitor_target_to_term(&target, node);
        self.mailbox_manager.enqueue(
            from,
            crate::mailbox::MailboxEvent::MonitorDown {
                ref_,
                target: target_term,
                reason,
            },
        );
    }

    fn send_remote_monitor_down(
        &self,
        peer: &NodeName,
        from: MonitorTarget,
        to: Pid,
        ref_: Ref,
        reason: Term,
    ) {
        let Some(entry) = self.peer_senders.get(peer) else {
            return;
        };
        let msg = if entry.dflags.contains(DFlag::ExitPayload) {
            DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            }
        } else {
            DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            }
        };
        let _ = entry.tx.send(msg);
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

/// Build the `Object` field of a `'DOWN'` 5-tuple for `target`.
///
/// For a pid monitor the object is the pid itself. For a registered-name
/// monitor OTP builds a `{Name, Node}` 2-tuple, never a bare atom
/// (`erl_proc_sig_queue.c` `TUPLE2(name, node)`; `erlang.erl` builds the same
/// shape for the local DOWN). `node` is the node atom that fills the second
/// element: the recorded peer (from `monitor_named`) for an outbound
/// named-remote monitor, the local node for a local-name monitor. Mirrors
/// `erly-node-blocking::node::monitor_target_to_term`, except tokio always
/// supplies a node (it never emits the bare-atom legacy form).
fn monitor_target_to_term(target: &MonitorTarget, node: &NodeName) -> Term {
    match target {
        MonitorTarget::Pid(pid) => Term::Pid(pid.clone()),
        MonitorTarget::Name(name) => Term::Tuple(vec![
            Term::Atom(name.clone()),
            Term::Atom(
                Atom::from_utf8(node.as_str().as_bytes()).expect("node name is always valid UTF-8"),
            ),
        ]),
    }
}

fn decode_spawn_opts(group_leader: Pid, options: Vec<SpawnOption>) -> SpawnOpts {
    let mut link = false;
    let mut monitor = false;
    let mut gl = None;
    let mut priority = None;
    let mut max_heap_size = None;
    let mut other = Vec::new();

    for option in options {
        match option {
            SpawnOption::Link => link = true,
            SpawnOption::Monitor => monitor = true,
            SpawnOption::GroupLeader(pid) => gl = Some(pid),
            SpawnOption::Priority(atom) => priority = Some(atom),
            SpawnOption::MaxHeapSize(size) => max_heap_size = Some(size),
            SpawnOption::Other(term) => other.push(term),
            _ => {}
        }
    }

    if gl.is_none() {
        gl = Some(group_leader);
    }

    SpawnOpts {
        link,
        monitor,
        group_leader: gl,
        priority,
        max_heap_size,
        other,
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
            None,
        )
    }

    fn sender(
        token: u64,
        direction: PeerDirection,
    ) -> (
        PeerSender,
        tokio::sync::mpsc::UnboundedReceiver<DistMessage>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            PeerSender {
                token,
                tx,
                task_abort: None,
                dflags: DFlags::default(),
                creation: 1,
                direction,
            },
            rx,
        )
    }

    #[test]
    fn outbound_register_reuses_existing_peer_slot() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (first, _rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), first),
            RegisterPeer::Inserted
        ));

        let (second, _rx) = sender(2, PeerDirection::Outbound);
        let existing = match core.register_peer(peer.clone(), second) {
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
        let (first, _rx) = sender(1, PeerDirection::Outbound);
        assert!(matches!(
            core.register_peer(peer.clone(), first),
            RegisterPeer::Inserted
        ));
        let (second, _rx) = sender(2, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), second),
            RegisterPeer::Inserted
        ));

        assert!(!core.is_peer_current(&peer, 1));
        assert!(core.is_peer_current(&peer, 2));
        assert_eq!(core.peer_count(), 1);
        assert_eq!(core.peer_senders[&peer].direction, PeerDirection::Inbound);
    }

    #[test]
    fn spawn_reply_carries_link_and_monitor_flags() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let request_id = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid ref");
        let to = Pid::new(peer_atom, 1, 0, 1);
        let local_atom = Atom::from_utf8(b"local@127.0.0.1").expect("valid atom");
        let pid = Pid::new(local_atom, 1, 0, 1);
        let handle = SpawnRequestHandle::new(peer, request_id.clone(), to.clone(), true, true);

        core.send_spawn_reply(&handle, SpawnResponse::Accepted { pid: pid.clone() });

        match rx.try_recv().expect("spawn reply queued") {
            DistMessage::SpawnReply {
                request_id: got_ref,
                to: got_to,
                flags,
                result,
                ..
            } => {
                assert_eq!(got_ref, request_id);
                assert_eq!(got_to, to);
                assert!(flags.link_setup);
                assert!(flags.monitor_setup);
                assert!(matches!(result, SpawnResult::Spawned(got_pid) if got_pid == pid));
            }
            other => panic!("expected SpawnReply, got {other:?}"),
        }
    }

    #[test]
    fn spawn_opts_preserve_large_max_heap_size() {
        let group_leader = Pid::new(
            Atom::from_utf8(b"local@127.0.0.1").expect("valid atom"),
            1,
            0,
            1,
        );
        let large = i32::MAX as u64 + 1;
        let opts = decode_spawn_opts(group_leader, vec![SpawnOption::MaxHeapSize(large)]);

        assert_eq!(opts.max_heap_size, Some(large));
        assert!(opts.other.is_empty());
    }

    #[test]
    fn accepted_spawn_monitor_fires_remote_down_on_exit() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (mut sender, mut rx) = sender(1, PeerDirection::Inbound);
        sender.dflags = DFlags::default().clear(DFlag::ExitPayload);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let request_id = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid ref");
        let to = Pid::new(peer_atom, 1, 0, 1);
        let local_atom = Atom::from_utf8(b"local@127.0.0.1").expect("valid atom");
        let pid = Pid::new(local_atom, 1, 0, 1);
        let handle = SpawnRequestHandle::new(peer, request_id.clone(), to.clone(), false, true);

        core.send_spawn_reply(&handle, SpawnResponse::Accepted { pid: pid.clone() });
        let _ = rx.try_recv().expect("spawn reply queued");

        let reason = Term::Atom(Atom::from_utf8(b"done").expect("valid atom"));
        core.exit(pid.clone(), reason.clone())
            .expect("exit local pid");

        match rx.try_recv().expect("monitor down queued") {
            DistMessage::MonitorPExit {
                from,
                to: got_to,
                ref_: got_ref,
                reason: got_reason,
            } => {
                assert!(matches!(from, MonitorTarget::Pid(got_pid) if got_pid == pid));
                assert_eq!(got_to, to);
                assert_eq!(got_ref, request_id);
                assert_eq!(got_reason, reason);
            }
            other => panic!("expected MonitorPExit, got {other:?}"),
        }
    }

    #[test]
    fn monitor_target_to_term_named_uses_supplied_node() {
        // The DOWN Object for a named monitor is `{Name, Node}`. The node atom
        // is whatever the caller supplies -- the recorded peer for a remote
        // monitor, the local node for a local-name monitor -- never collapsed
        // to one or the other inside the helper.
        let name = Atom::from_utf8(b"some_service").expect("valid atom");
        let local = node_name("local@127.0.0.1");
        let peer = node_name("peer@127.0.0.1");

        let local_term = monitor_target_to_term(&MonitorTarget::Name(name.clone()), &local);
        assert_eq!(
            local_term,
            Term::Tuple(vec![
                Term::Atom(name.clone()),
                Term::Atom(Atom::from_utf8(b"local@127.0.0.1").expect("valid atom")),
            ]),
            "local-name DOWN object must use the local node"
        );

        let remote_term = monitor_target_to_term(&MonitorTarget::Name(name.clone()), &peer);
        assert_eq!(
            remote_term,
            Term::Tuple(vec![
                Term::Atom(name),
                Term::Atom(Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom")),
            ]),
            "remote-name DOWN object must use the recorded peer node"
        );
    }

    #[test]
    fn named_remote_monitor_fires_name_node_tuple_on_disconnect() {
        // A local watcher monitors a registered name on `peer` via
        // `monitor_named`. When `peer` disconnects, the DOWN Object must be the
        // `{Name, peer}` 2-tuple (the recorded target node), with reason
        // `noconnection` -- exercising on_peer_disconnect case 2 and
        // fire_local_monitor_down's `Some(peer)` branch.
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let name = Atom::from_utf8(b"some_service").expect("valid atom");
        let mref = core
            .monitor_named(watcher, name.clone(), peer.clone())
            .expect("monitor_named");

        core.on_peer_disconnect(&peer);

        match mailbox.try_recv().expect("try_recv") {
            Some(MailboxEvent::MonitorDown {
                ref_,
                target,
                reason,
            }) => {
                assert_eq!(ref_, mref);
                assert_eq!(
                    target,
                    Term::Tuple(vec![
                        Term::Atom(name),
                        Term::Atom(Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom")),
                    ]),
                    "named-remote DOWN object must be {{Name, peer}}, not {{Name, local}}"
                );
                assert!(
                    matches!(&reason, Term::Atom(a) if a.as_str() == "noconnection"),
                    "reason must be noconnection; got {reason:?}"
                );
            }
            other => panic!("expected MonitorDown, got {other:?}"),
        }
    }

    #[test]
    fn local_name_monitor_not_fired_by_unrelated_peer_disconnect() {
        // A local-name monitor (recorded via `monitor` with a bare
        // `MonitorTarget::Name`, no recorded target node) must NOT be fired or
        // stamped with the peer node when an unrelated peer disconnects: it is
        // not an outbound named-remote monitor (case 2) and its `from` is local
        // (not the peer, so not inbound case 3). It stays in the registry.
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let name = Atom::from_utf8(b"local_service").expect("valid atom");
        core.monitor(watcher, MonitorTarget::Name(name))
            .expect("monitor local name");

        core.on_peer_disconnect(&peer);

        assert!(
            mailbox.try_recv().expect("try_recv").is_none(),
            "a local-name monitor must not fire on an unrelated peer disconnect"
        );
        assert_eq!(
            core.monitor_registry.len(),
            1,
            "the local-name monitor must remain registered after the disconnect"
        );
    }
}
