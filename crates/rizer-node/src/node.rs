use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rizer_erldist::{DFlag, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole};
use rizer_erldist::{MonitorTarget, SpawnReplyFlags, SpawnResult};
use rizer_erldist_blocking::{
    AcceptOptions, ConnectOptions, DistBlockingError, DistListener, DistListenerNoEpmd, bind,
    bind_without_epmd, connect, connect_at,
};
use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::config::{NodeConfig, NodeMode};
use crate::error::NodeError;
use crate::events::{NodeDownReason, NodeEvent, PeerDirection};
use crate::gen_call::{GenCallEnvelope, GenCallTag, alias_atom};
use crate::identity::ProcessRegistry;
use crate::links::{LinkRegistry, MonitorRegistry};
use crate::mailbox::{
    EnqueueOutcome, Mailbox, MailboxEvent, MailboxManager, MailboxOptions, MailboxOverflowPolicy,
};
use crate::names::NamedProcessRegistry;
use crate::peers::{PeerEntry, PeerRegistry};
use crate::send_target::{LinkTarget, SendTarget};
use crate::spawn::{DeferredReply, NodeReplyHandle, SpawnResponse};

/// Listener abstraction holding either a real-EPMD or no-EPMD listener.
///
/// The no-EPMD variant exists solely for unit tests that cannot assume a
/// running EPMD daemon. Production code always uses the `Epmd` arm.
enum NodeListener {
    Epmd(DistListener),
    #[doc(hidden)]
    NoEpmd(DistListenerNoEpmd),
}

impl NodeListener {
    fn local_addr(&self) -> SocketAddr {
        match self {
            Self::Epmd(l) => l.local_addr(),
            Self::NoEpmd(l) => l.local_addr(),
        }
    }

    fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_erldist_blocking::DistConnection, DistBlockingError> {
        match self {
            Self::Epmd(l) => l.accept_with_timeout(timeout),
            Self::NoEpmd(l) => l.accept_with_timeout(timeout),
        }
    }
}

/// A Rust-side BEAM distribution node.
///
/// Owns the TCP listener, EPMD registration (via the held listener), the
/// process registry, named-process registry, the peer registry, the mailbox
/// manager, and the link and monitor registries. Drive the node's lifecycle
/// via [`Node::poll`].
///
/// See `docs/crates/rizer-node.md` for full scope and design notes.
pub struct Node {
    name: NodeName,
    creation: u32,
    dflags: DFlags,
    cookie: String,
    listener: NodeListener,
    peer_registry: PeerRegistry,
    process_registry: ProcessRegistry,
    named_processes: NamedProcessRegistry,
    pending_events: VecDeque<NodeEvent>,
    mailbox_manager: MailboxManager,
    mailbox_overflow_default: MailboxOverflowPolicy,
    link_registry: LinkRegistry,
    monitor_registry: MonitorRegistry,
    reply_handle: NodeReplyHandle,
}

impl Node {
    /// Start a listening dist node from `config`.
    ///
    /// Validates the config, binds the TCP listener, registers with EPMD, and
    /// returns a ready `Node`. The EPMD registration is kept alive by the
    /// internal listener; dropping the `Node` (via [`Node::shutdown`])
    /// deregisters it.
    pub fn start(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        let listener = bind(
            config.bind,
            identity,
            config.cookie.clone(),
            AcceptOptions::default(),
        )
        .map_err(map_bind_error)?;
        Self::from_parts(
            config.name,
            config.creation,
            mode_dflags(config.mode),
            config.cookie,
            NodeListener::Epmd(listener),
            config.mailbox_overflow_default,
        )
    }

    /// Test helper: bind the TCP listener without EPMD registration.
    ///
    /// Use this in unit tests that need an acceptor without a running EPMD
    /// daemon. Production code always uses [`Node::start`].
    #[doc(hidden)]
    pub fn start_no_epmd(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        let listener = bind_without_epmd(
            config.bind,
            identity,
            config.cookie.clone(),
            AcceptOptions::default(),
        )
        .map_err(map_bind_error)?;
        Self::from_parts(
            config.name,
            config.creation,
            mode_dflags(config.mode),
            config.cookie,
            NodeListener::NoEpmd(listener),
            config.mailbox_overflow_default,
        )
    }

