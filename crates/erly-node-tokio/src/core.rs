//! Shared routing and registry state for an async [`crate::Node`].
//!
//! `NodeCore` is held behind `Arc<tokio::sync::Mutex<NodeCore>>` so multiple
//! tokio tasks (the per-peer drive tasks, the public API methods) can share it
//! safely. `tokio::sync::Mutex` is used because lock holds span `.await`
//! points in the drive loop.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use erly_erldist::{
    AltactTarget, DFlag, DFlags, DistEvent, DistMessage, MonitorTarget, NodeDownReason, PeerInfo,
    SpawnReplyFlags, SpawnResult,
};
use erly_etf::Term;
#[cfg(test)]
use erly_node_substrate::monitor_target_to_term;
use erly_node_substrate::{SendTarget, monitor_target_to_down_target};
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// MonitorEntry
// ---------------------------------------------------------------------------

/// A registered monitor: from_pid is watching target.
#[derive(Clone)]
struct MonitorEntry {
    from: Pid,
    target: MonitorTarget,
}

use crate::config::spawn_defer_sweep_period;
use crate::error::NodeError;
use crate::events::{NodeDownCause, NodeEvent, PeerDirection};
use crate::identity::ProcessRegistry;
use crate::links::LinkRegistry;
use crate::mailbox::{
    AsyncMailbox, MailboxEvent, MailboxManager, MailboxOptions, MailboxOverflowPolicy,
};
use crate::names::NamedProcessRegistry;
use crate::outbound_capture::{CapturedMessage, CapturedSend};
use crate::spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnRequestHandle, SpawnResponse};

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
    pub(crate) tx: tokio::sync::mpsc::Sender<DistMessage>,
    pub(crate) live: Arc<AtomicBool>,
    pub(crate) task_abort: Option<tokio::task::AbortHandle>,
    /// Negotiated capability flags. Inspected on outbound sends / exits to
    /// select the dflag-aware opcode (`SendSender`, `PayloadExit`,
    /// `PayloadExit2`, etc.).
    pub(crate) dflags: DFlags,
    pub(crate) peer_info: PeerInfo,
    pub(crate) direction: PeerDirection,
}

impl PeerSender {
    fn abort_task(&self) {
        self.live.store(false, Ordering::Release);
        if let Some(handle) = &self.task_abort {
            handle.abort();
        }
    }
}

pub(crate) enum RegisterPeer {
    Inserted,
    Existing(tokio::sync::mpsc::Sender<DistMessage>),
}

pub(crate) struct ClientRoute {
    pub(crate) peer: NodeName,
    pub(crate) tx: tokio::sync::mpsc::UnboundedSender<DistEvent>,
}

pub(crate) struct ClientRegistration {
    pub(crate) pid: Pid,
    pub(crate) peer_tx: tokio::sync::mpsc::Sender<DistMessage>,
    pub(crate) events: tokio::sync::mpsc::UnboundedReceiver<DistEvent>,
    pub(crate) dflags: DFlags,
    pub(crate) peer_info: PeerInfo,
    pub(crate) mailbox: AsyncMailbox,
}

static NEXT_PEER_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_peer_token() -> u64 {
    next_peer_token_from(&NEXT_PEER_TOKEN)
}

fn next_peer_token_from(counter: &AtomicU64) -> u64 {
    loop {
        let current = counter.load(Ordering::Relaxed);
        let next = current
            .checked_add(1)
            .expect("peer token counter exhausted");
        if counter
            .compare_exchange(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return current;
        }
    }
}

fn wire_node_down_reason(reason: &NodeDownCause) -> NodeDownReason {
    match reason {
        NodeDownCause::Closed => NodeDownReason::ConnectionClosed,
        NodeDownCause::PeerNotResponding | NodeDownCause::TickTimeout => {
            NodeDownReason::NetTickTimeout
        }
        NodeDownCause::Error(source) => NodeDownReason::SendNetTickFailed {
            source: Arc::clone(source),
        },
    }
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
    /// Creation counter, compared against a pid's creation in `is_local_pid`
    /// to reject stale-incarnation pids (OTP `dec_is_this_node`,
    /// external.c:3107).
    pub(crate) creation: u32,
    pub(crate) process_registry: ProcessRegistry,
    pub(crate) named_processes: NamedProcessRegistry,
    pub(crate) mailbox_manager: MailboxManager,
    pub(crate) mailbox_overflow_default: MailboxOverflowPolicy,
    /// Per-peer outbound senders, keyed by peer name. Drive tasks register here
    /// after a successful handshake and deregister on close.
    pub(crate) peer_senders: HashMap<NodeName, PeerSender>,
    /// Node-bound capability clients keyed by their real local pid.
    pub(crate) client_routes: HashMap<Pid, ClientRoute>,
    /// Caller-facing events queued during routing (disconnects, etc.).
    pub(crate) pending_events: VecDeque<crate::events::NodeEvent>,
    /// Wakes any caller awaiting [`crate::Node::pending_events_notified`]
    /// when a `NodeEvent` is enqueued. `Arc`-shared so push sites inside
    /// `NodeCore` (called while the mutex is held) can call `notify_one()`
    /// without needing an extra reference to the outer `Node`.
    pub(crate) events_notify: Arc<tokio::sync::Notify>,
    /// Active monitors: ref -> (from_pid, target). Keyed by the monitor ref
    /// returned to the caller. `MonitorDown` events are fired here when
    /// a local pid is removed via `exit`.
    monitor_registry: HashMap<Ref, MonitorEntry>,
    /// Reverse index for direct pid-targeted monitors.
    ///
    /// Process exit is a hot lifecycle path; indexing refs by target avoids
    /// scanning every unrelated monitor before firing `DOWN`.
    pid_targeted_by_pid: HashMap<Pid, Vec<Ref>>,
    /// Reverse index for monitors created by each source pid.
    ///
    /// Terminating a local process drops only that process's outbound
    /// monitors rather than scanning the full registry.
    monitors_by_source_pid: HashMap<Pid, Vec<Ref>>,
    /// Target node for named-remote monitors (`MonitorTarget::Name` entries
    /// established via [`NodeCore::monitor_named`] for the outbound
    /// `erlang:monitor(process, {Name, Node})` form). Keyed by the monitor
    /// ref. `MonitorTarget::Name` carries no node field, so this side-map
    /// records which peer the name lives on; `on_peer_disconnect` consults it
    /// to fire `{'DOWN', Ref, process, {Name, Node}, noconnection}` to the
    /// local watcher when that peer disconnects. Mirrors
    /// `erly-node-blocking`'s `MonitorRegistry::named_target_node`.
    named_target_node: HashMap<Ref, NodeName>,
    /// Reverse index for name-targeted monitors: resolved_pid -> Vec<Ref>.
    ///
    /// A `MONITOR_P` with a `Name` target (whether *inbound* from a peer
    /// or *outbound-local* via `Node::monitor(from,
    /// MonitorTarget::Name(...))`) is recorded in `monitor_registry` as
    /// `MonitorTarget::Name(name)` (so the DOWN object carries `{Name,
    /// Node}` per OTP), but `fire_monitor_down_for_pid` filters by
    /// `MonitorTarget::Pid`. This side-map lets `fire_monitor_down_for_pid`
    /// also fire for name-targeted monitors when their resolved pid exits.
    ///
    /// Mirrors `erly-node-blocking`'s `MonitorRegistry::by_target_pid` for
    /// the name-targeted case. Populated by `record_name_targeted_monitor`
    /// and pruned by `remove_monitor`.
    name_targeted_by_pid: HashMap<Pid, Vec<Ref>>,
    /// Resolved pid for each name-targeted monitor reference.
    ///
    /// `MonitorEntry` retains the registered name because OTP reports that
    /// name in `DOWN`, so removal needs this companion index to find the
    /// corresponding `name_targeted_by_pid` bucket without scanning all
    /// monitored pids.
    name_target_pid_by_ref: HashMap<Ref, Pid>,
    /// Stashed reply contexts for inbound `SPAWN_REQUEST`s, keyed by the
    /// request ref. Populated in `dispatch_spawn_request`; consumed in
    /// `reply_spawn_request`. Pruned when the owning peer disconnects or its
    /// configured defer timeout expires.
    pending_spawn_requests: HashMap<Ref, SpawnRequestHandle>,
    /// Optional maximum age for a stashed spawn request.
    spawn_defer_timeout: Option<Duration>,
    /// Coalesces the timers in each peer task so only one task scans the
    /// shared pending map per sweep interval.
    next_spawn_defer_sweep: Option<Instant>,
    /// Link registry: symmetrically tracks `(a, b)` links between local pids
    /// and between local and remote pids.
    links: LinkRegistry,
    /// Outbound-capture queue. `None` until a caller calls
    /// [`crate::Node::enable_outbound_capture`]; once `Some`, a remote send with
    /// no live peer sender is queued here as a [`CapturedSend`] instead of being
    /// dropped, so a caller running its own transport under a Mode-A node can
    /// re-emit it. See `outbound_capture.rs`.
    outbound_capture: Option<VecDeque<CapturedSend>>,
}

impl NodeCore {
    pub(crate) fn new(
        name: NodeName,
        creation: u32,
        mailbox_overflow_default: MailboxOverflowPolicy,
        spawn_defer_timeout: Option<Duration>,
        events_notify: Arc<tokio::sync::Notify>,
    ) -> Self {
        let node_atom =
            Atom::from_utf8(name.as_str().as_bytes()).expect("NodeName is always valid UTF-8");
        Self {
            name: name.clone(),
            creation,
            process_registry: ProcessRegistry::new(node_atom, creation),
            named_processes: NamedProcessRegistry::new(),
            mailbox_manager: MailboxManager::new(),
            mailbox_overflow_default,
            peer_senders: HashMap::new(),
            client_routes: HashMap::new(),
            pending_events: VecDeque::new(),
            events_notify,
            monitor_registry: HashMap::new(),
            pid_targeted_by_pid: HashMap::new(),
            monitors_by_source_pid: HashMap::new(),
            named_target_node: HashMap::new(),
            name_targeted_by_pid: HashMap::new(),
            name_target_pid_by_ref: HashMap::new(),
            pending_spawn_requests: HashMap::new(),
            spawn_defer_timeout,
            next_spawn_defer_sweep: None,
            links: LinkRegistry::new(),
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
        pid.node() == self.process_registry.node_atom() && pid.creation() == self.creation
    }

    /// Whether `pid` refers to a live process from this node's perspective.
    ///
    /// For a local pid (same node atom AND creation), returns whether it
    /// currently has a subscribed mailbox. For a remote pid, returns `true`:
    /// liveness of remote pids is the responsibility of the owning node.
    pub(crate) fn is_process_alive(&self, pid: &Pid) -> bool {
        if self.is_local_pid(pid) {
            self.mailbox_manager.contains(pid) || self.client_routes.contains_key(pid)
        } else {
            true
        }
    }

    /// Whether `pid` is locally known to this node, by any means.
    ///
    /// True iff `pid` has a mailbox subscription or a client route, or
    /// appears in the link or monitor registries. The node has no standalone
    /// "all allocated pids" tracker, so this is the union of every place a
    /// real OTP process leaves a trace: subscribed mailbox (the usual case),
    /// client route (a node-bound capability client), link, or monitor. A
    /// host-spawned pid accepted for a `SPAWN_REQUEST` never gets a local
    /// mailbox slot but is a real process from the cluster's perspective;
    /// [`send_spawn_reply`](Self::send_spawn_reply) records its link when the
    /// request carried `link` and its monitor when it carried `monitor`, and
    /// those two entries are what keep it from reading as dead here.
    ///
    /// This is the node's process-table analogue, and the predicate
    /// [`monitor`](Self::monitor) uses to decide whether a local pid target
    /// warrants an immediate `noproc`. [`is_process_alive`](Self::is_process_alive)
    /// is deliberately narrower -- it answers the `is_process_alive/1` BIF,
    /// where "live" means a running mailbox.
    ///
    /// Caller must check [`is_local_pid`](Self::is_local_pid) first; this
    /// helper does NOT validate the node atom or creation. Mirrors
    /// `erly-node-blocking`'s `NodeCore::knows_local_pid`.
    pub(crate) fn knows_local_pid(&self, pid: &Pid) -> bool {
        self.mailbox_manager.contains(pid)
            || self.client_routes.contains_key(pid)
            || self.links.has_pid(pid)
            || self.pid_targeted_by_pid.contains_key(pid)
            || self.name_targeted_by_pid.contains_key(pid)
            || self.monitors_by_source_pid.contains_key(pid)
    }

    // -----------------------------------------------------------------------
    // Name registry
    // -----------------------------------------------------------------------

    pub(crate) fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        // OTP `erlang:register/2` (`register.c::erts_register_name`) rejects
        // with `badarg` for: `undefined` as the name (it is OTP's "no name"
        // sentinel that `whereis/1` returns to signal absence); a non-local
        // pid; a dead pid (no live process); or a pid that already holds
        // another name. Enforce all four in OTP order before delegating to
        // the registry's name-collision check.
        if name.as_str() == "undefined" {
            return Err(NodeError::InvalidName);
        }
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if !self.is_process_alive(&pid) {
            return Err(NodeError::ProcessNotAlive { pid });
        }
        if let Some(existing) = self.named_processes.find_name_for_pid(&pid) {
            return Err(NodeError::PidAlreadyRegistered { pid, existing });
        }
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
            self.close_client_routes(&name, NodeDownReason::ConnectionClosed);
            self.push_peer_disconnected(name.clone(), NodeDownCause::Closed);
            self.pending_spawn_requests.retain(|_, h| h.peer != name);
            self.on_peer_disconnect(&name);
        }
        let direction = sender.direction;
        self.peer_senders.insert(name.clone(), sender);
        self.pending_events
            .push_back(crate::events::NodeEvent::PeerConnected {
                node: name,
                direction,
            });
        self.events_notify.notify_one();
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
    pub(crate) fn deregister_peer(&mut self, name: &NodeName, token: u64, reason: NodeDownCause) {
        let Some(current) = self.peer_senders.get(name) else {
            return;
        };
        if current.token != token {
            return;
        }
        if let Some(current) = self.peer_senders.remove(name) {
            current.live.store(false, Ordering::Release);
            self.close_client_routes(name, wire_node_down_reason(&reason));
            self.push_peer_disconnected(name.clone(), reason);
            self.pending_spawn_requests.retain(|_, h| h.peer != *name);
            self.on_peer_disconnect(name);
        }
    }

    fn push_peer_disconnected(&mut self, node: NodeName, reason: crate::events::NodeDownCause) {
        self.pending_events
            .push_back(crate::events::NodeEvent::PeerDisconnected { node, reason });
        self.events_notify.notify_one();
    }

    pub(crate) fn register_client_route(
        &mut self,
        peer: &NodeName,
    ) -> Result<ClientRegistration, NodeError> {
        let Some(sender) = self.peer_senders.get(peer) else {
            return Err(NodeError::PeerNotConnected { node: peer.clone() });
        };
        let peer_tx = sender.tx.clone();
        let dflags = sender.dflags;
        let peer_info = sender.peer_info.clone();
        let pid = self.process_registry.allocate_pid();
        let mailbox = self.mailbox_manager.subscribe(
            pid.clone(),
            MailboxOptions {
                policy: self.mailbox_overflow_default.clone(),
                trap_exit: false,
            },
        );
        let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
        self.client_routes.insert(
            pid.clone(),
            ClientRoute {
                peer: peer.clone(),
                tx: event_tx,
            },
        );
        Ok(ClientRegistration {
            pid,
            peer_tx,
            events: event_rx,
            dflags,
            peer_info,
            mailbox,
        })
    }

    pub(crate) fn unregister_client_route(&mut self, pid: &Pid) {
        if self.client_routes.remove(pid).is_some() {
            self.terminate_local(pid);
        }
    }

    pub(crate) fn route_client_message(&self, peer: &NodeName, message: &DistMessage) -> bool {
        let direct_pid = match message {
            DistMessage::SpawnReply { to, .. }
            | DistMessage::MonitorPExit { to, .. }
            | DistMessage::PayloadMonitorPExit { to, .. } => Some(to),
            _ => None,
        };
        if let Some(pid) = direct_pid
            && let Some(route) = self.client_routes.get(pid)
            && route.peer == *peer
        {
            return route
                .tx
                .send(DistEvent::Message(Box::new(message.clone())))
                .is_ok();
        }

        let broadcast = matches!(
            message,
            DistMessage::AliasSend { .. }
                | DistMessage::AltactSigSend {
                    to: AltactTarget::Alias(_),
                    is_exit: false,
                    ..
                }
        );
        if broadcast {
            let mut delivered = false;
            for route in self
                .client_routes
                .values()
                .filter(|route| route.peer == *peer)
            {
                delivered |= route
                    .tx
                    .send(DistEvent::Message(Box::new(message.clone())))
                    .is_ok();
            }
            return delivered;
        }

        false
    }

    fn close_client_routes(&mut self, peer: &NodeName, reason: NodeDownReason) {
        let pids: Vec<Pid> = self
            .client_routes
            .iter()
            .filter(|(_, route)| route.peer == *peer)
            .map(|(pid, _)| pid.clone())
            .collect();
        for pid in pids {
            if let Some(route) = self.client_routes.remove(&pid) {
                let _ = route.tx.send(DistEvent::Closed {
                    reason: reason.clone(),
                });
                self.terminate_local(&pid);
            }
        }
    }

    /// Record an inbound `MONITOR_P` with a `Pid` or unresolvable `Name` target.
    ///
    /// `from` is the remote watcher pid, `target` is what is being watched
    /// (`MonitorTarget::Pid(local_pid)` or `MonitorTarget::Name(name)` when the
    /// name resolved). Unresolvable names are NOT recorded, mirroring OTP
    /// (`dist.c:2405-2408`), which replies `noproc` immediately and records
    /// nothing; an unresolvable-name entry would be inert (no DOWN can fire)
    /// and just leaks one HashMap slot per noproc-monitor request.
    ///
    /// Mirrors `erly-node-blocking`'s `MonitorRegistry::add`.
    pub(crate) fn record_inbound_monitor(&mut self, ref_: Ref, from: Pid, target: MonitorTarget) {
        self.record_monitor(ref_, MonitorEntry { from, target });
    }

    fn record_monitor(&mut self, ref_: Ref, entry: MonitorEntry) {
        self.monitors_by_source_pid
            .entry(entry.from.clone())
            .or_default()
            .push(ref_.clone());
        if let MonitorTarget::Pid(target) = &entry.target {
            self.pid_targeted_by_pid
                .entry(target.clone())
                .or_default()
                .push(ref_.clone());
        }
        self.monitor_registry.insert(ref_, entry);
    }

    fn remove_monitor(&mut self, ref_: &Ref) -> Option<MonitorEntry> {
        let entry = self.monitor_registry.remove(ref_)?;
        let remove_source = if let Some(refs) = self.monitors_by_source_pid.get_mut(&entry.from) {
            refs.retain(|candidate| candidate != ref_);
            refs.is_empty()
        } else {
            false
        };
        if remove_source {
            self.monitors_by_source_pid.remove(&entry.from);
        }
        if let MonitorTarget::Pid(target) = &entry.target {
            let remove_bucket = if let Some(refs) = self.pid_targeted_by_pid.get_mut(target) {
                refs.retain(|candidate| candidate != ref_);
                refs.is_empty()
            } else {
                false
            };
            if remove_bucket {
                self.pid_targeted_by_pid.remove(target);
            }
        }
        if let Some(target) = self.name_target_pid_by_ref.remove(ref_) {
            let remove_bucket = if let Some(refs) = self.name_targeted_by_pid.get_mut(&target) {
                refs.retain(|candidate| candidate != ref_);
                refs.is_empty()
            } else {
                false
            };
            if remove_bucket {
                self.name_targeted_by_pid.remove(&target);
            }
        }
        Some(entry)
    }

    /// Test seam: number of entries currently in the monitor registry.
    /// See `Node::_test_monitor_registry_len`.
    pub(crate) fn monitor_registry_len(&self) -> usize {
        self.monitor_registry.len()
    }

    /// Test seam: number of currently-subscribed mailbox slots.
    /// See `Node::_test_subscribed_pid_count`.
    pub(crate) fn subscribed_pid_count(&self) -> usize {
        self.mailbox_manager.len()
    }

    /// Test seam: number of pids currently indexed in the
    /// `name_targeted_by_pid` reverse map. Lets tests assert that
    /// teardown paths (`demonitor`, `on_peer_disconnect`,
    /// `fire_monitor_down_for_pid`) do not leak entries.
    pub(crate) fn name_targeted_by_pid_len(&self) -> usize {
        self.name_targeted_by_pid.len()
    }

    /// Test seam: number of pids in the direct-monitor target index.
    pub(crate) fn pid_targeted_by_pid_len(&self) -> usize {
        self.pid_targeted_by_pid.len()
    }

    /// Test seam: number of source pids in the outbound-monitor index.
    pub(crate) fn monitor_source_pid_len(&self) -> usize {
        self.monitors_by_source_pid.len()
    }

    /// Test seam: number of distinct pids tracked by the link registry
    /// (each pid with at least one live link contributes one entry).
    /// Lets tests assert that inbound `DOP_LINK` to a dead pid records nothing.
    pub(crate) fn link_tracked_pid_count(&self) -> usize {
        self.links.tracked_pid_count()
    }

    /// Test seam: deliver a structured [`MailboxEvent`] directly to `pid`'s
    /// mailbox. See `Node::_test_inject_mailbox_event`.
    ///
    /// Wraps [`Self::deliver_local`] (the same path used by
    /// `conn.rs::route_pid_message` for wire-decoded events) and returns
    /// whether `pid` had a live mailbox subscription. Tests use this to
    /// inject `MailboxEvent::GenCall { envelope }` and
    /// `MailboxEvent::SysCall { .. }` (the variants produced only by the
    /// wire-decode path) without standing up a live peer.
    pub(crate) fn test_inject_mailbox_event(&self, pid: &Pid, event: MailboxEvent) -> bool {
        self.mailbox_manager.enqueue(pid, event)
    }

    /// Record a name-targeted monitor with a resolved local pid.
    ///
    /// Two call sites:
    /// 1. **Inbound** `DOP_MONITOR_P` with an atom target: `from` is a
    ///    remote pid (the peer's watcher).
    /// 2. **Outbound-local** `NodeCore::monitor` with `MonitorTarget::Name`:
    ///    `from` is a local pid monitoring a local registered name.
    ///
    /// `name` is the registered atom (kept so the DOWN object is `{Name,
    /// Node}`); `resolved` is the local pid the name currently points to
    /// (indexed in `name_targeted_by_pid` so `fire_monitor_down_for_pid`
    /// fires when `resolved` exits).
    ///
    /// Mirrors `erly-node-blocking`'s `MonitorRegistry::add_name_targeted`.
    pub(crate) fn record_name_targeted_monitor(
        &mut self,
        ref_: Ref,
        from: Pid,
        name: Atom,
        resolved: Pid,
    ) {
        self.name_targeted_by_pid
            .entry(resolved.clone())
            .or_default()
            .push(ref_.clone());
        self.name_target_pid_by_ref.insert(ref_.clone(), resolved);
        self.record_monitor(
            ref_,
            MonitorEntry {
                from,
                target: MonitorTarget::Name(name),
            },
        );
    }

    /// Remove an inbound monitor by reference (from `DEMONITOR_P`).
    ///
    /// Removes the entry from both `monitor_registry` and
    /// `name_targeted_by_pid` (for named entries). Mirrors
    /// `erly-node-blocking`'s `MonitorRegistry::remove`.
    pub(crate) fn remove_inbound_monitor(&mut self, ref_: &Ref) {
        self.remove_monitor(ref_);
    }