    fn from_parts(
        name: NodeName,
        creation: u32,
        dflags: DFlags,
        cookie: String,
        listener: NodeListener,
        mailbox_overflow_default: MailboxOverflowPolicy,
    ) -> Result<Self, NodeError> {
        let node_atom = Atom::from_utf8(name.as_str().as_bytes())
            .expect("NodeName::parse already validated UTF-8");
        let process_registry = ProcessRegistry::new(node_atom, creation);
        Ok(Self {
            name,
            creation,
            dflags,
            cookie,
            listener,
            peer_registry: PeerRegistry::new(),
            process_registry,
            named_processes: NamedProcessRegistry::new(),
            pending_events: VecDeque::new(),
            mailbox_manager: MailboxManager::new(),
            mailbox_overflow_default,
            link_registry: LinkRegistry::new(),
            monitor_registry: MonitorRegistry::new(),
            reply_handle: NodeReplyHandle::new(),
        })
    }

    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter for this node instance.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The bound TCP address, including the OS-assigned port when port 0 was
    /// requested.
    pub fn listen_addr(&self) -> SocketAddr {
        self.listener.local_addr()
    }

    /// Allocate a fresh local pid from this node's process registry.
    pub fn local_pid(&mut self) -> Pid {
        self.process_registry.allocate_pid()
    }

    /// Allocate a fresh local reference from this node's process registry.
    pub fn local_ref(&mut self) -> Ref {
        self.process_registry.allocate_ref()
    }