    /// Deliver EXIT and DOWN signals when a peer node disconnects.
    ///
    /// ## Link EXIT (nodedown)
    ///
    /// OTP fires `{'EXIT', RemotePid, noconnection}` to every local pid linked
    /// to a pid on the disconnected node (`dist.c:2244-2271` and `dist.c:304`,
    /// `erts_proc_sig_send_exit` with `am_noconnection`). For each local pid
    /// we find links whose other endpoint lives on `peer`; the full OTP exit-
    /// signal rule applies (`noconnection` is not `normal`, so non-trapping
    /// processes are killed). Mirrors `erly-node-blocking::on_peer_disconnect`
    /// link loop (node.rs:3427-3446).
    ///
    /// ## Monitor DOWN (noconnection)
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
    ///    disconnect; the peer is gone, no DOWN is owed (matches OTP's
    ///    target-side `erts_proc_sig_send_demonitor`, `dist.c:318`).
    fn on_peer_disconnect(&mut self, peer: &NodeName) {
        let noconnection = Term::Atom(Atom::known("noconnection"));

        // -----------------------------------------------------------------------
        // Link EXIT (nodedown)
        //
        // Iterate all pids in the link registry. For each local pid, check
        // whether any of its linked partners lives on the disconnected peer;
        // if so, deliver `{'EXIT', remote_pid, noconnection}` and remove the
        // link entry. The `noconnection` reason is not `normal`, so non-trapping
        // local pids are killed (matching OTP dist.c:2244-2271 and
        // erly-node-blocking::on_peer_disconnect link loop node.rs:3427-3446).
        //
        // We iterate all tracked pids and filter to local ones so we only
        // process links we own; remote->remote links are not our concern.
        let all_pids: Vec<Pid> = self.links.all_pids();
        for local_pid in &all_pids {
            if !self.is_local_pid(local_pid) {
                continue;
            }
            // Snapshot the linked-to set before mutating.
            let linked: Vec<Pid> = self.links.linked_to(local_pid);
            for remote_pid in linked {
                if remote_pid.node().as_str() == peer.as_str() {
                    self.links.remove(local_pid, &remote_pid);
                    // Deliver the nodedown EXIT using the full OTP exit-signal
                    // rule (`noconnection` is not `normal`, so non-trapping pids
                    // are killed here). `deliver_inbound_exit` handles cascade
                    // (monitors + linked pids of the killed local pid).
                    self.deliver_inbound_exit(local_pid, remote_pid, noconnection.clone());
                }
            }
        }

        // -----------------------------------------------------------------------
        // Monitor DOWN (noconnection)
        let all_refs: Vec<Ref> = self.monitor_registry.keys().cloned().collect();
        for ref_ in all_refs {
            let Some(entry) = self.monitor_registry.get(&ref_) else {
                continue;
            };
            match &entry.target {
                // Case 1: outbound pid monitor whose target lives on `peer`.
                MonitorTarget::Pid(p) => {
                    if p.node().as_str() == peer.as_str() {
                        let from = entry.from.clone();
                        self.named_target_node.remove(&ref_);
                        if let Some(entry) = self.remove_monitor(&ref_)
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
                        if let Some(entry) = self.remove_monitor(&ref_)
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
                    } else if entry.from.node().as_str() == peer.as_str() {
                        // Case 3: inbound named monitor; clean up silently.
                        self.named_target_node.remove(&ref_);
                        self.remove_monitor(&ref_);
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
            match entry.tx.try_send(msg) {
                Ok(()) => Ok(()),
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    Err(NodeError::OutboundQueueFull {
                        node: peer.clone(),
                        capacity: entry.tx.max_capacity(),
                    })
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    Err(NodeError::PeerNotConnected { node: peer.clone() })
                }
            }
        } else {
            // No peer sender. On a Mode-A node with outbound capture enabled,
            // queue the send for the caller's own transport instead of
            // dropping it; otherwise it stays peer-not-connected as before.
            if self.capture_outbound(peer, &msg) {
                Ok(())
            } else {
                Err(NodeError::PeerNotConnected { node: peer.clone() })
            }
        }
    }

    /// Enqueue to a connected peer, preserving fire-and-forget behavior when
    /// the peer is absent while surfacing bounded-queue saturation.
    fn send_to_peer_if_connected(
        &mut self,
        peer: &NodeName,
        msg: DistMessage,
    ) -> Result<(), NodeError> {
        match self.send_to_peer_tx(peer, msg) {
            Err(NodeError::PeerNotConnected { .. }) => Ok(()),
            result => result,
        }
    }

    /// Enqueue protocol-generated traffic that has no retrying caller.
    ///
    /// Queue saturation makes the peer's protocol state unreliable. Fail the
    /// connection explicitly rather than silently dropping a control message.
    pub(crate) fn send_protocol_to_peer(&mut self, peer: &NodeName, msg: DistMessage) {
        let Some(entry) = self.peer_senders.get(peer) else {
            return;
        };
        let capacity = entry.tx.max_capacity();
        let error = match entry.tx.try_send(msg) {
            Ok(()) => return,
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => NodeError::OutboundQueueFull {
                node: peer.clone(),
                capacity,
            },
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                NodeError::PeerNotConnected { node: peer.clone() }
            }
        };
        self.fail_peer(peer, error);
    }

    fn fail_peer(&mut self, peer: &NodeName, error: NodeError) {
        let Some(token) = self.peer_senders.get(peer).map(|entry| entry.token) else {
            return;
        };
        self.deregister_peer(peer, token, NodeDownCause::Error(Arc::new(error)));
    }

    /// Send a normal message to a pid using the envelope negotiated with the
    /// peer. OTP replaces `DOP_SEND` with `DOP_SEND_SENDER` when
    /// `DFLAG_SEND_SENDER` is set (`dist.c::erts_dsig_send_msg`).
    fn send_pid_to_peer(
        &mut self,
        peer: &NodeName,
        to: Pid,
        message: Term,
    ) -> Result<(), NodeError> {
        let send_sender = self
            .peer_senders
            .get(peer)
            .is_some_and(|entry| entry.dflags.contains(DFlag::SendSender));
        let msg = if send_sender {
            DistMessage::SendSender {
                from: self.process_registry.peek_or_synthetic_pid(),
                to,
                message,
                trace_token: None,
            }
        } else {
            DistMessage::Send {
                to,
                message,
                trace_token: None,
            }
        };
        self.send_to_peer_if_connected(peer, msg)
    }

    /// Route a `send` by `SendTarget`.
    ///
    /// Used by [`crate::substrate_impl::NodeSubstrateGuard`] and the public
    /// `Node::send` wrapper. The routing logic lives here so `NodeSubstrateGuard`
    /// can call it synchronously under the lock.
    pub(crate) fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        match target {
            SendTarget::LocalPid(pid) => {
                self.deliver_local(&pid, MailboxEvent::Message(message));
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let pid = self
                    .named_processes
                    .whereis(&name)
                    .ok_or(NodeError::NameNotRegistered { name })?;
                self.deliver_local(&pid, MailboxEvent::Message(message));
                Ok(())
            }
            SendTarget::RemotePid(pid) => {
                if let Some(node) = pid_node_name(&pid) {
                    self.send_pid_to_peer(&node, pid, message)?;
                }
                Ok(())
            }
            SendTarget::RemoteName { node, name } => {
                let self_pid = self.process_registry.peek_or_synthetic_pid();
                let msg = erly_erldist::DistMessage::RegSend {
                    from: self_pid,
                    to_name: name,
                    message,
                    trace_token: None,
                };
                self.send_to_peer_if_connected(&node, msg)
            }
            SendTarget::AliasRef {
                peer_node,
                alias_ref,
            } => {
                let self_pid = self.process_registry.peek_or_synthetic_pid();
                let msg = erly_erldist::DistMessage::AliasSend {
                    from: self_pid,
                    alias: alias_ref,
                    message,
                    trace_token: None,
                };
                self.send_to_peer_if_connected(&peer_node, msg)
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

        let opts = SpawnOpts::from_erldist_options(options);
        let link = opts.link;
        let monitor = opts.monitor;
        let request = SpawnRequest {
            from: from.clone(),
            ref_: request_id.clone(),
            group_leader,
            mfa: SpawnMfa {
                module,
                function,
                arity,
            },
            args: arg_list,
            opts,
            trace_token,
        };

        // Stash the reply context keyed by the request ref, then surface the
        // request to the caller's event loop. There is no synchronous spawn
        // handler: the caller decides accept / refuse / dispatch and replies
        // via `reply_spawn_request` (with `&mut NodeSubstrateGuard`, from the
        // drive loop). With the default `None` defer timeout, the requesting
        // peer's spawn monitor stays pending, matching OTP's behavior for an
        // unanswered spawn_request. A configured timeout auto-refuses it.
        self.pending_spawn_requests.insert(
            request_id.clone(),
            SpawnRequestHandle {
                peer: peer.clone(),
                request_id,
                to: from,
                link,
                monitor,
                stashed_at: Instant::now(),
            },
        );
        self.pending_events.push_back(NodeEvent::SpawnRequest {
            request: Box::new(request),
        });
        self.events_notify.notify_one();
    }

    /// Reply to a stashed inbound `SPAWN_REQUEST`, identified by its request ref.
    ///
    /// Dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) to
    /// the requesting peer and consumes the stashed reply context. Replying to
    /// an unknown ref (already replied, or never requested) is a no-op. A
    /// disconnected peer drops silently. Queue saturation leaves the request
    /// stashed and returns `OutboundQueueFull` so the caller can retry.
    pub(crate) fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        if let Some(handle) = self.pending_spawn_requests.get(request_ref).cloned() {
            self.send_spawn_reply(&handle, response)?;
            self.pending_spawn_requests.remove(request_ref);
        }
        Ok(())
    }

    pub(crate) fn send_spawn_reply(
        &mut self,
        handle: &SpawnRequestHandle,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        let monitor_pid = match &response {
            SpawnResponse::Accepted { pid } if handle.monitor => Some(pid.clone()),
            _ => None,
        };
        let link_pid = match &response {
            SpawnResponse::Accepted { pid } if handle.link => Some(pid.clone()),
            _ => None,
        };
        let (result, flags) = match response {
            SpawnResponse::Accepted { pid } => (
                SpawnResult::Spawned(pid),
                SpawnReplyFlags::from_raw((handle.link as u64) | ((handle.monitor as u64) << 1)),
            ),
            SpawnResponse::Refused { reason } => {
                (SpawnResult::Error(reason), SpawnReplyFlags::from_raw(0))
            }
        };
        let msg = DistMessage::SpawnReply {
            request_id: handle.request_id.clone(),
            to: handle.to.clone(),
            flags,
            result,
            trace_token: None,
        };
        self.send_to_peer_if_connected(&handle.peer, msg)?;
        if let Some(pid) = monitor_pid {
            self.record_monitor(
                handle.request_id.clone(),
                MonitorEntry {
                    from: handle.to.clone(),
                    target: MonitorTarget::Pid(pid),
                },
            );
        }
        // Record the accepted-spawn link. OTP establishes it on the SPAWNING
        // side, inside `erl_create_process` itself: the inbound request's
        // `link` option is parsed into `SPO_LINK` (`erl_process.c:12256-12259`,
        // `erts_parse_spawn_opts`), and the `SPO_LINK` branch
        // (`erl_process.c:13061-13069`) inserts a `ERTS_LNK_TYPE_DIST_PROC`
        // link between the new process and `parent_id` -- the remote requester
        // -- before the reply goes out with `ERTS_DIST_SPAWN_FLAG_LINK` set
        // (`erl_process.c:13100-13106`). Link and monitor are independent:
        // `spawn_opt(N, M, F, A, [link, monitor])` establishes both, and the
        // requester then observes both an EXIT signal and a DOWN. Without this
        // the accepted pid is a real process the node has no record of -- its
        // exit never reaches the requester, and `knows_local_pid` would report
        // it dead.
        if let Some(pid) = link_pid {
            self.links.add(handle.to.clone(), pid);
        }
        Ok(())
    }

    /// Interval used by each peer task's stale-spawn timer.
    ///
    /// The core-level deadline in [`sweep_stale_spawn_requests_if_due`]
    /// coalesces simultaneous peer timers into one actual map scan.
    pub(crate) fn spawn_defer_sweep_interval(&self) -> Option<Duration> {
        self.spawn_defer_timeout.map(spawn_defer_sweep_period)
    }

    /// Sweep stale spawn requests when the shared sweep deadline has elapsed.
    pub(crate) fn sweep_stale_spawn_requests_if_due(&mut self) {
        let Some(timeout) = self.spawn_defer_timeout else {
            return;
        };
        let now = Instant::now();
        if self.next_spawn_defer_sweep.is_some_and(|next| now < next) {
            return;
        }
        self.sweep_stale_spawn_requests_at(timeout, now);
        self.next_spawn_defer_sweep = now.checked_add(spawn_defer_sweep_period(timeout));
    }

    fn sweep_stale_spawn_requests_at(&mut self, timeout: Duration, now: Instant) {
        let stale_refs: Vec<Ref> = self
            .pending_spawn_requests
            .iter()
            .filter(|(_, handle)| now.duration_since(handle.stashed_at) >= timeout)
            .map(|(ref_, _)| ref_.clone())
            .collect();

        for ref_ in stale_refs {
            if let Some(handle) = self.pending_spawn_requests.get(&ref_).cloned()
                && self
                    .send_spawn_reply(&handle, SpawnResponse::refused_system_limit())
                    .is_ok()
            {
                self.pending_spawn_requests.remove(&ref_);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Mailbox
    // -----------------------------------------------------------------------

    pub(crate) fn subscribe(&mut self, pid: Pid) -> Result<AsyncMailbox, NodeError> {
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if self.mailbox_manager.contains(&pid) {
            return Err(NodeError::AlreadySubscribed { pid });
        }
        let policy = self.mailbox_overflow_default.clone();
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        Ok(self.mailbox_manager.subscribe(pid, options))
    }

    pub(crate) fn subscribe_with_options(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Result<AsyncMailbox, NodeError> {
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if self.mailbox_manager.contains(&pid) {
            return Err(NodeError::AlreadySubscribed { pid });
        }
        Ok(self.mailbox_manager.subscribe(pid, options))
    }

    /// Allocate a local pid and subscribe its mailbox atomically.
    pub(crate) fn spawn_local(&mut self, options: MailboxOptions) -> (Pid, AsyncMailbox) {
        let pid = self.process_registry.allocate_pid();
        let mailbox = self.mailbox_manager.subscribe(pid.clone(), options);
        (pid, mailbox)
    }

    /// Allocate a pid, subscribe a mailbox, and register it under `name`, all
    /// in one locked call, matching `erly-node-blocking`'s `spawn_local_named`.
    ///
    /// Fails with `NodeError::InvalidName` if `name` is `undefined` (OTP's "no
    /// name" sentinel; matches `register/2` in `register.c::erts_register_name`)
    /// or with `NodeError::NameAlreadyRegistered` if the name is taken. Both
    /// checks happen *before* allocation so a rejected call does not leak a
    /// pid + mailbox slot. The locality and liveness rules `register_name`
    /// enforces are vacuous here; a freshly allocated local pid satisfies
    /// them by construction.
    pub(crate) fn spawn_local_named(
        &mut self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, AsyncMailbox), NodeError> {
        if name.as_str() == "undefined" {
            return Err(NodeError::InvalidName);
        }
        if let Some(current) = self.named_processes.whereis(&name) {
            return Err(NodeError::NameAlreadyRegistered { name, current });
        }
        let pid = self.process_registry.allocate_pid();
        let mailbox = self.mailbox_manager.subscribe(pid.clone(), options);
        self.named_processes.register_name(name, pid.clone())?;
        Ok((pid, mailbox))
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
    ///
    /// An unreachable caller -- no peer connected, or a `from_pid` whose node
    /// atom is not a valid node name -- is a silent drop returning `Ok(())`,
    /// per OTP `gen:reply/2` (`gen.erl:552-553`). Only a connected peer with
    /// a full outbound queue produces an error.
    pub(crate) fn reply_gen_call(
        &mut self,
        envelope: &crate::gen_call::GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        use erly_erldist::DistMessage;
        // Replying to a caller we cannot reach is a fire-and-forget no-op,
        // not an error -- the conformance battery pins it
        // (`reply_gen_call_returns_ok`) and OTP's `gen:reply/2` does the same,
        // its catch-all clause being literally
        // `try To ! {Tag, Reply}, ok catch _:_ -> ok end`
        // (`gen.erl:552-553`). A `from_pid` whose node atom is not a valid
        // node name is one more shape of unreachable: no peer entry can exist
        // under it, so the reply goes nowhere either way. Drop it and return
        // `Ok(())`, matching `exit`'s `else if let Ok(node)` fall-through and
        // the blocking sibling, which looks the peer up by the raw atom
        // (`get_mut_by_atom`) and so never sees a parse failure at all.
        //
        // This is not blanket infallibility: a *connected* peer whose bounded
        // outbound queue is full still surfaces `OutboundQueueFull` from
        // `send_pid_to_peer` below.
        let Ok(from_node) = NodeName::parse(envelope.from_pid.node().as_str()) else {
            return Ok(());
        };

        match &envelope.tag {
            crate::gen_call::GenCallTag::Mref(mref) => {
                let reply_msg = Term::Tuple(vec![Term::Reference(mref.clone()), reply]);
                self.send_pid_to_peer(&from_node, envelope.from_pid.clone(), reply_msg)?;
            }
            crate::gen_call::GenCallTag::Alias {
                alias_ref,
                reply_tag,
            } => {
                let reply_msg = Term::Tuple(vec![reply_tag.clone(), reply]);
                let self_pid = self.process_registry.peek_or_synthetic_pid();
                let msg = DistMessage::AliasSend {
                    from: self_pid,
                    alias: alias_ref.clone(),
                    message: reply_msg,
                    trace_token: None,
                };
                self.send_to_peer_if_connected(&from_node, msg)?;
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Monitor / demonitor / exit
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a fresh local reference. For a remote pid target, sends
    /// `DistMessage::MonitorP` to the peer if connected, then records in the
    /// monitor registry. For a live local pid target, records only; no dist
    /// message needed (`fire_monitor_down_for_pid` fires DOWN on local exit).
    ///
    /// A target that does not exist -- a dead or never-known local pid, or an
    /// unregistered name -- fires an immediate `noproc` DOWN and records
    /// nothing. OTP's `monitor/2` BIF (`bif.c`, the `monitor` static
    /// function) reaches both shapes through the same `local_process:` label:
    /// it creates the monitor, tries to install it at the target with
    /// `erts_proc_sig_send_monitor`, and on failure calls
    /// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`.
    /// The named form arrives there via `erts_whereis_name_to_id` returning
    /// `undefined`, which is not an internal pid. OTP's origin-side entry is
    /// torn down when the caller processes the DOWN, so "record nothing" is
    /// the same observable end state.
    ///
    /// A pid carrying this node's name with a *different* creation -- one
    /// issued by a previous incarnation of this node -- takes the same
    /// immediate-`noproc` path. OTP reaches it through a separate branch
    /// (`bif.c:802-816`: an external pid whose dist entry is
    /// `erts_this_dist_entry`), and the observable result is identical.
    ///
    /// For `MonitorTarget::Name`: the name is always a LOCAL registered name
    /// here (remote-named monitoring is the off-trait `monitor_named` path).
    /// If registered, the monitor is indexed by the resolved pid so a
    /// subsequent exit on that pid fires DOWN; the DOWN object carries
    /// `{Name, node()}`, built by `fire_local_monitor_down` from the stored
    /// `MonitorTarget::Name` (the same shape inbound named monitors take).
    ///
    /// Mirrors `erly-node-blocking::NodeCore::monitor`.
    pub(crate) fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        match target {
            MonitorTarget::Pid(to) => {
                if self.is_local_pid(&to) {
                    // A local pid this node has no trace of is dead (or never
                    // existed): no exit can ever reach
                    // `fire_monitor_down_for_pid` for it, so recording the
                    // monitor would strand one permanently unfireable row and
                    // hang any caller awaiting the DOWN. `knows_local_pid` --
                    // not `is_process_alive` -- is the process-table analogue
                    // here: it also counts pids known only through links or
                    // monitors (a host-spawned pid accepted for a
                    // SPAWN_REQUEST carries no mailbox but is a real
                    // process), so a live one never gets a fabricated
                    // `noproc`.
                    if !self.knows_local_pid(&to) {
                        self.fire_local_monitor_down(
                            &from,
                            ref_.clone(),
                            MonitorTarget::Pid(to),
                            None,
                            Term::Atom(Atom::known("noproc")),
                        );
                        return Ok(ref_);
                    }
                    // Live local pid: record only, no dist message needed.
                } else if to.node() == self.process_registry.node_atom() {
                    // This node's name, a different creation: a pid from a
                    // previous incarnation of this node. OTP sees an external
                    // pid whose dist entry is `erts_this_dist_entry` and fires
                    // `noproc` on the spot without any wire traffic
                    // (`bif.c:802-816`). Erly must special-case it too: the
                    // remote branch below resolves our own name, which is
                    // never a connected peer, so `send_to_peer_if_connected`
                    // is a silent `Ok` and the recorded row could never fire.
                    self.fire_local_monitor_down(
                        &from,
                        ref_.clone(),
                        MonitorTarget::Pid(to),
                        None,
                        Term::Atom(Atom::known("noproc")),
                    );
                    return Ok(ref_);
                } else if let Some(peer_node) = pid_node_name(&to) {
                    if !self.peer_senders.contains_key(&peer_node) {
                        // Not connected, and nothing here connects on demand.
                        // Recording the monitor would strand a row nothing can
                        // fire: `on_peer_disconnect` is the only thing that
                        // turns a remote monitor into `noconnection`, and no
                        // disconnect can arrive for a peer that never
                        // connected. OTP fires it on the spot -- `bif.c`'s
                        // `remote_process:` label runs `erts_dsig_prepare`,
                        // and on `ERTS_DSIG_PREP_NOT_ALIVE` /
                        // `ERTS_DSIG_PREP_NOT_CONNECTED` calls
                        // `erts_monitor_set_dead_dist` then
                        // `erts_proc_sig_send_monitor_down(..., am_noconnection)`.
                        self.fire_local_monitor_down(
                            &from,
                            ref_.clone(),
                            MonitorTarget::Pid(to),
                            None,
                            Term::Atom(Atom::known("noconnection")),
                        );
                        return Ok(ref_);
                    }
                    // Remote pid on a connected peer: ask it to watch.
                    let msg = DistMessage::MonitorP {
                        from: from.clone(),
                        to: MonitorTarget::Pid(to.clone()),
                        ref_: ref_.clone(),
                    };
                    self.send_to_peer_if_connected(&peer_node, msg)?;
                }
                self.record_monitor(
                    ref_.clone(),
                    MonitorEntry {
                        from,
                        target: MonitorTarget::Pid(to),
                    },
                );
            }
            MonitorTarget::Name(name) => {
                if let Some(resolved) = self.named_processes.whereis(&name) {
                    self.record_name_targeted_monitor(ref_.clone(), from, name, resolved);
                } else {
                    // Unregistered name: fire immediate noproc DOWN. Reuse
                    // `fire_local_monitor_down` so the `{Name, Node}` target
                    // term is built by the same helper that handles the
                    // resolved-then-exited case; semantics stay in lockstep.
                    self.fire_local_monitor_down(
                        &from,
                        ref_.clone(),
                        MonitorTarget::Name(name),
                        None,
                        Term::Atom(Atom::known("noproc")),
                    );
                }
            }
        }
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
    /// Sends `DistMessage::MonitorP` to `target_node` if connected. If not
    /// connected, the entry is still recorded; a DOWN fires if that peer later
    /// connects and disconnects. Mirrors `erly-node-blocking::NodeCore::
    /// monitor_named` (node.rs:1182-1202).
    pub(crate) fn monitor_named(
        &mut self,
        from: Pid,
        name: Atom,
        target_node: NodeName,
    ) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        if !self.peer_senders.contains_key(&target_node) {
            // Same reasoning as the remote-pid arm of `monitor`: an
            // unconnected peer can never produce the disconnect that would
            // fire this row, and OTP's `{Name, Node}` form reaches the same
            // `remote_process:` label, so it answers `noconnection` here too.
            self.fire_local_monitor_down(
                &from,
                ref_.clone(),
                MonitorTarget::Name(name),
                Some(&target_node),
                Term::Atom(Atom::known("noconnection")),
            );
            return Ok(ref_);
        }
        let msg = DistMessage::MonitorP {
            from: from.clone(),
            to: MonitorTarget::Name(name.clone()),
            ref_: ref_.clone(),
        };
        self.send_to_peer_if_connected(&target_node, msg)?;
        self.named_target_node
            .insert(ref_.clone(), target_node.clone());
        self.record_monitor(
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
    /// Sends `DistMessage::DemonitorP` if the target was on a remote peer.
    /// Removing a local monitor suppresses the pending `MonitorDown` that
    /// would fire if the process exits later. Clears any `named_target_node`
    /// side-map entry recorded by `monitor_named`, and the
    /// `name_targeted_by_pid` reverse-index entry recorded by
    /// `record_name_targeted_monitor`.
    ///
    /// OTP sends `DOP_DEMONITOR_P` for both `is_external_pid` and name targets
    /// (`bif.c:520-585`, `dist.c:1551-1567`). Mirrors
    /// `erly-node-blocking::NodeCore::demonitor` (node.rs:1222-1240).
    pub(crate) fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        // Read the recorded target node for named-remote monitors BEFORE
        // removing named_target_node (remove clears it).
        let named_node = self.named_target_node.get(&ref_).cloned();
        if let Some(entry) = self.monitor_registry.get(&ref_).cloned() {
            // Send DemonitorP to the peer if the monitor was remote.
            let target_node = match &entry.target {
                MonitorTarget::Pid(to_pid) => pid_node_name(to_pid),
                MonitorTarget::Name(_) => named_node,
            };
            if let Some(node) = target_node {
                let msg = DistMessage::DemonitorP {
                    from,
                    to: entry.target,
                    ref_: ref_.clone(),
                };
                self.send_to_peer_if_connected(&node, msg)?;
            }
        }
        self.named_target_node.remove(&ref_);
        self.remove_monitor(&ref_);
        Ok(())
    }

    /// Send an exit signal to `to`.
    ///
    /// For a local pid with a mailbox: routes through
    /// [`NodeCore::deliver_inbound_exit`], which implements the full OTP
    /// exit-signal rule from `erlang.erl exit_signal/2` docs (lines 2520-2534)
    /// and `erl_proc_sig_queue.c:4738-4769`:
    ///
    /// - `normal` to a non-trapping process is silently ignored.
    /// - `kill` bypasses `trap_exit`; reason is rewritten to `killed`.
    /// - Any other reason kills non-trapping processes; trapping processes
    ///   receive `{'EXIT', From, Reason}` as a mailbox message.
    ///
    /// For a local pid WITHOUT a mailbox slot (e.g. an erpc-accepted spawn
    /// allocated via `local_pid()` but never subscribed; the OTP caller
    /// monitors the pid and reads its result from the exit reason): the slot
    /// operations are skipped, but `fire_monitor_down_for_pid` and
    /// `propagate_links_on_death` still run. This matches OTP: such a pid is
    /// still a real process to the rest of the cluster. `normal` is still
    /// ignored here (same OTP rule; the no-NORMAL_KILLS flag applies uniformly).
    ///
    /// Assumption: `from != to` always holds on this path. Self-termination is
    /// `terminate_local`, never `exit`. We therefore model `normal`-to-non-
    /// trapping as ALWAYS ignored, with no self-exit branch.
    ///
    /// For a remote pid: sends the EXIT2 signal, honouring the negotiated
    /// distribution flag. Mirrors `erly-node-blocking::NodeCore::exit` and
    /// OTP `erts_dsig_send_exit2` (`dist.c:1786-1802`):
    /// `DOP_PAYLOAD_EXIT2` (op 26) when the peer
    /// negotiated `DFLAG_EXIT_PAYLOAD`, otherwise the legacy `DOP_EXIT2`
    /// (op 8). Silently dropped if the peer is not connected (the
    /// `send_to_peer_if_connected` fire-and-forget contract).
    pub(crate) fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        if self.is_local_pid(&to) {
            let from = self.process_registry.peek_or_synthetic_pid();
            // Substrate `Node::exit` is a plain exit signal -- never sets the
            // per-signal NORMAL_KILLS flag (only exit/2 self-suicide does,
            // bif.c:1748-1763).
            self.dispatch_exit_to_local_pid(&to, from, reason, false);
        } else if let Ok(node) = NodeName::parse(to.node().as_str()) {
            let from_pid = self.process_registry.peek_or_synthetic_pid();
            let exit_payload = self
                .peer_senders
                .get(&node)
                .is_some_and(|entry| entry.dflags.contains(DFlag::ExitPayload));
            let msg = if exit_payload {
                DistMessage::PayloadExit2 {
                    from: from_pid,
                    to,
                    reason,
                    trace_token: None,
                }
            } else {
                DistMessage::Exit2 {
                    from: from_pid,
                    to,
                    reason,
                    trace_token: None,
                }
            };
            self.send_to_peer_if_connected(&node, msg)?;
        }
        Ok(())
    }

    /// Model OTP `erlang:exit/2` self-suicide for a local pid.
    ///
    /// Sets the per-signal `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag that OTP
    /// attaches in `bif.c:1748-1763`'s `exit2_suicide` clause: when a process
    /// calls `exit(self(), Reason)` while not trapping exits, the signal
    /// terminates the process even if `Reason` is `normal`. The OTP source
    /// itself calls this out as "very old and *very strange* behaviour".
    ///
    /// A trapping pid still receives `{'EXIT', Self, Reason}` as a mailbox
    /// message and stays alive; the flag only applies on the non-trapping
    /// arm (`erl_proc_sig_queue.c:4758-4763` ignores `normal` ONLY when the
    /// flag is unset). For exit signals from one process to another, use
    /// [`NodeCore::exit`].
    pub(crate) fn exit_self(&mut self, self_pid: Pid, reason: Term) -> Result<(), NodeError> {
        if !self.is_local_pid(&self_pid) {
            return Err(NodeError::PidNotLocal { pid: self_pid });
        }
        self.dispatch_exit_to_local_pid(&self_pid, self_pid.clone(), reason, true);
        Ok(())
    }

    /// Shared dispatch for substrate-originated exit signals targeting a
    /// local pid (used by `exit` and `exit_self`). Handles both the
    /// mailbox-present and no-mailbox (erpc-accepted spawn) branches.
    ///
    /// `force_kill_on_normal` models the per-signal NORMAL_KILLS flag; only
    /// `exit_self` sets it.
    fn dispatch_exit_to_local_pid(
        &mut self,
        to: &Pid,
        from: Pid,
        reason: Term,
        force_kill_on_normal: bool,
    ) {
        if self.mailbox_manager.contains(to) {
            // Pid has a mailbox slot: apply the full OTP exit-signal rule.
            self.deliver_inbound_exit_inner(to, from, reason, force_kill_on_normal);
        } else {
            // No mailbox slot (erpc-accepted spawn etc.): same OTP rule
            // for `normal` (ignored unless NORMAL_KILLS set), `kill` -> `killed`
            // rewrite, then propagation only (no slot to kill).
            let is_normal = matches!(&reason, Term::Atom(a) if a.as_str() == "normal");
            if is_normal && !force_kill_on_normal {
                return;
            }
            let is_kill = matches!(&reason, Term::Atom(a) if a.as_str() == "kill");
            let kill_reason = if is_kill {
                Term::Atom(Atom::known("killed"))
            } else {
                reason
            };
            self.fire_monitor_down_for_pid(to, kill_reason.clone());
            self.propagate_links_on_death(to, kill_reason);
        }
    }

    /// Deliver an inbound exit signal (from a peer) to a local pid.
    ///
    /// Unlike [`NodeCore::exit`], which synthesises the local node pid as the
    /// sender, this carries the wire `from` (the remote process that sent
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
        // Wire-inbound signals never set NORMAL_KILLS (only local exit/2
        // self-suicide does, bif.c:1748-1763).
        self.deliver_inbound_exit_inner(to, from, reason, false);
    }

    /// Inner exit-signal dispatch for a local pid that owns a mailbox slot.
    ///
    /// `force_kill_on_normal` models the per-signal
    /// `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag. It is set ONLY when a process
    /// exits ITSELF via `exit/2` while not trapping exits
    /// (`bif.c:1748-1763`'s `exit2_suicide` clause). All other plain exit
    /// signals (peer Exit2, link-broken, substrate `Node::exit`) leave the
    /// flag unset, so `normal`-to-non-trapping is ignored on those paths.
    /// The trap-exit arm is unchanged: a trapping process always traps,
    /// regardless of the flag.
    fn deliver_inbound_exit_inner(
        &mut self,
        to: &Pid,
        from: Pid,
        reason: Term,
        force_kill_on_normal: bool,
    ) {
        if !self.is_local_pid(to) || !self.mailbox_manager.contains(to) {
            return;
        }

        let is_kill = matches!(&reason, Term::Atom(a) if a.as_str() == "kill");
        let is_normal = matches!(&reason, Term::Atom(a) if a.as_str() == "normal");
        let traps = self.mailbox_manager.trap_exit_for(to);

        // `kill` bypasses trap_exit (erl_proc_sig_queue.c:4740). The trap-exit
        // arm runs BEFORE the normal-ignore arm, so a trapping process always
        // receives `{'EXIT', From, normal}` regardless of NORMAL_KILLS.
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

        // Non-trapping (or kill): `normal` is ignored UNLESS NORMAL_KILLS is
        // set (`erl_proc_sig_queue.c:4758-4763`). Only `exit_self` sets it.
        if is_normal && !force_kill_on_normal {
            return;
        }

        // Translate `kill` -> `killed` before propagating
        // (erl_proc_sig_queue.c:4767-4768).
        let kill_reason = if is_kill {
            Term::Atom(Atom::known("killed"))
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
        self.fire_monitor_down_for_pid(to, kill_reason.clone());
        // Propagate link exits.
        self.propagate_links_on_death(to, kill_reason);
    }

    /// Deliver an inbound `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT` to the
    /// local watcher pid.
    ///
    /// `from` is the monitored entity as it appeared on the wire --
    /// `MonitorTarget::Pid` for a pid-monitor exit, `MonitorTarget::Name` for a
    /// named-monitor exit.  `peer` is the node that sent us the signal; it fills
    /// the second element of the `{Name, Node}` object when `from` is a name.
    /// `to` is the local watcher pid; `ref_` identifies the monitor.
    ///
    /// Mirrors `erly-node-blocking::node.rs:2043-2079` (both `MonitorPExit` and
    /// `PayloadMonitorPExit` arms share the same logic there; same here).
    ///
    /// Silently drops if `to` is not subscribed (OTP would deliver nothing to a
    /// non-existent watcher).
    pub(crate) fn deliver_inbound_monitor_down(
        &mut self,
        from: MonitorTarget,
        to: &Pid,
        ref_: Ref,
        reason: Term,
        peer: &NodeName,
    ) {
        if self.mailbox_manager.contains(to) {
            self.fire_local_monitor_down(to, ref_.clone(), from, Some(peer), reason);
        }
        self.named_target_node.remove(&ref_);
        self.remove_monitor(&ref_);
    }

    /// Terminate a locally-spawned process.
    ///
    /// Counterpart of `spawn_local` / `spawn_local_named`: unregisters any
    /// name the pid held, fires EXIT to its links and DOWN to its monitors with
    /// reason `normal`, drops outbound monitors the pid created, and unsubscribes
    /// the mailbox slot.
    ///
    /// Mirrors OTP's `gen_server:init_it/6` cleanup path (gen_server.erl:2249-2272)
    /// and `erly-node-blocking::Node::terminate_local` + `unregister_client_pid`.
    ///
    /// Infallible and idempotent: terminating an unknown or already-terminated
    /// pid is a no-op.
    pub(crate) fn terminate_local(&mut self, pid: &Pid) {
        self.named_processes.unregister_pid(pid);
        let normal = Term::Atom(Atom::known("normal"));
        self.propagate_links_on_death(pid, normal.clone());
        self.fire_monitor_down_for_pid(pid, normal);
        // Drop all outbound monitors this pid created.
        let outbound = self
            .monitors_by_source_pid
            .get(pid)
            .cloned()
            .unwrap_or_default();
        for ref_ in outbound {
            if let Err(error) = self.demonitor(pid.clone(), ref_)
                && let NodeError::OutboundQueueFull { node, .. } = &error
            {
                self.fail_peer(&node.clone(), error);
            }
        }
        self.mailbox_manager.unsubscribe(pid);
    }

    /// Handle an inbound `DOP_LINK`: the peer established a link from `from`
    /// (remote pid) to `to` (local pid).
    ///
    /// OTP-faithful: if `to` is not alive, queue an immediate noproc EXIT
    /// back to `from` via the peer sender and record nothing. Otherwise
    /// record the link.
    ///
    /// OTP reference: `dist.c:2244-2271`. When `erts_proc_sig_send_link`
    /// fails (process not found), OTP calls
    /// `erts_dsig_send_exit(&ctx, to, from, am_noproc)`, which is dflag-aware
    /// like the rest of the EXIT family (`dist.c:1771-1784`): DOP_PAYLOAD_EXIT
    /// (op 24, reason on the message payload) when the peer negotiated
    /// DFLAG_EXIT_PAYLOAD, otherwise plain DOP_EXIT (op 3).
    ///
    /// The reply is routed to the connection the LINK arrived on, not to
    /// whatever node atom `from` carries -- OTP does the same, rejecting a
    /// LINK whose `from` is not an external pid of the sending distribution
    /// entry (`dist.c:2233-2237`).
    ///
    /// Mirrors `erly-node-blocking::node.rs` `DistMessage::Link` arm.
    pub(crate) fn record_inbound_link(&mut self, from: Pid, to: Pid, peer: &NodeName) {
        use erly_erldist::DistMessage;
        use erly_etf::Term;
        use erly_symbols::Atom;

        if self.is_local_pid(&to) && !self.mailbox_manager.contains(&to) {
            // Dead local pid. Reply EXIT(noproc) to the linking peer pid.
            let noproc = Term::Atom(Atom::known("noproc"));
            let exit_payload = self
                .peer_senders
                .get(peer)
                .is_some_and(|entry| entry.dflags.contains(DFlag::ExitPayload));
            let exit_msg = if exit_payload {
                DistMessage::PayloadExit {
                    from: to,
                    to: from,
                    reason: noproc,
                    trace_token: None,
                }
            } else {
                DistMessage::Exit {
                    from: to,
                    to: from,
                    reason: noproc,
                    trace_token: None,
                }
            };
            self.send_protocol_to_peer(peer, exit_msg);
            // Record nothing.
        } else {
            self.links.add(from, to);
        }
    }

    /// Remove the link between `from` and `to` for an inbound `DOP_UNLINK_ID`.
    ///
    /// The caller sends the acknowledgement through
    /// [`send_protocol_to_peer`](Self::send_protocol_to_peer).
    /// Mirrors `erly-node-blocking::node.rs:1971-1982`.
    pub(crate) fn remove_inbound_link_for_unlink_id(&mut self, from: &Pid, to: &Pid) {
        self.links.remove(from, to);
    }

    /// Establish a link from `from` to `to`.
    ///
    /// For a local pid target: record in the link registry.
    /// For a remote pid target: record in the link registry and send
    /// `DistMessage::Link` to the peer if connected. Mirrors
    /// `erly-node-blocking::NodeCore::link` (node.rs:1055-1081).
    pub(crate) fn link(
        &mut self,
        from: Pid,
        to: erly_node_substrate::LinkTarget,
    ) -> Result<(), NodeError> {
        match to {
            erly_node_substrate::LinkTarget::LocalPid(to_pid) => {
                if !self.is_local_pid(&to_pid) {
                    return Err(NodeError::PidNotLocal { pid: to_pid });
                }
                if !self.process_registry.has_allocated_pid(&to_pid) {
                    return Err(NodeError::ProcessNotAlive { pid: to_pid });
                }
                self.links.add(from, to_pid);
                Ok(())
            }
            erly_node_substrate::LinkTarget::RemotePid(to_pid) => {
                // Send Link to the peer if connected. An absent peer records
                // local intent; queue saturation returns before recording a
                // link whose wire signal was not accepted.
                if let Ok(peer_node) = NodeName::parse(to_pid.node().as_str()) {
                    let msg = DistMessage::Link {
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    self.send_to_peer_if_connected(&peer_node, msg)?;
                }
                self.links.add(from, to_pid);
                Ok(())
            }
        }
    }

    /// Remove a link from `from` to `to`.
    ///
    /// For a remote target: generates the next unlink-id, sends
    /// `DistMessage::UnlinkId` to the peer if connected, and removes the
    /// entry from the registry immediately (v0.1: no ack-wait). Mirrors
    /// `erly-node-blocking::NodeCore::unlink` (node.rs:1084-1108).
    pub(crate) fn unlink(
        &mut self,
        from: Pid,
        to: erly_node_substrate::LinkTarget,
    ) -> Result<(), NodeError> {
        match to {
            erly_node_substrate::LinkTarget::LocalPid(to_pid) => {
                self.links.remove(&from, &to_pid);
                Ok(())
            }
            erly_node_substrate::LinkTarget::RemotePid(to_pid) => {
                if let Ok(peer_node) = NodeName::parse(to_pid.node().as_str()) {
                    let id = self.process_registry.next_unlink_id();
                    let msg = DistMessage::UnlinkId {
                        id,
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    self.send_to_peer_if_connected(&peer_node, msg)?;
                }
                self.links.remove(&from, &to_pid);
                Ok(())
            }
        }
    }

    /// After a process dies, propagate EXIT to all linked pids and cascade
    /// kills through non-trapping linked processes.
    ///
    /// The entry for `dead` is removed first (before recursing into linked
    /// pids), ensuring that a cycle terminates.
    ///
    /// Local linked pids: if `trap_exit`, enqueue `MailboxEvent::Exit`; otherwise
    /// enqueue `MailboxEvent::Killed`, fire their monitors DOWN, and recurse.
    ///
    /// Remote linked pids: call `send_remote_link_exit`, which inspects the
    /// peer's negotiated `DFlags` and sends `DistMessage::PayloadExit` (op 24)
    /// when `DFlag::ExitPayload` is set, or plain `DistMessage::Exit` (op 3)
    /// otherwise. Mirrors `send_remote_monitor_down`'s dflag dispatch and
    /// `erly-node-blocking::propagate_exit_from_kill`'s remote branch.
    ///
    /// Mirrors `erly-node-blocking::Node::propagate_exit_from_kill` (link half).
    fn propagate_links_on_death(&mut self, dead: &Pid, reason: Term) {
        // Remove the dead pid's links before recursing so a cycle terminates.
        let is_normal = matches!(&reason, Term::Atom(a) if a.as_str() == "normal");
        let linked = self.links.remove_pid(dead);
        for other in linked {
            if self.is_local_pid(&other) {
                let traps = self.mailbox_manager.trap_exit_for(&other);
                if traps {
                    // A trapping process receives `{'EXIT', From, Reason}` for
                    // any reason, including `normal`.
                    self.mailbox_manager.enqueue(
                        &other,
                        MailboxEvent::Exit {
                            from: dead.clone(),
                            reason: reason.clone(),
                        },
                    );
                } else if is_normal {
                    // `normal` from a link to a non-trapping process is silently
                    // ignored: it does NOT kill the linked process
                    // (erl_proc_sig_queue.c:4758-4762, ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS
                    // is not set on a plain link-broken exit). Mirrors the
                    // blocking node's `dispatch_exit_to_local` `from_link &&
                    // is_normal` guard and the inbound-exit `normal` rule in
                    // `deliver_inbound_exit`.
                    continue;
                } else {
                    self.mailbox_manager.enqueue(
                        &other,
                        MailboxEvent::Killed {
                            from: dead.clone(),
                            reason: reason.clone(),
                        },
                    );
                    // Cascade: fire monitors and recurse through the now-dead
                    // non-trapping linked process.
                    self.fire_monitor_down_for_pid(&other, reason.clone());
                    self.propagate_links_on_death(&other, reason.clone());
                }
            } else {
                // Remote linked pid: send EXIT / PayloadExit to the peer.
                // send_remote_link_exit picks the payload variant when the peer
                // negotiated DFlag::ExitPayload, mirroring send_remote_monitor_down.
                self.send_remote_link_exit(dead, &other, reason.clone());
            }
        }
    }

    /// Send `DistMessage::Exit` or `DistMessage::PayloadExit` to the peer
    /// hosting `remote_pid` to propagate a link-broken exit from `dead_pid`.
    ///
    /// Mirrors `send_remote_monitor_down` (line 1312+): send `PayloadExit`
    /// (op 24) when the peer negotiated `DFlag::ExitPayload`, otherwise plain
    /// `Exit` (op 3). Also mirrors `erly-node-blocking::propagate_exit_from_kill`'s
    /// remote branch (node.rs:3130-3150).
    fn send_remote_link_exit(&mut self, dead_pid: &Pid, remote_pid: &Pid, reason: Term) {
        let Ok(peer) = NodeName::parse(remote_pid.node().as_str()) else {
            return;
        };
        let Some(dflags) = self.peer_senders.get(&peer).map(|entry| entry.dflags) else {
            return;
        };
        let msg = if dflags.contains(DFlag::ExitPayload) {
            DistMessage::PayloadExit {
                from: dead_pid.clone(),
                to: remote_pid.clone(),
                reason,
                trace_token: None,
            }
        } else {
            DistMessage::Exit {
                from: dead_pid.clone(),
                to: remote_pid.clone(),
                reason,
                trace_token: None,
            }
        };
        self.send_protocol_to_peer(&peer, msg);
    }

    /// Fire monitor-down signals to all pids that were watching `exited_pid`.
    pub(crate) fn fire_monitor_down_for_pid(&mut self, exited_pid: &Pid, reason: Term) {
        // Collect refs watching exited_pid directly via a Pid target.
        let mut firing = self
            .pid_targeted_by_pid
            .remove(exited_pid)
            .unwrap_or_default();

        // Also collect refs for inbound named monitors whose resolved pid is
        // exited_pid (recorded in name_targeted_by_pid by
        // record_name_targeted_monitor). These entries have
        // MonitorTarget::Name(name) and their watcher is a remote pid.
        if let Some(named_refs) = self.name_targeted_by_pid.remove(exited_pid) {
            firing.extend(named_refs);
        }

        for ref_ in firing {
            if let Some(entry) = self.remove_monitor(&ref_) {
                if self.is_local_pid(&entry.from) {
                    self.fire_local_monitor_down(
                        &entry.from,
                        ref_,
                        entry.target,
                        None,
                        reason.clone(),
                    );
                } else if let Ok(peer) = NodeName::parse(entry.from.node().as_str()) {
                    // Remote watcher (inbound monitor or accepted-spawn monitor
                    // from a peer). Send MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT
                    // back to the peer.
                    //
                    // For a Pid target the DOWN `from` field is the exited pid;
                    // for an inbound named monitor the entry carries
                    // MonitorTarget::Name(name), which send_remote_monitor_down
                    // passes as the `from` field (the object in the DOWN 5-tuple
                    // on the peer side). OTP's erts_dist_msig uses the Name form
                    // for name-targeted monitors and the Pid form otherwise.
                    let down_from = entry.target.clone();
                    self.send_remote_monitor_down(
                        &peer,
                        down_from,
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
        let target = monitor_target_to_down_target(&target, node);
        self.mailbox_manager.enqueue(
            from,
            crate::mailbox::MailboxEvent::MonitorDown {
                ref_,
                target,
                reason,
            },
        );
    }

    pub(crate) fn send_remote_monitor_down(
        &mut self,
        peer: &NodeName,
        from: MonitorTarget,
        to: Pid,
        ref_: Ref,
        reason: Term,
    ) {
        let Some(dflags) = self.peer_senders.get(peer).map(|entry| entry.dflags) else {
            return;
        };
        let msg = if dflags.contains(DFlag::ExitPayload) {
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
        self.send_protocol_to_peer(peer, msg);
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

/// Parse the node atom of a `Pid` as a `NodeName`.
///
/// Returns `None` if the atom does not parse as `name@host` (e.g. `nonode@nohost`
/// or a synthetic atom).
pub(crate) fn pid_node_name(pid: &Pid) -> Option<NodeName> {
    NodeName::parse(pid.node().as_str()).ok()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;

    fn node_name(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid node name")
    }

    fn core() -> NodeCore {
        NodeCore::new(
            node_name("local@127.0.0.1"),
            1,
            MailboxOverflowPolicy::Unbounded,
            None,
            Arc::new(tokio::sync::Notify::new()),
        )
    }

    fn sender(
        token: u64,
        direction: PeerDirection,
    ) -> (PeerSender, tokio::sync::mpsc::Receiver<DistMessage>) {
        sender_with_capacity(token, direction, 64)
    }

    fn sender_with_capacity(
        token: u64,
        direction: PeerDirection,
        capacity: usize,
    ) -> (PeerSender, tokio::sync::mpsc::Receiver<DistMessage>) {
        let (tx, rx) = tokio::sync::mpsc::channel(capacity);
        (
            PeerSender {
                token,
                tx,
                live: Arc::new(AtomicBool::new(true)),
                task_abort: None,
                dflags: DFlags::default(),
                peer_info: PeerInfo {
                    name: node_name("peer@127.0.0.1"),
                    creation: 1,
                },
                direction,
            },
            rx,
        )
    }

    #[test]
    fn client_routes_receive_pid_alias_and_disconnect_events() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, _peer_rx) = sender(1, PeerDirection::Outbound);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let ClientRegistration {
            pid,
            peer_tx: _,
            mut events,
            dflags,
            peer_info,
            mut mailbox,
        } = core.register_client_route(&peer).expect("client route");
        assert_eq!(dflags, DFlags::default());
        assert_eq!(peer_info.name, peer);
        assert!(core.is_process_alive(&pid));
        assert_eq!(mailbox.pid(), &pid);

        let direct = DistMessage::Send {
            to: pid.clone(),
            message: Term::Atom(Atom::known("direct")),
            trace_token: None,
        };
        assert!(!core.route_client_message(&peer, &direct));
        assert!(events.try_recv().is_err());
        core.deliver_local(
            &pid,
            MailboxEvent::Message(Term::Atom(Atom::known("direct"))),
        );
        assert!(matches!(
            mailbox.try_recv(),
            Ok(Some(MailboxEvent::Message(Term::Atom(ref atom)))) if atom.as_str() == "direct"
        ));

        let alias = DistMessage::AliasSend {
            from: Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1),
            alias: core.local_ref(),
            message: Term::Atom(Atom::known("reply")),
            trace_token: None,
        };
        assert!(core.route_client_message(&peer, &alias));
        assert!(matches!(
            events.try_recv(),
            Ok(DistEvent::Message(message)) if *message == alias
        ));

        let monitor_exit = DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(Pid::new(Atom::known("peer@127.0.0.1"), 2, 0, 1)),
            to: pid.clone(),
            ref_: core.local_ref(),
            reason: Term::Atom(Atom::known("normal")),
        };
        assert!(core.route_client_message(&peer, &monitor_exit));
        assert!(matches!(
            events.try_recv(),
            Ok(DistEvent::Message(message)) if *message == monitor_exit
        ));

        core.deregister_peer(&peer, 1, NodeDownCause::TickTimeout);
        assert!(matches!(
            events.try_recv(),
            Ok(DistEvent::Closed {
                reason: NodeDownReason::NetTickTimeout
            })
        ));
        assert!(!core.is_process_alive(&pid));
        assert!(mailbox.try_recv().is_err());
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
        let first_live = Arc::clone(&first.live);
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
        assert!(!first_live.load(Ordering::Acquire));
        assert!(core.is_peer_current(&peer, 2));
        assert_eq!(core.peer_count(), 1);
        assert_eq!(core.peer_senders[&peer].direction, PeerDirection::Inbound);
    }

    #[test]
    fn remote_send_reports_bounded_queue_saturation_and_recovers() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender_with_capacity(1, PeerDirection::Inbound, 1);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let remote_pid = Pid::new(Atom::known("peer@127.0.0.1"), 7, 0, 1);

        core.send(
            SendTarget::RemotePid(remote_pid.clone()),
            Term::Atom(Atom::known("first")),
        )
        .expect("first send fills queue");
        assert!(matches!(
            core.send(
                SendTarget::RemotePid(remote_pid.clone()),
                Term::Atom(Atom::known("second")),
            ),
            Err(NodeError::OutboundQueueFull {
                node,
                capacity: 1,
            }) if node == peer
        ));

        let _ = rx.try_recv().expect("drain first send");
        core.send(
            SendTarget::RemotePid(remote_pid),
            Term::Atom(Atom::known("third")),
        )
        .expect("send succeeds after capacity drains");
    }

    #[test]
    fn saturated_remote_monitor_does_not_commit_local_state() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender_with_capacity(1, PeerDirection::Inbound, 1);
        assert!(matches!(
            core.register_peer(peer, sender),
            RegisterPeer::Inserted
        ));
        let from = core.local_pid();
        let remote_pid = Pid::new(Atom::known("peer@127.0.0.1"), 7, 0, 1);

        core.send(
            SendTarget::RemotePid(remote_pid.clone()),
            Term::Atom(Atom::known("fill")),
        )
        .expect("fill queue");
        assert!(matches!(
            core.monitor(from.clone(), MonitorTarget::Pid(remote_pid.clone())),
            Err(NodeError::OutboundQueueFull { capacity: 1, .. })
        ));
        assert!(core.monitor_registry.is_empty());

        let _ = rx.try_recv().expect("drain fill message");
        let monitor_ref = core
            .monitor(from, MonitorTarget::Pid(remote_pid))
            .expect("monitor succeeds after capacity drains");
        assert!(core.monitor_registry.contains_key(&monitor_ref));
        assert!(matches!(
            rx.try_recv().expect("monitor signal queued"),
            DistMessage::MonitorP { .. }
        ));
    }

    #[test]
    fn saturated_protocol_send_disconnects_peer_instead_of_dropping() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, _rx) = sender_with_capacity(1, PeerDirection::Inbound, 1);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        let first_from = core.local_pid();
        let first_to = core.local_pid();
        core.send_protocol_to_peer(
            &peer,
            DistMessage::GroupLeader {
                from: first_from,
                to: first_to,
            },
        );
        let second_from = core.local_pid();
        let second_to = core.local_pid();
        core.send_protocol_to_peer(
            &peer,
            DistMessage::GroupLeader {
                from: second_from,
                to: second_to,
            },
        );

        assert!(!core.peer_senders.contains_key(&peer));
        let event = core
            .pending_events
            .pop_back()
            .expect("peer disconnect event");
        assert!(matches!(
            event,
            crate::events::NodeEvent::PeerDisconnected {
                node,
                reason: NodeDownCause::Error(error),
            } if node == peer
                && matches!(
                    error.downcast_ref::<NodeError>(),
                    Some(NodeError::OutboundQueueFull { capacity: 1, .. })
                )
        ));
    }

    #[test]
    fn deregistration_invalidates_only_the_current_peer_task() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, _rx) = sender(1, PeerDirection::Inbound);
        let live = Arc::clone(&sender.live);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        core.deregister_peer(&peer, 2, NodeDownCause::Closed);
        assert!(live.load(Ordering::Acquire));

        core.deregister_peer(&peer, 1, NodeDownCause::Closed);
        assert!(!live.load(Ordering::Acquire));
        assert!(!core.is_peer_current(&peer, 1));
    }

    #[test]
    fn pid_send_and_gen_call_reply_use_send_sender_when_negotiated() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(sender.dflags.contains(DFlag::SendSender));
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::known("peer@127.0.0.1");
        let remote_pid = Pid::new(peer_atom.clone(), 7, 0, 1);
        let payload = Term::Atom(Atom::known("hello"));
        core.send(SendTarget::RemotePid(remote_pid.clone()), payload.clone())
            .expect("send");

        let expected_from = Pid::new(Atom::known("local@127.0.0.1"), 0, 0, 1);
        match rx.try_recv().expect("pid send queued") {
            DistMessage::SendSender {
                from, to, message, ..
            } => {
                assert_eq!(from, expected_from);
                assert_eq!(to, remote_pid);
                assert_eq!(message, payload);
            }
            other => panic!("expected SendSender, got {other:?}"),
        }

        let mref = Ref::new(peer_atom, 1, &[1, 0, 0]).expect("valid ref");
        let envelope = crate::gen_call::GenCallEnvelope {
            from_pid: remote_pid.clone(),
            tag: crate::gen_call::GenCallTag::Mref(mref.clone()),
            request: Term::Atom(Atom::known("status")),
        };
        let reply = Term::Atom(Atom::known("ok"));
        core.reply_gen_call(&envelope, reply.clone())
            .expect("reply");

        match rx.try_recv().expect("gen call reply queued") {
            DistMessage::SendSender {
                from, to, message, ..
            } => {
                assert_eq!(from, expected_from);
                assert_eq!(to, remote_pid);
                assert_eq!(message, Term::Tuple(vec![Term::Reference(mref), reply]));
            }
            other => panic!("expected SendSender, got {other:?}"),
        }
    }

    #[test]
    fn gen_call_multi_call_reply_routes_by_alias_and_echoes_complete_tag() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer, sender),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::known("peer@127.0.0.1");
        let remote_pid = Pid::new(peer_atom.clone(), 7, 0, 1);
        let alias_ref = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid alias ref");
        let monitor_ref = Ref::new(peer_atom, 1, &[2, 0, 0]).expect("valid monitor ref");
        let inner_alias_tag = Term::List {
            elements: vec![Term::Atom(Atom::known("alias"))],
            tail: Box::new(Term::Reference(alias_ref.clone())),
        };
        let reply_tag = Term::List {
            elements: vec![inner_alias_tag],
            tail: Box::new(Term::Reference(monitor_ref)),
        };
        let envelope = crate::gen_call::GenCallEnvelope {
            from_pid: remote_pid,
            tag: crate::gen_call::GenCallTag::Alias {
                alias_ref: alias_ref.clone(),
                reply_tag: reply_tag.clone(),
            },
            request: Term::Atom(Atom::known("status")),
        };
        let reply = Term::Atom(Atom::known("ok"));

        core.reply_gen_call(&envelope, reply.clone())
            .expect("reply");

        match rx.try_recv().expect("gen call reply queued") {
            DistMessage::AliasSend { alias, message, .. } => {
                assert_eq!(alias, alias_ref);
                assert_eq!(message, Term::Tuple(vec![reply_tag, reply]));
            }
            other => panic!("expected AliasSend, got {other:?}"),
        }
    }

    #[test]
    fn pid_send_and_gen_call_reply_use_legacy_send_without_flag() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (mut sender, mut rx) = sender(1, PeerDirection::Inbound);
        sender.dflags = sender.dflags.clear(DFlag::SendSender);
        assert!(matches!(
            core.register_peer(peer, sender),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::known("peer@127.0.0.1");
        let remote_pid = Pid::new(peer_atom.clone(), 7, 0, 1);
        let payload = Term::Atom(Atom::known("hello"));
        core.send(SendTarget::RemotePid(remote_pid.clone()), payload.clone())
            .expect("send");

        match rx.try_recv().expect("pid send queued") {
            DistMessage::Send { to, message, .. } => {
                assert_eq!(to, remote_pid);
                assert_eq!(message, payload);
            }
            other => panic!("expected legacy Send, got {other:?}"),
        }

        let mref = Ref::new(peer_atom, 1, &[1, 0, 0]).expect("valid ref");
        let envelope = crate::gen_call::GenCallEnvelope {
            from_pid: remote_pid.clone(),
            tag: crate::gen_call::GenCallTag::Mref(mref.clone()),
            request: Term::Atom(Atom::known("status")),
        };
        let reply = Term::Atom(Atom::known("ok"));
        core.reply_gen_call(&envelope, reply.clone())
            .expect("reply");

        match rx.try_recv().expect("gen call reply queued") {
            DistMessage::Send { to, message, .. } => {
                assert_eq!(to, remote_pid);
                assert_eq!(message, Term::Tuple(vec![Term::Reference(mref), reply]));
            }
            other => panic!("expected legacy Send, got {other:?}"),
        }
    }

    #[test]
    #[should_panic(expected = "peer token counter exhausted")]
    fn next_peer_token_fails_before_wrap() {
        let counter = AtomicU64::new(u64::MAX);

        let _ = next_peer_token_from(&counter);
    }

    #[test]
    fn spawn_reply_carries_link_and_monitor_flags() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (s, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), s),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let request_id = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid ref");
        let to = Pid::new(peer_atom, 1, 0, 1);
        let local_atom = Atom::from_utf8(b"local@127.0.0.1").expect("valid atom");
        let pid = Pid::new(local_atom, 1, 0, 1);
        let handle = SpawnRequestHandle {
            peer: peer.clone(),
            request_id: request_id.clone(),
            to: to.clone(),
            link: true,
            monitor: true,
            stashed_at: Instant::now(),
        };

        core.send_spawn_reply(&handle, SpawnResponse::Accepted { pid: pid.clone() })
            .expect("send spawn reply");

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
    fn accepted_spawn_monitor_fires_remote_down_on_exit() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (mut s, mut rx) = sender(1, PeerDirection::Inbound);
        s.dflags = DFlags::default().clear(DFlag::ExitPayload);
        assert!(matches!(
            core.register_peer(peer.clone(), s),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let request_id = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid ref");
        let to = Pid::new(peer_atom, 1, 0, 1);
        let local_atom = Atom::from_utf8(b"local@127.0.0.1").expect("valid atom");
        let pid = Pid::new(local_atom, 1, 0, 1);
        let handle = SpawnRequestHandle {
            peer: peer.clone(),
            request_id: request_id.clone(),
            to: to.clone(),
            link: false,
            monitor: true,
            stashed_at: Instant::now(),
        };

        core.send_spawn_reply(&handle, SpawnResponse::Accepted { pid: pid.clone() })
            .expect("send spawn reply");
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
                    erly_node_substrate::MonitorDownTarget::Name {
                        name,
                        node: NodeName::parse("peer@127.0.0.1").expect("valid node name"),
                    },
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
    fn named_remote_monitor_down_clears_target_node_index() {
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
        // The peer has to be connected: `monitor_named` against an
        // unconnected node answers `noconnection` on the spot and records
        // nothing, so there would be no side entry to clear.
        let (peer_sender, _peer_rx) = sender(1, PeerDirection::Outbound);
        assert!(matches!(
            core.register_peer(peer.clone(), peer_sender),
            RegisterPeer::Inserted
        ));
        let name = Atom::known("some_service");
        let mref = core
            .monitor_named(watcher.clone(), name.clone(), peer.clone())
            .expect("monitor_named");

        assert_eq!(core.named_target_node.get(&mref), Some(&peer));
        core.deliver_inbound_monitor_down(
            MonitorTarget::Name(name),
            &watcher,
            mref.clone(),
            Term::Atom(Atom::known("normal")),
            &peer,
        );

        assert!(
            !core.named_target_node.contains_key(&mref),
            "completed monitor must not retain its target-node side entry"
        );
        assert!(
            !core.monitor_registry.contains_key(&mref),
            "completed monitor must leave the primary registry"
        );
        assert!(
            matches!(
                mailbox.try_recv().expect("try_recv"),
                Some(MailboxEvent::MonitorDown { ref_, .. }) if ref_ == mref
            ),
            "the cleanup must not suppress DOWN delivery"
        );
    }

    /// OTP's `monitor/2` BIF (`bif.c`, the `monitor` static function) creates
    /// the monitor, tries to install it at the target with
    /// `erts_proc_sig_send_monitor`, and when that fails -- the target is not
    /// a live process -- calls
    /// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`.
    /// A watcher therefore always learns a dead target is gone rather than
    /// waiting on a DOWN that can never come, and the node keeps no
    /// permanently unfireable registry row.
    #[test]
    fn monitor_of_never_subscribed_local_pid_fires_noproc() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        // Allocated but never subscribed: the node has no trace of it.
        let dead = core.local_pid();
        assert!(!core.is_process_alive(&dead), "sanity: never subscribed");
        assert!(!core.knows_local_pid(&dead), "sanity: no trace at all");

        let ref_ = core
            .monitor(watcher, MonitorTarget::Pid(dead.clone()))
            .expect("monitor returns a ref even for a dead target");

        match mailbox
            .try_recv()
            .expect("try_recv")
            .expect("noproc DOWN must already be queued, with no drive-loop turn")
        {
            MailboxEvent::MonitorDown {
                ref_: got_ref,
                target,
                reason,
            } => {
                assert_eq!(got_ref, ref_, "the DOWN carries the returned monitor ref");
                assert_eq!(
                    target,
                    erly_node_substrate::MonitorDownTarget::Pid(dead),
                    "a pid-target monitor reports the bare pid as the DOWN object"
                );
                assert_eq!(reason, Term::Atom(Atom::known("noproc")));
            }
            other => panic!("expected MonitorDown, got {other:?}"),
        }

        assert_eq!(
            core.monitor_registry_len(),
            0,
            "a noproc monitor records nothing; the registry must not grow"
        );
    }

    /// A local pid whose mailbox has been torn down is equally gone: same
    /// immediate `noproc`, same empty registry.
    #[test]
    fn monitor_of_terminated_local_pid_fires_noproc() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let target = core.local_pid();
        let _target_mb = core.mailbox_manager.subscribe(
            target.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        assert!(
            core.is_process_alive(&target),
            "sanity: alive once subscribed"
        );
        core.terminate_local(&target);
        assert!(
            !core.knows_local_pid(&target),
            "sanity: gone after terminate"
        );

        let ref_ = core
            .monitor(watcher, MonitorTarget::Pid(target))
            .expect("monitor returns a ref even for a dead target");

        assert!(
            matches!(
                mailbox.try_recv().expect("try_recv"),
                Some(MailboxEvent::MonitorDown { ref_: got, reason, .. })
                    if got == ref_ && reason == Term::Atom(Atom::known("noproc"))
            ),
            "a terminated local pid must produce an immediate noproc DOWN"
        );
        assert_eq!(
            core.monitor_registry_len(),
            0,
            "a noproc monitor records nothing; the registry must not grow"
        );
    }

    /// A mailbox-less local pid that the node still knows through a link (the
    /// erpc-hosted `SPAWN_REQUEST` shape) is a real process: it must NOT get a
    /// fabricated `noproc`. This is why `monitor` gates on `knows_local_pid`
    /// rather than the narrower `is_process_alive`.
    #[test]
    fn monitor_of_mailbox_less_but_linked_local_pid_records_the_monitor() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let hosted = core.local_pid();
        core.links.add(watcher.clone(), hosted.clone());
        assert!(!core.is_process_alive(&hosted), "sanity: no mailbox");
        assert!(core.knows_local_pid(&hosted), "sanity: known via its link");

        core.monitor(watcher, MonitorTarget::Pid(hosted))
            .expect("monitor a mailbox-less but known local pid");

        assert!(
            mailbox.try_recv().expect("try_recv").is_none(),
            "a live erpc-hosted pid must not produce a fabricated noproc"
        );
        assert_eq!(
            core.monitor_registry_len(),
            1,
            "the monitor is recorded and will fire when the pid's exit arrives"
        );
    }

    /// A pid on a node this core has never connected to must fire an
    /// immediate `noconnection` and record nothing.
    ///
    /// Nothing here connects on demand, and `on_peer_disconnect` is the only
    /// thing that turns a recorded remote monitor into `noconnection` -- so a
    /// row recorded for a peer that never connected can never fire, and the
    /// caller waits on the ref forever. OTP answers on the spot: `bif.c`'s
    /// `remote_process:` label runs `erts_dsig_prepare`, and on
    /// `ERTS_DSIG_PREP_NOT_ALIVE` / `ERTS_DSIG_PREP_NOT_CONNECTED` calls
    /// `erts_monitor_set_dead_dist` then
    /// `erts_proc_sig_send_monitor_down(..., am_noconnection)`.
    #[test]
    fn monitor_of_pid_on_unconnected_peer_fires_noconnection() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let stranger = Pid::new(node_name("nowhere@127.0.0.1").as_atom().clone(), 7, 0, 3);
        assert!(!core.is_local_pid(&stranger), "sanity: not ours");
        assert_eq!(core.peer_count(), 0, "sanity: no peer is connected");

        let ref_ = core
            .monitor(watcher, MonitorTarget::Pid(stranger.clone()))
            .expect("monitor returns a ref even for an unreachable target");

        match mailbox
            .try_recv()
            .expect("try_recv")
            .expect("noconnection DOWN must already be queued")
        {
            MailboxEvent::MonitorDown {
                ref_: got_ref,
                target,
                reason,
            } => {
                assert_eq!(got_ref, ref_);
                assert_eq!(
                    target,
                    erly_node_substrate::MonitorDownTarget::Pid(stranger),
                    "a pid-target monitor reports the bare pid as the DOWN object"
                );
                assert_eq!(reason, Term::Atom(Atom::known("noconnection")));
            }
            other => panic!("expected MonitorDown, got {other:?}"),
        }

        assert_eq!(
            core.monitor_registry_len(),
            0,
            "nothing could ever fire this row, so it must not be recorded"
        );
    }

    /// `{Name, Node}` against an unconnected node is the same case: OTP's
    /// tuple form falls through to the very same `remote_process:` label, so
    /// it answers `noconnection` too. The DOWN object carries the *target*
    /// node, not this one.
    #[test]
    fn monitor_named_on_unconnected_peer_fires_noconnection() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let peer = node_name("nowhere@127.0.0.1");
        let name = Atom::known("some_server");
        assert_eq!(core.peer_count(), 0, "sanity: no peer is connected");

        let ref_ = core
            .monitor_named(watcher, name.clone(), peer.clone())
            .expect("monitor_named returns a ref even for an unreachable node");

        match mailbox
            .try_recv()
            .expect("try_recv")
            .expect("noconnection DOWN must already be queued")
        {
            MailboxEvent::MonitorDown {
                ref_: got_ref,
                target,
                reason,
            } => {
                assert_eq!(got_ref, ref_);
                assert_eq!(
                    target,
                    erly_node_substrate::MonitorDownTarget::Name { name, node: peer },
                    "the DOWN object names the target node, not the local one"
                );
                assert_eq!(reason, Term::Atom(Atom::known("noconnection")));
            }
            other => panic!("expected MonitorDown, got {other:?}"),
        }

        assert_eq!(
            core.monitor_registry_len(),
            0,
            "nothing could ever fire this row, so it must not be recorded"
        );
    }

    /// A pid carrying this node's name with a stale creation must fire an
    /// immediate `noproc` and record nothing.
    ///
    /// OTP handles it explicitly: `monitor/2` sees an external pid whose dist
    /// entry is `erts_this_dist_entry` and calls
    /// `erts_proc_sig_send_monitor_down(NULL, target, &mdp->u.target,
    /// am_noproc)` without any wire traffic (`bif.c:802-816`). Without the
    /// special case the monitor falls to the remote branch, where our own node
    /// name is never a connected peer -- `send_to_peer_if_connected` is a
    /// silent `Ok`, and the recorded row can never fire.
    #[test]
    fn monitor_of_stale_creation_self_pid_fires_noproc() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let live = core.local_pid();
        let stale = Pid::new(live.node().clone(), live.id(), live.serial(), 99);
        assert!(
            !core.is_local_pid(&stale),
            "sanity: a different creation is not this incarnation"
        );

        let ref_ = core
            .monitor(watcher, MonitorTarget::Pid(stale.clone()))
            .expect("monitor returns a ref even for a stale-creation target");

        match mailbox
            .try_recv()
            .expect("try_recv")
            .expect("noproc DOWN must already be queued")
        {
            MailboxEvent::MonitorDown {
                ref_: got,
                target,
                reason,
            } => {
                assert_eq!(got, ref_, "the DOWN carries the returned monitor ref");
                assert_eq!(
                    target,
                    erly_node_substrate::MonitorDownTarget::Pid(stale),
                    "a pid-target monitor reports the bare pid as the DOWN object"
                );
                assert_eq!(reason, Term::Atom(Atom::known("noproc")));
            }
            other => panic!("expected MonitorDown, got {other:?}"),
        }

        assert_eq!(
            core.monitor_registry_len(),
            0,
            "a noproc monitor records nothing; the registry must not grow"
        );
    }

    /// `spawn_opt(Node, M, F, A, [link])` -- link requested, monitor NOT -- is
    /// the shape that used to leave an accepted local pid with no mailbox, no
    /// link and no monitor. Monitoring it then fabricated a `noproc` for a live
    /// process.
    ///
    /// OTP records the link on the SPAWNING side: `erts_parse_spawn_opts` turns
    /// the request's `link` option into `SPO_LINK`
    /// (`erl_process.c:12256-12259`) and `erl_create_process`'s `SPO_LINK`
    /// branch (`erl_process.c:13061-13069`) inserts a `ERTS_LNK_TYPE_DIST_PROC`
    /// link to `parent_id` before the reply goes out with
    /// `ERTS_DIST_SPAWN_FLAG_LINK` (`erl_process.c:13100-13106`).
    #[test]
    fn link_only_accepted_spawn_is_monitorable_without_a_fabricated_noproc() {
        let mut core = core();
        let watcher = core.local_pid();
        let mut mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );

        let handle = SpawnRequestHandle {
            peer: node_name("peer@127.0.0.1"),
            request_id: core.local_ref(),
            to: Pid::new(Atom::known("peer@127.0.0.1"), 7, 0, 2),
            // Link, deliberately without monitor: the gap this covers.
            link: true,
            monitor: false,
            stashed_at: Instant::now(),
        };

        // Accept with a bare local pid and NO mailbox -- the host-spawned
        // shape. No peer is connected, so the reply itself drops silently
        // (`send_to_peer_if_connected`); the accept-time bookkeeping still runs.
        let spawned = core.local_pid();
        core.send_spawn_reply(
            &handle,
            SpawnResponse::Accepted {
                pid: spawned.clone(),
            },
        )
        .expect("an absent peer is not an error on this path");

        assert!(!core.is_process_alive(&spawned), "sanity: no mailbox");
        assert_eq!(
            core.monitor_registry_len(),
            0,
            "sanity: the request carried no `monitor`, so no monitor was recorded"
        );
        assert!(
            core.knows_local_pid(&spawned),
            "the accept-time link is the node's only trace of this live process"
        );

        core.monitor(watcher, MonitorTarget::Pid(spawned))
            .expect("monitor the accepted pid");

        assert!(
            mailbox.try_recv().expect("try_recv").is_none(),
            "a live link-only spawned pid must not produce a fabricated noproc DOWN"
        );
        assert_eq!(
            core.monitor_registry_len(),
            1,
            "the monitor is recorded and fires when the pid's exit arrives"
        );
    }

    #[test]
    fn local_name_monitor_not_fired_by_unrelated_peer_disconnect() {
        // A local-name monitor (recorded via `monitor` with a bare
        // `MonitorTarget::Name`, no recorded target node) must NOT be fired
        // when an unrelated peer disconnects: it is not an outbound
        // named-remote monitor (case 2) and its `from` is local (not the peer,
        // so not inbound case 3). The monitor's target is a LOCAL resolved
        // pid, which is unaffected by a remote peer's lifecycle.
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
        // Register the name to a live local pid so `monitor` records the entry
        // (an unregistered name fires immediate noproc per OTP and is gone
        // before the disconnect can be exercised). `register_name` requires
        // the pid to be alive (subscribed), so subscribe first.
        let name = Atom::from_utf8(b"local_service").expect("valid atom");
        let target = core.local_pid();
        let _target_mb = core.mailbox_manager.subscribe(
            target.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        core.register_name(name.clone(), target)
            .expect("register name");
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

    #[test]
    fn peer_disconnect_removes_only_its_named_monitor_buckets() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let peer_atom = Atom::known("peer@127.0.0.1");
        let other_atom = Atom::known("other@127.0.0.1");
        let peer_watcher_a = Pid::new(peer_atom.clone(), 1, 0, 1);
        let peer_watcher_b = Pid::new(peer_atom.clone(), 2, 0, 1);
        let other_watcher = Pid::new(other_atom.clone(), 1, 0, 1);
        let target_a = core.local_pid();
        let target_b = core.local_pid();
        let target_other = core.local_pid();
        let ref_a = Ref::new(peer_atom.clone(), 1, &[1, 0, 0]).expect("valid ref");
        let ref_b = Ref::new(peer_atom, 1, &[2, 0, 0]).expect("valid ref");
        let ref_other = Ref::new(other_atom, 1, &[1, 0, 0]).expect("valid ref");

        core.record_name_targeted_monitor(
            ref_a.clone(),
            peer_watcher_a,
            Atom::known("service_a"),
            target_a,
        );
        core.record_name_targeted_monitor(
            ref_b.clone(),
            peer_watcher_b,
            Atom::known("service_b"),
            target_b,
        );
        core.record_name_targeted_monitor(
            ref_other.clone(),
            other_watcher,
            Atom::known("other_service"),
            target_other.clone(),
        );

        assert_eq!(core.name_targeted_by_pid.len(), 3);
        assert_eq!(core.name_target_pid_by_ref.len(), 3);

        core.on_peer_disconnect(&peer);

        assert!(!core.monitor_registry.contains_key(&ref_a));
        assert!(!core.monitor_registry.contains_key(&ref_b));
        assert_eq!(
            core.monitor_registry.get(&ref_other).map(|e| &e.target),
            Some(&MonitorTarget::Name(Atom::known("other_service")))
        );
        assert_eq!(core.name_targeted_by_pid.len(), 1);
        assert_eq!(
            core.name_targeted_by_pid.get(&target_other),
            Some(&vec![ref_other.clone()])
        );
        assert_eq!(core.name_target_pid_by_ref.len(), 1);
        assert_eq!(
            core.name_target_pid_by_ref.get(&ref_other),
            Some(&target_other)
        );
    }

    // -----------------------------------------------------------------------
    // New tests: link, reply_spawn_request, terminate_local
    // -----------------------------------------------------------------------

    #[test]
    fn link_non_trapping_death_cascades_killed_to_linked_local() {
        // Given two local pids with a link, when the first dies (non-trapping),
        // the second receives MailboxEvent::Killed.
        let mut core = core();
        let pid_a = core.local_pid();
        let pid_b = core.local_pid();
        let mut mailbox_a = core.mailbox_manager.subscribe(
            pid_a.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let mut mailbox_b = core.mailbox_manager.subscribe(
            pid_b.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        core.link(
            pid_a.clone(),
            erly_node_substrate::LinkTarget::LocalPid(pid_b.clone()),
        )
        .expect("link");

        let reason = Term::Atom(Atom::from_utf8(b"crash").expect("valid atom"));
        // Kill pid_a; should propagate Killed to pid_b.
        core.exit(pid_a.clone(), reason.clone()).expect("exit");

        // pid_a receives Killed.
        let ev_a = mailbox_a
            .try_recv()
            .expect("try_recv a")
            .expect("event for pid_a");
        assert!(
            matches!(ev_a, MailboxEvent::Killed { .. }),
            "pid_a expected Killed, got {ev_a:?}"
        );

        // pid_b should also receive Killed due to the link.
        let ev_b = mailbox_b
            .try_recv()
            .expect("try_recv b")
            .expect("event for pid_b");
        assert!(
            matches!(ev_b, MailboxEvent::Killed { .. }),
            "pid_b expected Killed via link propagation, got {ev_b:?}"
        );
    }

    #[test]
    fn link_normal_death_does_not_kill_non_trapping_linked_local() {
        // A non-trapping process linked to one that exits with reason `normal`
        // is NOT killed (erl_proc_sig_queue.c:4758-4762: a plain link-broken
        // `normal` does not set ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS). This is the
        // link counterpart of the inbound-exit `normal` rule.
        let mut core = core();
        let pid_a = core.local_pid();
        let pid_b = core.local_pid();
        let _mailbox_a = core.mailbox_manager.subscribe(
            pid_a.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let mut mailbox_b = core.mailbox_manager.subscribe(
            pid_b.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        core.link(
            pid_a.clone(),
            erly_node_substrate::LinkTarget::LocalPid(pid_b.clone()),
        )
        .expect("link");

        // terminate_local exits pid_a with reason `normal` and propagates links.
        core.terminate_local(&pid_a);

        assert!(
            mailbox_b.try_recv().expect("try_recv b").is_none(),
            "a non-trapping linked process must survive the linked process's `normal` exit"
        );
        assert!(
            core.mailbox_manager.contains(&pid_b),
            "pid_b must still be subscribed after a linked `normal` exit"
        );
    }

    #[test]
    fn link_trapping_linked_local_receives_exit_message() {
        // Given two linked pids where pid_b traps exits, when pid_a dies,
        // pid_b receives MailboxEvent::Exit (not Killed).
        let mut core = core();
        let pid_a = core.local_pid();
        let pid_b = core.local_pid();
        let _mailbox_a = core.mailbox_manager.subscribe(
            pid_a.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let mut mailbox_b = core.mailbox_manager.subscribe(
            pid_b.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: true, // trap_exit enabled
            },
        );
        core.link(
            pid_a.clone(),
            erly_node_substrate::LinkTarget::LocalPid(pid_b.clone()),
        )
        .expect("link");

        let reason = Term::Atom(Atom::from_utf8(b"crash").expect("valid atom"));
        core.exit(pid_a.clone(), reason.clone()).expect("exit");

        let ev_b = mailbox_b
            .try_recv()
            .expect("try_recv b")
            .expect("event for pid_b");
        assert!(
            matches!(ev_b, MailboxEvent::Exit { .. }),
            "trapping pid_b expected Exit signal, got {ev_b:?}"
        );
    }

    #[test]
    fn reply_spawn_request_after_stashed_request_dispatches_spawn_reply() {
        // Given a stashed SPAWN_REQUEST, reply_spawn_request dispatches
        // DistMessage::SpawnReply to the peer's outbound channel.
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");
        let (s, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), s),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let request_id = Ref::new(peer_atom.clone(), 1, &[2, 0, 0]).expect("valid ref");
        let to = Pid::new(peer_atom, 2, 0, 1);

        // Stash directly (mimics dispatch_spawn_request).
        core.pending_spawn_requests.insert(
            request_id.clone(),
            SpawnRequestHandle {
                peer: peer.clone(),
                request_id: request_id.clone(),
                to: to.clone(),
                link: false,
                monitor: false,
                stashed_at: Instant::now(),
            },
        );

        let local_atom = Atom::from_utf8(b"local@127.0.0.1").expect("valid atom");
        let spawned_pid = Pid::new(local_atom, 42, 0, 1);
        core.reply_spawn_request(
            &request_id,
            SpawnResponse::Accepted {
                pid: spawned_pid.clone(),
            },
        )
        .expect("reply_spawn_request");

        match rx.try_recv().expect("spawn reply present") {
            DistMessage::SpawnReply { result, .. } => {
                assert!(
                    matches!(result, SpawnResult::Spawned(p) if p == spawned_pid),
                    "expected Spawned(pid)"
                );
            }
            other => panic!("expected SpawnReply, got {other:?}"),
        }

        // The slot is consumed; a second reply is a no-op.
        assert!(
            core.pending_spawn_requests.is_empty(),
            "slot must be consumed after reply"
        );
    }

    #[test]
    fn spawn_defer_timeout_refuses_stale_request() {
        let mut core = NodeCore::new(
            node_name("local@127.0.0.1"),
            1,
            MailboxOverflowPolicy::Unbounded,
            Some(Duration::from_millis(20)),
            Arc::new(tokio::sync::Notify::new()),
        );
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::known("peer@127.0.0.1");
        let request_id = Ref::new(peer_atom.clone(), 1, &[3, 0, 0]).expect("valid ref");
        core.pending_spawn_requests.insert(
            request_id.clone(),
            SpawnRequestHandle {
                peer,
                request_id: request_id.clone(),
                to: Pid::new(peer_atom, 3, 0, 1),
                link: true,
                monitor: true,
                stashed_at: Instant::now() - Duration::from_millis(21),
            },
        );

        core.sweep_stale_spawn_requests_if_due();

        assert!(core.pending_spawn_requests.is_empty());
        match rx.try_recv().expect("stale request refused") {
            DistMessage::SpawnReply {
                request_id: actual,
                flags,
                result,
                ..
            } => {
                assert_eq!(actual, request_id);
                assert!(!flags.link_setup);
                assert!(!flags.monitor_setup);
                assert!(
                    matches!(result, SpawnResult::Error(reason) if reason.as_str() == "system_limit")
                );
            }
            other => panic!("expected SpawnReply, got {other:?}"),
        }
    }

    #[test]
    fn spawn_defer_timeout_keeps_fresh_request() {
        let mut core = NodeCore::new(
            node_name("local@127.0.0.1"),
            1,
            MailboxOverflowPolicy::Unbounded,
            Some(Duration::from_secs(1)),
            Arc::new(tokio::sync::Notify::new()),
        );
        let peer = node_name("peer@127.0.0.1");
        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));
        let peer_atom = Atom::known("peer@127.0.0.1");
        let request_id = Ref::new(peer_atom.clone(), 1, &[4, 0, 0]).expect("valid ref");
        core.pending_spawn_requests.insert(
            request_id.clone(),
            SpawnRequestHandle {
                peer,
                request_id,
                to: Pid::new(peer_atom, 4, 0, 1),
                link: false,
                monitor: false,
                stashed_at: Instant::now(),
            },
        );

        core.sweep_stale_spawn_requests_if_due();

        assert_eq!(core.pending_spawn_requests.len(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn terminate_local_unsubscribes_mailbox_and_fires_monitor_down() {
        // terminate_local must unsubscribe the mailbox slot and fire MonitorDown
        // to any watchers.
        let mut core = core();
        let pid = core.local_pid();
        let watcher = core.local_pid();

        let _mailbox = core.mailbox_manager.subscribe(
            pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let mut watcher_mailbox = core.mailbox_manager.subscribe(
            watcher.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        core.monitor(watcher.clone(), MonitorTarget::Pid(pid.clone()))
            .expect("monitor");

        core.terminate_local(&pid);

        // Mailbox slot must be gone.
        assert!(
            !core.mailbox_manager.contains(&pid),
            "mailbox slot must be unsubscribed after terminate_local"
        );

        // Watcher must have received MonitorDown.
        let ev = watcher_mailbox
            .try_recv()
            .expect("try_recv watcher")
            .expect("MonitorDown event");
        assert!(
            matches!(ev, MailboxEvent::MonitorDown { .. }),
            "watcher expected MonitorDown, got {ev:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Dflag-aware link-EXIT outbound
    // -----------------------------------------------------------------------
    //
    // When a local linked pid exits, send_remote_link_exit must pick
    // DistMessage::PayloadExit (op 24) for peers that negotiated
    // DFlag::ExitPayload, and plain DistMessage::Exit (op 3) for those
    // that did not. Mirrors send_remote_monitor_down's dflag dispatch.

    /// F-DFLAG-LINK-1 (tokio): peer with DFlag::ExitPayload set receives
    /// DistMessage::PayloadExit (op 24) on a linked local-pid exit.
    #[test]
    fn link_exit_outbound_uses_payload_exit_when_dflag_set() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        // Sender with ExitPayload set (DFlags::default() already includes it).
        let (s, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(
            s.dflags.contains(DFlag::ExitPayload),
            "default dflags must include ExitPayload"
        );
        assert!(matches!(
            core.register_peer(peer.clone(), s),
            RegisterPeer::Inserted
        ));

        // Local pid linked to a remote pid on `peer`.
        let local_pid = core.local_pid();
        let _mailbox = core.mailbox_manager.subscribe(
            local_pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let remote_pid = Pid::new(peer_atom, 77, 0, 1);
        core.link(
            local_pid.clone(),
            erly_node_substrate::LinkTarget::RemotePid(remote_pid.clone()),
        )
        .expect("link");

        let reason = Term::Atom(Atom::from_utf8(b"crash").expect("valid atom"));
        core.exit(local_pid.clone(), reason.clone()).expect("exit");

        // Drain the Link wire-send (queued by core.link above) before
        // checking the exit signal. The outbound Link is new behaviour;
        // these tests focus on the exit-signal variant, not the Link.
        let first = rx.try_recv().expect("outbound message queued");
        assert!(
            matches!(&first, DistMessage::Link { .. }),
            "first message must be the outbound Link; got {first:?}"
        );

        match rx.try_recv().expect("outbound exit message queued") {
            DistMessage::PayloadExit {
                from,
                to,
                reason: r,
                ..
            } if from == local_pid && to == remote_pid => {
                assert_eq!(r, reason);
            }
            DistMessage::Exit { .. } => {
                panic!("expected PayloadExit (op 24) for ExitPayload peer; got plain Exit (op 3)")
            }
            other => panic!("expected PayloadExit, got {other:?}"),
        }
    }

    /// F-DFLAG-LINK-2 (tokio): peer WITHOUT DFlag::ExitPayload receives plain
    /// DistMessage::Exit (op 3) on a linked local-pid exit.
    #[test]
    fn link_exit_outbound_uses_plain_exit_when_dflag_unset() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        // Sender with ExitPayload cleared.
        let (mut s, mut rx) = sender(1, PeerDirection::Inbound);
        s.dflags = DFlags::default().clear(DFlag::ExitPayload);
        assert!(matches!(
            core.register_peer(peer.clone(), s),
            RegisterPeer::Inserted
        ));

        let local_pid = core.local_pid();
        let _mailbox = core.mailbox_manager.subscribe(
            local_pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let peer_atom = Atom::from_utf8(b"peer@127.0.0.1").expect("valid atom");
        let remote_pid = Pid::new(peer_atom, 77, 0, 1);
        core.link(
            local_pid.clone(),
            erly_node_substrate::LinkTarget::RemotePid(remote_pid.clone()),
        )
        .expect("link");

        let reason = Term::Atom(Atom::from_utf8(b"crash").expect("valid atom"));
        core.exit(local_pid.clone(), reason.clone()).expect("exit");

        // Drain the Link wire-send before checking the exit signal.
        let first = rx.try_recv().expect("outbound message queued");
        assert!(
            matches!(&first, DistMessage::Link { .. }),
            "first message must be the outbound Link; got {first:?}"
        );

        match rx.try_recv().expect("outbound exit message queued") {
            DistMessage::Exit {
                from,
                to,
                reason: r,
                ..
            } if from == local_pid && to == remote_pid => {
                assert_eq!(r, reason);
            }
            DistMessage::PayloadExit { .. } => panic!(
                "expected plain Exit (op 3) for non-ExitPayload peer; got PayloadExit (op 24)"
            ),
            other => panic!("expected Exit, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Dflag-aware direct EXIT2 outbound
    // -----------------------------------------------------------------------
    //
    // When `exit/2` targets a remote pid directly (the EXIT2 family, distinct
    // from the link-death EXIT family above), the signal must use
    // DistMessage::PayloadExit2 (op 26) for peers that negotiated
    // DFlag::ExitPayload, and plain DistMessage::Exit2 (op 8) for those that
    // did not. Mirrors erly-node-blocking::NodeCore::exit and OTP
    // erts_dsig_send_exit2 (dist.c:1786-1802).

    /// F-DFLAG-EXIT2-1 (tokio): peer with DFlag::ExitPayload set receives
    /// DistMessage::PayloadExit2 (op 26) on a direct `exit` to a remote pid.
    #[test]
    fn direct_exit_to_remote_uses_payload_exit2_when_dflag_set() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(
            sender.dflags.contains(DFlag::ExitPayload),
            "default dflags must include ExitPayload"
        );
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::known("peer@127.0.0.1");
        let remote_pid = Pid::new(peer_atom, 77, 0, 1);
        let reason = Term::Atom(Atom::known("crash"));
        core.exit(remote_pid.clone(), reason.clone()).expect("exit");

        let expected_from = Pid::new(Atom::known("local@127.0.0.1"), 0, 0, 1);
        match rx.try_recv().expect("outbound exit2 queued") {
            DistMessage::PayloadExit2 {
                from,
                to,
                reason: r,
                ..
            } if from == expected_from && to == remote_pid => {
                assert_eq!(r, reason);
            }
            DistMessage::Exit2 { .. } => {
                panic!("expected PayloadExit2 (op 26) for ExitPayload peer; got plain Exit2 (op 8)")
            }
            other => panic!("expected PayloadExit2, got {other:?}"),
        }
    }

    /// F-DFLAG-EXIT2-2 (tokio): peer WITHOUT DFlag::ExitPayload receives plain
    /// DistMessage::Exit2 (op 8) on a direct `exit` to a remote pid.
    #[test]
    fn direct_exit_to_remote_uses_plain_exit2_when_dflag_unset() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        let (mut sender, mut rx) = sender(1, PeerDirection::Inbound);
        sender.dflags = DFlags::default().clear(DFlag::ExitPayload);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        let peer_atom = Atom::known("peer@127.0.0.1");
        let remote_pid = Pid::new(peer_atom, 77, 0, 1);
        let reason = Term::Atom(Atom::known("crash"));
        core.exit(remote_pid.clone(), reason.clone()).expect("exit");

        let expected_from = Pid::new(Atom::known("local@127.0.0.1"), 0, 0, 1);
        match rx.try_recv().expect("outbound exit2 queued") {
            DistMessage::Exit2 {
                from,
                to,
                reason: r,
                ..
            } if from == expected_from && to == remote_pid => {
                assert_eq!(r, reason);
            }
            DistMessage::PayloadExit2 { .. } => panic!(
                "expected plain Exit2 (op 8) for non-ExitPayload peer; got PayloadExit2 (op 26)"
            ),
            other => panic!("expected Exit2, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Dflag-aware noproc EXIT on inbound DOP_LINK to a dead local pid
    // -----------------------------------------------------------------------
    //
    // OTP answers a DOP_LINK naming a dead local process with
    // erts_dsig_send_exit(&ctx, to, from, am_noproc) (dist.c:2269), and that
    // helper is dflag-aware like the rest of the EXIT family
    // (dist.c:1771-1784). The reply must therefore be PayloadExit (op 24) for
    // an ExitPayload peer and plain Exit (op 3) otherwise.

    /// F-DFLAG-NOPROC-1 (tokio): peer with DFlag::ExitPayload set receives
    /// DistMessage::PayloadExit (op 24) when it links to a dead local pid.
    #[test]
    fn inbound_link_to_dead_pid_uses_payload_exit_when_dflag_set() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        let (sender, mut rx) = sender(1, PeerDirection::Inbound);
        assert!(
            sender.dflags.contains(DFlag::ExitPayload),
            "default dflags must include ExitPayload"
        );
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        // A local pid that was never subscribed: dead from the node's view.
        let dead_local = core.local_pid();
        let remote = Pid::new(Atom::known("peer@127.0.0.1"), 77, 0, 1);
        core.record_inbound_link(remote.clone(), dead_local.clone(), &peer);

        match rx.try_recv().expect("noproc EXIT queued") {
            DistMessage::PayloadExit {
                from, to, reason, ..
            } => {
                assert_eq!(from, dead_local);
                assert_eq!(to, remote);
                assert_eq!(reason, Term::Atom(Atom::known("noproc")));
            }
            DistMessage::Exit { .. } => {
                panic!("expected PayloadExit (op 24) for ExitPayload peer; got plain Exit (op 3)")
            }
            other => panic!("expected PayloadExit, got {other:?}"),
        }
    }

    /// F-DFLAG-NOPROC-2 (tokio): peer WITHOUT DFlag::ExitPayload receives plain
    /// DistMessage::Exit (op 3) when it links to a dead local pid.
    #[test]
    fn inbound_link_to_dead_pid_uses_plain_exit_when_dflag_unset() {
        let mut core = core();
        let peer = node_name("peer@127.0.0.1");

        let (mut sender, mut rx) = sender(1, PeerDirection::Inbound);
        sender.dflags = DFlags::default().clear(DFlag::ExitPayload);
        assert!(matches!(
            core.register_peer(peer.clone(), sender),
            RegisterPeer::Inserted
        ));

        let dead_local = core.local_pid();
        let remote = Pid::new(Atom::known("peer@127.0.0.1"), 77, 0, 1);
        core.record_inbound_link(remote.clone(), dead_local.clone(), &peer);

        match rx.try_recv().expect("noproc EXIT queued") {
            DistMessage::Exit {
                from, to, reason, ..
            } => {
                assert_eq!(from, dead_local);
                assert_eq!(to, remote);
                assert_eq!(reason, Term::Atom(Atom::known("noproc")));
            }
            DistMessage::PayloadExit { .. } => panic!(
                "expected plain Exit (op 3) for non-ExitPayload peer; got PayloadExit (op 24)"
            ),
            other => panic!("expected Exit, got {other:?}"),
        }
    }
}