    /// Register a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.named_processes.register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameNotRegistered` if the name is absent.
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.named_processes.unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.named_processes.whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.named_processes.registered_names()
    }

    /// All currently-connected peer names, sorted alphabetically.
    pub fn peers(&self) -> Vec<NodeName> {
        self.peer_registry.names_sorted()
    }

    /// Number of currently-connected peers.
    pub fn peer_count(&self) -> usize {
        self.peer_registry.len()
    }

    // -----------------------------------------------------------------------
    // Mailbox subscribe
    // -----------------------------------------------------------------------

    /// Subscribe to messages for `pid`, using the node's default overflow policy.
    ///
    /// Returns `None` if `pid` was not allocated by this node (foreign pid).
    pub fn subscribe(&mut self, pid: Pid) -> Option<Mailbox> {
        if !self.is_local_pid(&pid) {
            return None;
        }
        let policy = self.mailbox_overflow_default_clone();
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Some(handle)
    }

    /// Subscribe to messages for `pid` with a specific overflow `policy`.
    ///
    /// Returns `None` if `pid` was not allocated by this node (foreign pid).
    pub fn subscribe_with_policy(
        &mut self,
        pid: Pid,
        policy: MailboxOverflowPolicy,
    ) -> Option<Mailbox> {
        if !self.is_local_pid(&pid) {
            return None;
        }
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Some(handle)
    }

    /// Subscribe to messages for `pid` with fully-specified `options`.
    ///
    /// Returns `None` if `pid` was not allocated by this node (foreign pid).
    pub fn subscribe_with_options(&mut self, pid: Pid, options: MailboxOptions) -> Option<Mailbox> {
        if !self.is_local_pid(&pid) {
            return None;
        }
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Some(handle)
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Send `message` to `target`.
    ///
    /// Fire-and-forget semantics matching OTP's `!`: disconnected peers and
    /// dead local pids silently drop the message and return `Ok(())`. The one
    /// exception is `SendTarget::LocalName` when the name is not registered,
    /// which returns `Err(NodeError::NameNotRegistered)`.
    pub fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        match target {
            SendTarget::LocalPid(pid) => {
                // Push to mailbox if subscribed; silently drop if not.
                let _ = self
                    .mailbox_manager
                    .enqueue(&pid, MailboxEvent::Message(message), None);
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let pid = self
                    .named_processes
                    .whereis(&name)
                    .ok_or(NodeError::NameNotRegistered { name })?;
                let _ = self
                    .mailbox_manager
                    .enqueue(&pid, MailboxEvent::Message(message), None);
                Ok(())
            }
            SendTarget::RemotePid(pid) => {
                if let Some(peer_node) = pid.node_as_node_name()
                    && let Some(entry) = self.peer_registry.get_mut(&peer_node)
                {
                    let msg = DistMessage::Send {
                        to: pid,
                        message,
                        trace_token: None,
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer or no node name: silently drop per Send semantics.
                Ok(())
            }
            SendTarget::RemoteName { node, name } => {
                if let Some(entry) = self.peer_registry.get_mut(&node) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid(&self.name);
                    let msg = DistMessage::RegSend {
                        from: self_pid,
                        to_name: name,
                        message,
                        trace_token: None,
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer: silently drop.
                Ok(())
            }
            SendTarget::AliasRef {
                peer_node,
                alias_ref,
            } => {
                if let Some(entry) = self.peer_registry.get_mut(&peer_node) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid(&self.name);
                    let msg = DistMessage::AliasSend {
                        from: self_pid,
                        alias: alias_ref,
                        message,
                        trace_token: None,
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer: silently drop.
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // gen:call reply
    // -----------------------------------------------------------------------

    /// Reply to a decoded `'$gen_call'` envelope.
    ///
    /// Routes via `AliasSend` for the OTP 24+ alias path or `Send` with the
    /// bare monitor ref wrapped in a 2-tuple for the legacy path.
    pub fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        let from_node = match envelope.from_pid.node_as_node_name() {
            Some(n) => n,
            None => return Ok(()), // synthetic pid with no node: drop silently
        };

        match &envelope.tag {
            GenCallTag::Mref(mref) => {
                // Legacy path: Send { to: from_pid, message: {mref, reply} }
                let reply_msg = Term::Tuple(vec![Term::Reference(mref.clone()), reply]);
                if let Some(entry) = self.peer_registry.get_mut(&from_node) {
                    let msg = DistMessage::Send {
                        to: envelope.from_pid.clone(),
                        message: reply_msg,
                        trace_token: None,
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed {
                            reason: e.to_string(),
                        })?;
                }
                Ok(())
            }
            GenCallTag::Alias(alias_ref) => {
                // Alias path: AliasSend { alias: alias_ref, message: {[alias|alias_ref], reply} }
                let alias_term = Term::List {
                    elements: vec![Term::Atom(alias_atom())],
                    tail: Box::new(Term::Reference(alias_ref.clone())),
                };
                let reply_msg = Term::Tuple(vec![alias_term, reply]);
                if let Some(entry) = self.peer_registry.get_mut(&from_node) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid(&self.name);
                    let msg = DistMessage::AliasSend {
                        from: self_pid,
                        alias: alias_ref.clone(),
                        message: reply_msg,
                        trace_token: None,
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed {
                            reason: e.to_string(),
                        })?;
                }
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Reply handle
    // -----------------------------------------------------------------------

    /// Return a clonable `Send + Sync` reply handle for enqueuing deferred
    /// SPAWN_REQUEST replies from worker threads without holding `&mut Node`.
    pub fn reply_handle(&self) -> NodeReplyHandle {
        self.reply_handle.clone()
    }

    // -----------------------------------------------------------------------
    // Links
    // -----------------------------------------------------------------------

    /// Establish a link from `from` to `to`.
    ///
    /// For local-to-remote links, sends `DistMessage::Link` to the peer and
    /// records in the link registry. For local-to-local links, records only.
    pub fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        match to {
            LinkTarget::LocalPid(to_pid) => {
                self.link_registry.add(from, to_pid);
                Ok(())
            }
            LinkTarget::RemotePid(to_pid) => {
                let node = to_pid
                    .node_as_node_name()
                    .ok_or_else(|| NodeError::PidNotLocal {
                        pid: to_pid.clone(),
                    })?;
                if let Some(entry) = self.peer_registry.get_mut(&node) {
                    let msg = DistMessage::Link {
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed {
                            reason: e.to_string(),
                        })?;
                }
                // Record symmetrically even if peer is absent so we track intent.
                self.link_registry.add(from, to_pid);
                Ok(())
            }
        }
    }

    /// Remove a link from `from` to `to`.
    ///
    /// For remote targets, sends `DistMessage::UnlinkId` to the peer and
    /// removes from the registry immediately (v0.1: no ack wait).
    pub fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        match to {
            LinkTarget::LocalPid(to_pid) => {
                self.link_registry.remove(&from, &to_pid);
                Ok(())
            }
            LinkTarget::RemotePid(to_pid) => {
                let node = to_pid
                    .node_as_node_name()
                    .ok_or_else(|| NodeError::PidNotLocal {
                        pid: to_pid.clone(),
                    })?;
                let id = self.process_registry.next_unlink_id();
                if let Some(entry) = self.peer_registry.get_mut(&node) {
                    let msg = DistMessage::UnlinkId {
                        id,
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    let _ = entry.connection.send(msg);
                }
                self.link_registry.remove(&from, &to_pid);
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Monitors
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a fresh local reference, sends `DistMessage::MonitorP` if the
    /// target is on a peer, records in the monitor registry, and returns the
    /// reference.
    pub fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        match &target {
            MonitorTarget::Pid(to_pid) => {
                if let Some(node) = to_pid.node_as_node_name()
                    && let Some(entry) = self.peer_registry.get_mut(&node)
                {
                    let msg = DistMessage::MonitorP {
                        from: from.clone(),
                        to: target.clone(),
                        ref_: ref_.clone(),
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed {
                            reason: e.to_string(),
                        })?;
                }
                // Local pids: record only, no dist message needed.
            }
            MonitorTarget::Name(_) => {
                // Named targets are always local; no dist message.
            }
        }
        self.monitor_registry.add(ref_.clone(), from, target);
        Ok(ref_)
    }

    /// Remove a monitor.
    ///
    /// Sends `DistMessage::DemonitorP` if the target was on a peer.
    pub fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        if let Some(entry) = self.monitor_registry.remove(&ref_)
            && let MonitorTarget::Pid(ref to_pid) = entry.target
            && let Some(node) = to_pid.node_as_node_name()
            && let Some(peer_entry) = self.peer_registry.get_mut(&node)
        {
            let msg = DistMessage::DemonitorP {
                from,
                to: entry.target,
                ref_,
            };
            let _ = peer_entry.connection.send(msg);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Exit signal
    // -----------------------------------------------------------------------

    /// Send an exit signal to `to`.
    ///
    /// For a local subscribed pid: if `trap_exit = true`, deliver as
    /// `MailboxEvent::Exit`; otherwise dead-letter the subscription and
    /// propagate EXIT to all linked peers.
    ///
    /// For a remote pid: sends `DistMessage::Exit2` (the trappable signal).
    pub fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        if self.is_local_pid(&to) {
            self.dispatch_exit_to_local(&to, None, reason);
        } else if let Some(node) = to.node_as_node_name()
            && let Some(entry) = self.peer_registry.get_mut(&node)
        {
            let synthetic_from = self.process_registry.peek_or_synthetic_pid(&self.name);
            let msg = DistMessage::Exit2 {
                from: synthetic_from,
                to,
                reason,
                trace_token: None,
            };
            entry
                .connection
                .send(msg)
                .map_err(|e| NodeError::DispatchFailed {
                    reason: e.to_string(),
                })?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Poll
    // -----------------------------------------------------------------------

    /// Drive the node for up to `timeout`.
    ///
    /// Drains pending TCP accepts, completing the dist handshake for each new
    /// inbound connection, drives each established peer's tick loop to detect
    /// disconnections, routes inbound messages to mailboxes, and drains
    /// deferred replies.
    pub fn poll(&mut self, timeout: Duration) -> Vec<NodeEvent> {
        let deadline = Instant::now() + timeout;

        // Drain deferred replies first.
        self.drain_deferred_replies();

        // Drain pending accepts within the overall budget.
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            let slice = remaining.min(Duration::from_millis(1));

            match self.listener.accept_with_timeout(slice) {
                Ok(conn) => {
                    let peer_info = conn.peer().clone();
                    let negotiated = conn.negotiated_flags();
                    let entry = PeerEntry {
                        direction: PeerDirection::Inbound,
                        creation: peer_info.creation,
                        dflags: negotiated,
                        connection: conn,
                    };
                    let node_name = peer_info.name.clone();
                    self.peer_registry.insert(node_name.clone(), entry);
                    self.pending_events.push_back(NodeEvent::PeerConnected {
                        node: node_name,
                        direction: PeerDirection::Inbound,
                    });
                }
                Err(DistBlockingError::Timeout { .. }) => {
                    break;
                }
                Err(DistBlockingError::TooManyPendingHandshakes { .. }) => {
                    break;
                }
                Err(e) => {
                    self.pending_events
                        .push_back(NodeEvent::InboundHandshakeFailed {
                            peer: None,
                            error: e.to_string(),
                        });
                }
            }
        }

        // Drive each peer's tick / message receive loop.
        let peer_names: Vec<NodeName> = self.peer_registry.names_sorted();
        for name in peer_names {
            // Skip reading if backpressure is engaged for this peer.
            if self.mailbox_manager.is_paused_for_peer(&name) {
                // Check if we can resume.
                if self.mailbox_manager.check_backpressure_release(&name) {
                    self.pending_events
                        .push_back(NodeEvent::MailboxBackpressureReleased { peer: name.clone() });
                } else {
                    continue;
                }
            }

            // Poll in a block so the mutable borrow of peer_registry ends
            // before we call route_dist_event (which borrows self mutably).
            enum PollResult {
                Events(Vec<DistEvent>),
                PeerNotResponding,
                Error(String),
                NoPeer,
            }
            let poll_result = if let Some(entry) = self.peer_registry.get_mut(&name) {
                match entry.connection.poll(Duration::ZERO) {
                    Ok(events) => PollResult::Events(events),
                    Err(DistBlockingError::PeerNotResponding) => PollResult::PeerNotResponding,
                    Err(e) => PollResult::Error(e.to_string()),
                }
            } else {
                PollResult::NoPeer
            };

            match poll_result {
                PollResult::Events(events) => {
                    for ev in events {
                        self.route_dist_event(&name, ev);
                    }
                }
                PollResult::PeerNotResponding => {
                    self.pending_events.push_back(NodeEvent::PeerDisconnected {
                        node: name.clone(),
                        reason: NodeDownReason::PeerNotResponding,
                    });
                    self.peer_registry.remove(&name);
                    self.on_peer_disconnect(&name);
                }
                PollResult::Error(reason_str) => {
                    self.pending_events.push_back(NodeEvent::PeerDisconnected {
                        node: name.clone(),
                        reason: NodeDownReason::Error(reason_str),
                    });
                    self.peer_registry.remove(&name);
                    self.on_peer_disconnect(&name);
                }
                PollResult::NoPeer => {}
            }
        }

        self.pending_events.drain(..).collect()
    }

    // -----------------------------------------------------------------------
    // Connect / disconnect
    // -----------------------------------------------------------------------

    /// Establish an outbound dist connection to `peer`.
    pub fn connect(
        &mut self,
        peer: &NodeName,
    ) -> Result<&mut rizer_erldist_blocking::DistConnection, NodeError> {
        if self.peer_registry.contains(peer) {
            return Ok(&mut self
                .peer_registry
                .get_mut(peer)
                .expect("just checked contains")
                .connection);
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        let conn =
            connect(&identity, peer, &self.cookie, &ConnectOptions::default()).map_err(|e| {
                NodeError::ConnectFailed {
                    node: peer.clone(),
                    reason: e.to_string(),
                }
            })?;

        let peer_info = conn.peer().clone();
        let negotiated = conn.negotiated_flags();
        let entry = PeerEntry {
            direction: PeerDirection::Outbound,
            creation: peer_info.creation,
            dflags: negotiated,
            connection: conn,
        };
        let node_name = peer.clone();
        self.peer_registry.insert(node_name.clone(), entry);
        self.pending_events.push_back(NodeEvent::PeerConnected {
            node: node_name.clone(),
            direction: PeerDirection::Outbound,
        });

        Ok(&mut self
            .peer_registry
            .get_mut(&node_name)
            .expect("just inserted")
            .connection)
    }

    /// Establish an outbound dist connection to `peer` at a known `addr`,
    /// bypassing EPMD.
    #[doc(hidden)]
    pub fn connect_at_addr(
        &mut self,
        peer: &NodeName,
        addr: SocketAddr,
    ) -> Result<&mut rizer_erldist_blocking::DistConnection, NodeError> {
        if self.peer_registry.contains(peer) {
            return Ok(&mut self
                .peer_registry
                .get_mut(peer)
                .expect("just checked contains")
                .connection);
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        let conn = connect_at(
            addr,
            &identity,
            peer,
            &self.cookie,
            &ConnectOptions::default(),
        )
        .map_err(|e| NodeError::ConnectFailed {
            node: peer.clone(),
            reason: e.to_string(),
        })?;

        let peer_info = conn.peer().clone();
        let negotiated = conn.negotiated_flags();
        let entry = PeerEntry {
            direction: PeerDirection::Outbound,
            creation: peer_info.creation,
            dflags: negotiated,
            connection: conn,
        };
        let node_name = peer.clone();
        self.peer_registry.insert(node_name.clone(), entry);
        self.pending_events.push_back(NodeEvent::PeerConnected {
            node: node_name.clone(),
            direction: PeerDirection::Outbound,
        });

        Ok(&mut self
            .peer_registry
            .get_mut(&node_name)
            .expect("just inserted")
            .connection)
    }

    /// Disconnect from `peer`.
    pub fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError> {
        match self.peer_registry.remove(peer) {
            Some(_entry) => {
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: peer.clone(),
                    reason: NodeDownReason::Closed,
                });
                Ok(())
            }
            None => Err(NodeError::PeerNotConnected { node: peer.clone() }),
        }
    }

    /// Close the listener and drop all peer connections.
    pub fn shutdown(self) -> Result<(), NodeError> {
        drop(self);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal: routing and dispatch helpers
    // -----------------------------------------------------------------------

    fn route_dist_event(&mut self, from_peer: &NodeName, event: DistEvent) {
        let DistEvent::Message(msg) = event else {
            return;
        };

        match *msg {
            DistMessage::Send { to, message, .. } => {
                self.enqueue_message_to_pid(&to, message, from_peer);
            }
            DistMessage::SendSender { to, message, .. } => {
                self.enqueue_message_to_pid(&to, message, from_peer);
            }
            DistMessage::RegSend {
                to_name, message, ..
            } => {
                if let Some(pid) = self.named_processes.whereis(&to_name) {
                    self.enqueue_message_to_pid(&pid, message, from_peer);
                }
            }
            DistMessage::Link { from, to } => {
                // Peer established a link to one of our local pids.
                self.link_registry.add(from, to);
            }
            DistMessage::UnlinkId { id, from, to } => {
                // Remove the link and send back the ack.
                self.link_registry.remove(&from, &to);
                if let Some(entry) = self.peer_registry.get_mut(from_peer) {
                    let ack = DistMessage::UnlinkIdAck {
                        id,
                        from: to,
                        to: from,
                    };
                    let _ = entry.connection.send(ack);
                }
            }
            DistMessage::UnlinkIdAck { from, to, .. } => {
                // Ack received; link already removed on our side when we sent UnlinkId.
                // Nothing more to do.
                let _ = (from, to);
            }
            DistMessage::MonitorP { from, to, ref_ } => {
                // Peer is monitoring one of our local pids.
                self.monitor_registry.add(ref_, from, to);
            }
            DistMessage::DemonitorP { from, to, ref_ } => {
                self.monitor_registry.remove(&ref_);
                let _ = (from, to);
            }
            DistMessage::Exit {
                from, to, reason, ..
            } => {
                // Link-broken path (non-trappable).
                self.dispatch_exit_to_local(&to, Some(from), reason);
            }
            DistMessage::Exit2 {
                from, to, reason, ..
            } => {
                // Trappable exit signal.
                self.dispatch_exit2_to_local(&to, from, reason);
            }
            DistMessage::PayloadExit {
                from, to, reason, ..
            } => {
                self.dispatch_exit_to_local(&to, Some(from), reason);
            }
            DistMessage::PayloadExit2 {
                from, to, reason, ..
            } => {
                self.dispatch_exit2_to_local(&to, from, reason);
            }
            DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            } => {
                // A process we were monitoring has exited.
                if self.mailbox_manager.is_subscribed(&to) {
                    let target_term = monitor_target_to_term(&from);
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target: target_term,
                        reason,
                    };
                    self.push_to_mailbox(&to, event, from_peer);
                }
                self.monitor_registry.remove(&ref_);
            }
            DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            } => {
                if self.mailbox_manager.is_subscribed(&to) {
                    let target_term = monitor_target_to_term(&from);
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target: target_term,
                        reason,
                    };
                    self.push_to_mailbox(&to, event, from_peer);
                }
                self.monitor_registry.remove(&ref_);
            }
            _ => {}
        }
    }

    fn enqueue_message_to_pid(&mut self, pid: &Pid, message: Term, from_peer: &NodeName) {
        self.push_to_mailbox(pid, MailboxEvent::Message(message), from_peer);
    }

    fn push_to_mailbox(&mut self, pid: &Pid, event: MailboxEvent, from_peer: &NodeName) {
        match self.mailbox_manager.enqueue(pid, event, Some(from_peer)) {
            Some(EnqueueOutcome::BackpressureEngaged) => {
                self.pending_events
                    .push_back(NodeEvent::MailboxBackpressureEngaged {
                        peer: from_peer.clone(),
                        high_water_mailbox: pid.clone(),
                    });
            }
            Some(EnqueueOutcome::Killed) => {
                // Retrieve the reason from the now-dead slot.
                if let Some(arc) = self.mailbox_manager.slot_arc(pid) {
                    let reason = {
                        let slot = arc.lock().expect("mailbox slot lock poisoned");
                        slot.killed_reason.clone()
                    };
                    if let Some(reason) = reason {
                        self.pending_events
                            .push_back(NodeEvent::SubscriptionKilled {
                                pid: pid.clone(),
                                reason: reason.clone(),
                            });
                        self.propagate_exit_from_kill(pid, reason);
                    }
                }
            }
            _ => {}
        }
    }

    /// Dispatch a non-trappable EXIT signal to a local pid (link-broken path).
    fn dispatch_exit_to_local(&mut self, to: &Pid, from: Option<Pid>, reason: Term) {
        if !self.mailbox_manager.is_subscribed(to) {
            return;
        }

        // Check trap_exit.
        let trap = if let Some(arc) = self.mailbox_manager.slot_arc(to) {
            let slot = arc.lock().expect("mailbox slot lock poisoned");
            slot.trap_exit
        } else {
            return;
        };

        if trap {
            // Deliver as a message.
            let from_pid = from.clone().unwrap_or_else(|| to.clone());
            let event = MailboxEvent::Exit {
                from: from_pid,
                reason,
            };
            let _ = self.mailbox_manager.enqueue(to, event, None);
        } else {
            // Dead-letter the subscription.
            let kill_reason = reason.clone();
            self.mailbox_manager.kill_slot(to, kill_reason.clone());
            self.pending_events
                .push_back(NodeEvent::SubscriptionKilled {
                    pid: to.clone(),
                    reason: kill_reason.clone(),
                });
            self.propagate_exit_from_kill(to, kill_reason);
        }
    }

    /// Dispatch a trappable EXIT2 signal to a local pid.
    fn dispatch_exit2_to_local(&mut self, to: &Pid, from: Pid, reason: Term) {
        if !self.mailbox_manager.is_subscribed(to) {
            return;
        }

        let trap = if let Some(arc) = self.mailbox_manager.slot_arc(to) {
            let slot = arc.lock().expect("mailbox slot lock poisoned");
            slot.trap_exit
        } else {
            return;
        };

        if trap {
            let event = MailboxEvent::Exit { from, reason };
            let _ = self.mailbox_manager.enqueue(to, event, None);
        } else {
            let kill_reason = reason.clone();
            self.mailbox_manager.kill_slot(to, kill_reason.clone());
            self.pending_events
                .push_back(NodeEvent::SubscriptionKilled {
                    pid: to.clone(),
                    reason: kill_reason.clone(),
                });
            self.propagate_exit_from_kill(to, kill_reason);
        }
    }

    /// After a subscription is killed, propagate EXIT to all linked pids and
    /// fire DOWN to all monitoring pids.
    fn propagate_exit_from_kill(&mut self, killed_pid: &Pid, reason: Term) {
        // Propagate EXIT to linked pids.
        let linked = self.link_registry.remove_pid(killed_pid);
        for other in &linked {
            if self.is_local_pid(other) {
                self.dispatch_exit_to_local(other, Some(killed_pid.clone()), reason.clone());
            } else if let Some(node) = other.node_as_node_name()
                && let Some(entry) = self.peer_registry.get_mut(&node)
            {
                let msg = DistMessage::Exit {
                    from: killed_pid.clone(),
                    to: other.clone(),
                    reason: reason.clone(),
                    trace_token: None,
                };
                let _ = entry.connection.send(msg);
            }
        }

        // Fire DOWN to all monitors watching killed_pid.
        let monitor_refs = self.monitor_registry.refs_for_target_pid(killed_pid);
        for ref_ in &monitor_refs {
            if let Some(entry) = self.monitor_registry.remove(ref_) {
                let target_term = Term::Pid(killed_pid.clone());
                let down_reason = reason.clone();
                if self.is_local_pid(&entry.from) && self.mailbox_manager.is_subscribed(&entry.from)
                {
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target: target_term,
                        reason: down_reason,
                    };
                    let _ = self.mailbox_manager.enqueue(&entry.from, event, None);
                }
            }
        }
    }

    /// Clean up links and monitors when a peer node disconnects.
    fn on_peer_disconnect(&mut self, peer: &NodeName) {
        // Collect pids on the disconnected peer's node.
        // We iterate the link registry for any pid whose node matches `peer`.
        let down_reason = Atom::from_utf8(b"noconnection").expect("noconnection is valid UTF-8");
        let down_term = Term::Atom(down_reason);

        // Find all local pids linked to pids on the disconnected peer.
        // We do a full scan of the link_registry keyed-by-local-pids approach:
        // iterate our subscribed pids and check their links.
        let subscribed_pids: Vec<Pid> = self.mailbox_manager.all_pids().into_iter().collect();

        for local_pid in &subscribed_pids {
            let linked = self.link_registry.linked_to(local_pid);
            for linked_pid in linked {
                if let Some(node) = linked_pid.node_as_node_name()
                    && node == *peer
                {
                    self.dispatch_exit_to_local(
                        local_pid,
                        Some(linked_pid.clone()),
                        down_term.clone(),
                    );
                    self.link_registry.remove(local_pid, &linked_pid);
                }
            }
        }

        // Fire DOWN for monitors to pids on the disconnected peer.
        let all_monitor_refs: Vec<Ref> = self.monitor_registry.all_refs();
        for ref_ in all_monitor_refs {
            if let Some(entry) = self.monitor_registry.get(&ref_)
                && let MonitorTarget::Pid(ref to_pid) = entry.target
                && let Some(node) = to_pid.node_as_node_name()
                && node == *peer
            {
                let from = entry.from.clone();
                let to_term = Term::Pid(to_pid.clone());
                let _ = entry; // end borrow before remove
                if self.monitor_registry.remove(&ref_).is_some()
                    && self.is_local_pid(&from)
                    && self.mailbox_manager.is_subscribed(&from)
                {
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target: to_term,
                        reason: down_term.clone(),
                    };
                    let _ = self.mailbox_manager.enqueue(&from, event, None);
                }
            }
        }

        // Emit NodeDown to any mailbox that subscribed to node-monitoring.
        // (NodeUp/NodeDown delivery is a future concern; we emit the event here
        // for completeness but do not yet maintain a node-monitor subscription
        // list.)
    }

    /// Drain deferred SPAWN_REPLY queue from `NodeReplyHandle`.
    fn drain_deferred_replies(&mut self) {
        let replies: Vec<DeferredReply> = {
            let mut q = self
                .reply_handle
                .queue
                .lock()
                .expect("reply queue lock poisoned");
            q.drain(..).collect()
        };

        for reply in replies {
            match reply {
                DeferredReply::Spawn { handle, response } => {
                    if let Some(entry) = self.peer_registry.get_mut(&handle.peer) {
                        let (result, flags) = match &response {
                            SpawnResponse::Accepted { pid } => (
                                SpawnResult::Spawned(pid.clone()),
                                SpawnReplyFlags::from_raw(0),
                            ),
                            SpawnResponse::Refused { reason } => (
                                SpawnResult::Error(reason.clone()),
                                SpawnReplyFlags::from_raw(0),
                            ),
                        };
                        let msg = DistMessage::SpawnReply {
                            request_id: handle.request_id,
                            to: handle.to,
                            flags,
                            result,
                            trace_token: None,
                        };
                        let _ = entry.connection.send(msg);
                    }
                    // If peer is gone: silently drop per Send semantics.
                }
            }
        }
    }

    /// Check whether `pid` was issued by this node (same node atom + creation).
    fn is_local_pid(&self, pid: &Pid) -> bool {
        let node_atom = Atom::from_utf8(self.name.as_str().as_bytes())
            .expect("NodeName already validated UTF-8");
        pid.node() == &node_atom && pid.creation() == self.creation
    }

    /// Consume the mailbox_overflow_default field as a clone-like operation.
    ///
    /// `MailboxOverflowPolicy` is not `Clone` because `Term` is not `Clone`...
    /// actually `Term` is `Clone` per rizer-etf. This helper clones the default
    /// policy for use in subscribe.
    fn mailbox_overflow_default_clone(&self) -> MailboxOverflowPolicy {
        match &self.mailbox_overflow_default {
            MailboxOverflowPolicy::Unbounded => MailboxOverflowPolicy::Unbounded,
            MailboxOverflowPolicy::Backpressure {
                high_water,
                low_water,
            } => MailboxOverflowPolicy::Backpressure {
                high_water: *high_water,
                low_water: *low_water,
            },
            MailboxOverflowPolicy::KillSubscription { max, reason } => {
                MailboxOverflowPolicy::KillSubscription {
                    max: *max,
                    reason: reason.clone(),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_handshake_identity(config: &NodeConfig) -> HandshakeIdentity {
    let dflags = mode_dflags(config.mode);
    HandshakeIdentity::new(
        config.name.clone(),
        config.creation,
        HandshakeRole::Acceptor,
        dflags,
    )
}

fn mode_dflags(mode: NodeMode) -> DFlags {
    match mode {
        NodeMode::Hidden => DFlags::default().clear(DFlag::Published),
        NodeMode::Visible => DFlags::default(),
    }
}

fn map_bind_error(e: DistBlockingError) -> NodeError {
    match e {
        DistBlockingError::Bind { addr, source } => NodeError::BindFailed { addr, io: source },
        other => NodeError::HandshakeFailed {
            reason: other.to_string(),
        },
    }
}

fn monitor_target_to_term(target: &MonitorTarget) -> Term {
    match target {
        MonitorTarget::Pid(pid) => Term::Pid(pid.clone()),
        MonitorTarget::Name(name) => Term::Atom(name.clone()),
    }
}

/// Trait extension: get the `NodeName` from a `Pid`'s node atom.
///
/// Returns `None` if the atom is not a valid node name (e.g. `nonode@nohost`
/// or a synthetic atom that does not parse as `name@host`).
trait PidNodeName {
    fn node_as_node_name(&self) -> Option<NodeName>;
}

impl PidNodeName for Pid {
    fn node_as_node_name(&self) -> Option<NodeName> {
        NodeName::parse(self.node().as_str()).ok()
    }
}
