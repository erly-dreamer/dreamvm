//! [`PgHost`]: the main async pg scope participant type.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, MonitorTarget, Node,
    SendTarget,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::error::PgHostError;
use crate::protocol::{self, GroupDelta, PeerMessage, PeerVersion};

/// Local state for a single group.
#[derive(Default)]
struct GroupEntry {
    /// Member pids (with duplicates; OTP multi-join semantics).
    members: Vec<Pid>,
}

/// What we know about one peer pg scope process on another node.
///
/// Mirrors OTP `data_publisher`'s per-peer entry
/// `#{pid() => {reference(), version(), local_data()}}`
/// (`data_publisher.erl` line 78): the monitor ref, the negotiated version,
/// and the peer's last-known local membership snapshot.
struct PeerState {
    /// The node the peer scope process runs on.
    node: NodeName,
    /// The monitor ref watching the peer node for disconnect.
    monitor_ref: Ref,
    /// The peer's negotiated protocol version.
    version: PeerVersion,
    /// The peer's last-known local membership: group -> member pids.
    last_local: HashMap<Term, Vec<Pid>>,
}

/// What a subscription is watching.
///
/// Mirrors OTP `data_publisher`'s subscription kinds: `scope` (all groups
/// in the scope) and `{group, Group}` (one specific group)
/// (`pg.erl::monitor_scope/1`, `pg.erl::monitor/2`).
enum SubscriptionKind {
    /// Watches every group in the scope.
    Scope,
    /// Watches a single group.
    Group(Term),
}

/// A membership-change subscription registered via [`PgHost::monitor_scope`]
/// or [`PgHost::monitor`].
struct Subscription {
    /// Whether this watches the whole scope or one group.
    kind: SubscriptionKind,
    /// The pid that receives `{Ref, join|leave, Group, Pids}` notifications.
    subscriber: Pid,
}

/// A local pg scope participant hosted by a tokio [`Node`].
///
/// `PgHost` tracks process-group memberships on the local node, monitors
/// member pids via `Node::monitor`, and automatically removes a pid from
/// all its groups when the pid exits without an explicit `leave` call.
///
/// # Group keys
///
/// OTP defines `group() :: term()` (`pg.erl:168`). Any `Term` value may
/// serve as a group key: atoms, tuples (`{node, Role}` is a common
/// pattern), integers, pids, and so on. `erly_etf::Term` derives
/// `Hash + Eq`, so it is directly usable as a `HashMap` key.
///
/// # Cross-node peer broadcast
///
/// `PgHost` implements the full OTP `pg` scope protocol. After
/// [`PgHost::enable_peer_broadcast`] it registers under the scope name,
/// discovers connected peers, replies to inbound `discover` with its local
/// snapshot, broadcasts join/leave deltas to peered scopes, maintains a
/// per-node remote membership view, and removes a departed peer's members on
/// disconnect. Both the OTP-29 `data_publisher` wire form (version 1) and the
/// OTP 23-28 legacy form (version 0) are supported, negotiated per peer.
/// See `docs/crates/erly-pg-host-tokio.md` for the protocol design.
///
/// # Drive loop integration
///
/// `PgHost` does not own a task. The consumer drives it by calling
/// [`PgHost::handle_mailbox_event`] from their async loop:
///
/// ```ignore
/// loop {
///     let event = pg_host.mailbox().recv().await.expect("mailbox alive");
///     pg_host.handle_mailbox_event(event, &node).await?;
/// }
/// ```
pub struct PgHost {
    /// The scope name.
    pub(crate) scope: Atom,
    /// The host's own local pid (used as the `from` in monitor calls).
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the host's self pid.
    pub(crate) mailbox: AsyncMailbox,
    /// Per-group membership state. OTP `group() :: term()` (pg.erl:168).
    groups: HashMap<Term, GroupEntry>,
    /// Monitor ref -> pid (for MonitorDown dispatch).
    monitor_map: HashMap<Ref, Pid>,
    /// Pid -> monitor ref (deduplication; reuse existing monitor across multi-join).
    pid_to_ref: HashMap<Pid, Ref>,
    /// Membership-change subscriptions keyed on a locally-allocated `Ref`.
    /// OTP `pg`'s `data_publisher` subscription table (`pg.erl::notify/4`).
    subscriptions: HashMap<Ref, Subscription>,
    /// Per-peer protocol state: peer scope pid -> what we know about it.
    /// OTP `data_publisher`'s `peers` map (`data_publisher.erl` line 78).
    peers: HashMap<Pid, PeerState>,
    /// Reverse index: peer node name -> peer scope pid, so a node-down
    /// `MonitorDown` (keyed on node) can find the peer to remove.
    peer_node_to_pid: HashMap<NodeName, Pid>,
    /// Peer-node monitor ref -> peer node name. Lets `handle_mailbox_event`
    /// tell a peer-node `MonitorDown` apart from a member-pid one.
    peer_monitor_refs: HashMap<Ref, NodeName>,
    /// Remote membership view: group -> (peer scope pid -> member pids).
    /// The cluster overlay OTP keeps in its ETS `global_view` table; here it
    /// is partitioned by peer so a single peer's disconnect removes exactly
    /// its contribution (`data_publisher.erl::update_global_view_and_notify`
    /// non-local branch, lines 518-526).
    remote: HashMap<Term, HashMap<Pid, Vec<Pid>>>,
}

impl PgHost {
    /// Create a new `PgHost` for the given `scope_name` using `node` as its
    /// substrate.
    ///
    /// Allocates a local pid for the host and subscribes a mailbox so that
    /// `MonitorDown` events are delivered when monitored member pids exit.
    ///
    /// # Parameters
    ///
    /// - `node`: the async node to host the pg scope in.
    /// - `scope_name`: the scope atom (use `pg` for the OTP default scope).
    pub async fn with_node(node: &Node, scope_name: Atom) -> Self {
        let (self_pid, mailbox) = node
            .spawn_local(MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            })
            .await;
        Self {
            scope: scope_name,
            self_pid,
            mailbox,
            groups: HashMap::new(),
            monitor_map: HashMap::new(),
            pid_to_ref: HashMap::new(),
            subscriptions: HashMap::new(),
            peers: HashMap::new(),
            peer_node_to_pid: HashMap::new(),
            peer_monitor_refs: HashMap::new(),
            remote: HashMap::new(),
        }
    }

    /// Return the scope name.
    pub fn scope(&self) -> &Atom {
        &self.scope
    }

    /// Return the host's own local pid.
    ///
    /// This is the pid embedded as `Peer` in the host's outbound `discover` /
    /// `local_data` / `update` terms (`data_publisher.erl` sends from the scope
    /// process's own pid). A consumer re-emitting those captured sends over its
    /// own transport (see `erly_node_tokio::Node::enable_outbound_capture`) uses
    /// it as the `DOP_REG_SEND` sender so the wire `from` matches OTP.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Return a reference to the host's mailbox.
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        &mut self.mailbox
    }

    /// Subscribe `subscriber` to membership changes across the entire scope
    /// and return the current membership snapshot.
    ///
    /// Returns a fresh `Ref` and a snapshot of every non-empty group's
    /// members, taken atomically with the subscription. After this call,
    /// `subscriber` receives `{Ref, join, Group, Pids}` when pids join any
    /// group and `{Ref, leave, Group, Pids}` when pids leave, as an
    /// `erly_etf::Term` tuple delivered to its mailbox.
    ///
    /// The snapshot and subscription are recorded under the same lock-step:
    /// no membership change can slip between the snapshot and the first
    /// notification.
    ///
    /// Reference: `pg.erl::monitor_scope/1` (OTP 25.1+); subscription kind
    /// `scope` in `data_publisher`.
    pub async fn monitor_scope(
        &mut self,
        node: &Node,
        subscriber: Pid,
    ) -> (Ref, Vec<(Term, Vec<Pid>)>) {
        let ref_ = node.local_ref().await;
        let snapshot: Vec<(Term, Vec<Pid>)> = self
            .groups
            .iter()
            .map(|(g, entry)| (g.clone(), entry.members.clone()))
            .collect();
        self.subscriptions.insert(
            ref_.clone(),
            Subscription {
                kind: SubscriptionKind::Scope,
                subscriber,
            },
        );
        (ref_, snapshot)
    }

    /// Subscribe `subscriber` to membership changes for a single `group` and
    /// return that group's current members.
    ///
    /// Returns a fresh `Ref` and the group's current member pids (empty for
    /// an unknown group). After this call, `subscriber` receives
    /// `{Ref, join, Group, Pids}` / `{Ref, leave, Group, Pids}` for that
    /// group only, as an `erly_etf::Term` tuple delivered to its mailbox.
    ///
    /// Reference: `pg.erl::monitor/2` (OTP 25.1+); subscription kind
    /// `{group, Group}` in `data_publisher`.
    pub async fn monitor(&mut self, node: &Node, group: Term, subscriber: Pid) -> (Ref, Vec<Pid>) {
        let ref_ = node.local_ref().await;
        let members = self.get_local_members(&group);
        self.subscriptions.insert(
            ref_.clone(),
            Subscription {
                kind: SubscriptionKind::Group(group),
                subscriber,
            },
        );
        (ref_, members)
    }

    /// Unsubscribe the subscription identified by `ref_`.
    ///
    /// Returns `true` if a subscription was removed, `false` if `ref_` was
    /// unknown (mirroring OTP `pg:demonitor/2` returning `ok | false`).
    /// After this call no further notifications are sent for `ref_`.
    ///
    /// # Flush contract
    ///
    /// OTP's `pg:demonitor/2` also flushes any already-queued
    /// `{Ref, join|leave, Group, Pids}` messages from the *calling
    /// process's* mailbox (`pg.erl::demonitor/2`, `flush/1`). In this host
    /// the subscriber owns its own [`AsyncMailbox`], which is an MPSC
    /// channel the host cannot selectively rewrite. The contract here is
    /// therefore: `demonitor` stops future notifications; the subscriber
    /// drains any in-flight `{Ref, ...}` messages from its own mailbox.
    /// This is the faithful split given the ownership model -- the host
    /// never holds the subscriber's mailbox.
    pub async fn demonitor(&mut self, node: &Node, ref_: Ref) -> bool {
        let _ = node;
        self.subscriptions.remove(&ref_).is_some()
    }

    // -----------------------------------------------------------------------
    // Peer-broadcast protocol (cross-node sync)
    // -----------------------------------------------------------------------

    /// Register this scope under the scope atom and broadcast `discover` to
    /// every currently-connected peer, joining the cross-node overlay.
    ///
    /// This is the cross-node counterpart to OTP `data_publisher:start_link`,
    /// which registers the scope gen_server under the scope name
    /// (`data_publisher.erl::start_link/3` line 145) and, on init, broadcasts
    /// `{discover, self(), Version}` to `{Scope, Node}` for every node in the
    /// cluster (`data_publisher.erl::init/1` line 173).
    ///
    /// Call once after [`PgHost::with_node`] to make the host a real scope
    /// participant. A local-only host that never calls this stays a
    /// single-node participant (`get_members` == `get_local_members`).
    ///
    /// Registration uses the scope atom as the registered name so peers'
    /// `{Scope, Node}` sends reach this host's mailbox.
    pub async fn enable_peer_broadcast(&mut self, node: &Node) -> Result<(), PgHostError> {
        node.register_name(self.scope.clone(), self.self_pid.clone())
            .await?;
        for peer_node in node.peers().await {
            self.send_discover_to_node(node, &peer_node).await?;
        }
        Ok(())
    }

    /// Handle a peer node connecting: send it a `discover` probe.
    ///
    /// Drive this from the consumer's [`NodeEvent::PeerConnected`] handling.
    /// Mirrors OTP `data_publisher`'s `{nodeup, Node}` handler, which sends
    /// `{discover, self(), Version}` to `{Scope, Node}`
    /// (`data_publisher.erl` line 257).
    ///
    /// [`NodeEvent::PeerConnected`]: erly_node_tokio::NodeEvent::PeerConnected
    pub async fn handle_peer_connected(
        &mut self,
        node: &Node,
        peer_node: &NodeName,
    ) -> Result<(), PgHostError> {
        self.send_discover_to_node(node, peer_node).await
    }

    /// Handle a peer node disconnecting: drop that peer and remove every
    /// member it contributed from the remote view.
    ///
    /// OTP drives this from the `{'DOWN', peer}` monitor on the peer scope
    /// process, diffing the peer's last-known local data against empty and
    /// applying the resulting removals to the global view
    /// (`data_publisher.erl::handle_info({{'DOWN', peer},...})` lines
    /// 263-274). In `erly-node-tokio` Mode A a node-name monitor fires on
    /// nodedown, which is also when the peer scope process dies, so this is
    /// the faithful disconnect trigger.
    ///
    /// Drive this either from the consumer's [`NodeEvent::PeerDisconnected`]
    /// handling, or implicitly via the node-name `MonitorDown` delivered to
    /// the host's own mailbox (see [`PgHost::handle_mailbox_event`]).
    ///
    /// [`NodeEvent::PeerDisconnected`]: erly_node_tokio::NodeEvent::PeerDisconnected
    pub async fn handle_peer_disconnected(&mut self, node: &Node, peer_node: &NodeName) {
        let peer_pid = match self.peer_node_to_pid.remove(peer_node) {
            Some(p) => p,
            None => return,
        };
        self.drop_peer(node, &peer_pid).await;
    }

    /// Feed an inbound protocol term (delivered as `MailboxEvent::Message`)
    /// through the peer-broadcast state machine.
    ///
    /// Returns `true` if the term was a recognised pg protocol message and
    /// was handled, `false` if it was not a protocol message (the caller may
    /// then treat it as an ordinary application message). Unrecognised terms
    /// are dropped by OTP's `data_publisher` catch-all
    /// (`data_publisher.erl` line 275).
    pub async fn handle_peer_message(
        &mut self,
        term: &Term,
        node: &Node,
    ) -> Result<bool, PgHostError> {
        let msg = match protocol::decode_peer_message(term) {
            Some(m) => m,
            None => return Ok(false),
        };
        match msg {
            PeerMessage::Discover { peer, version } => {
                self.on_discover(node, peer, version).await?;
            }
            PeerMessage::LocalData {
                peer,
                version,
                local,
            } => {
                self.on_local_data(node, peer, version, local).await?;
            }
            PeerMessage::Update { peer, deltas } => {
                self.on_update(node, peer, deltas).await;
            }
        }
        Ok(true)
    }

    /// Join `pid` to `group`.
    ///
    /// The pid must be local to this node. Returns `Err(PgHostError::PidNotLocal)`
    /// if the pid's node does not match our node name.
    ///
    /// A pid may join the same group multiple times; `leave` must be called
    /// the same number of times to fully remove it from the group.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    ///
    /// Reference: `pg.erl::join/3` lines 236-241.
    pub async fn join(&mut self, node: &Node, group: Term, pid: Pid) -> Result<(), PgHostError> {
        self.ensure_local(node, &pid).await?;
        self.ensure_monitored(node, pid.clone()).await?;
        self.groups
            .entry(group.clone())
            .or_default()
            .members
            .push(pid.clone());
        self.notify(node, &group, std::slice::from_ref(&pid), &[])
            .await;
        self.broadcast_update(
            node,
            &[GroupDelta {
                group,
                add: vec![pid],
                remove: vec![],
            }],
        )
        .await;
        Ok(())
    }

    /// Join multiple pids to `group` in a single call.
    ///
    /// All pids must be local. If any pid is not local, returns
    /// `Err(PgHostError::PidNotLocal)` without modifying state.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    ///
    /// Reference: `pg.erl::join/3` with a list argument.
    pub async fn join_many(
        &mut self,
        node: &Node,
        group: Term,
        pids: Vec<Pid>,
    ) -> Result<(), PgHostError> {
        for pid in &pids {
            self.ensure_local(node, pid).await?;
        }
        for pid in &pids {
            self.ensure_monitored(node, pid.clone()).await?;
            self.groups
                .entry(group.clone())
                .or_default()
                .members
                .push(pid.clone());
        }
        // OTP's pg:join/3 with a list issues a single data_publisher:update
        // carrying the full add set (pg.erl::join/3 lines 236-241), so we
        // notify once with all added pids rather than per-pid, and broadcast
        // a single delta to peers.
        self.notify(node, &group, &pids, &[]).await;
        self.broadcast_update(
            node,
            &[GroupDelta {
                group,
                add: pids,
                remove: vec![],
            }],
        )
        .await;
        Ok(())
    }

    /// Remove one occurrence of `pid` from `group`.
    ///
    /// Returns `Err(PgHostError::NotJoined)` if `pid` is not a member.
    /// Removes the monitor when the pid has no remaining group memberships.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    ///
    /// Reference: `pg.erl::leave/3` lines 259-268.
    pub async fn leave(&mut self, node: &Node, group: &Term, pid: &Pid) -> Result<(), PgHostError> {
        self.ensure_local(node, pid).await?;

        let entry = self
            .groups
            .get_mut(group)
            .ok_or_else(|| PgHostError::NotJoined {
                group: group.clone(),
            })?;

        let pos =
            entry
                .members
                .iter()
                .position(|p| p == pid)
                .ok_or_else(|| PgHostError::NotJoined {
                    group: group.clone(),
                })?;
        entry.members.remove(pos);

        if entry.members.is_empty() {
            self.groups.remove(group);
        }

        let still_member = self
            .groups
            .values()
            .any(|e| e.members.iter().any(|p| p == pid));
        if !still_member {
            self.remove_monitor(node, pid).await;
        }

        self.notify(node, group, &[], std::slice::from_ref(pid))
            .await;
        self.broadcast_update(
            node,
            &[GroupDelta {
                group: group.clone(),
                add: vec![],
                remove: vec![pid.clone()],
            }],
        )
        .await;

        Ok(())
    }

    /// Remove multiple pids from `group` in a single call.
    ///
    /// Validates locality for ALL pids before mutating any state; a
    /// non-local pid anywhere in the list leaves no pids removed. Mirrors
    /// OTP `pg:leave/3` which calls `ensure_local(PidOrPids)` over the
    /// full list before the single `data_publisher:update`
    /// (`pg.erl::leave/3` lines 259-268, `ensure_local/1` lines 660-672).
    ///
    /// Returns `Err(PgHostError::NotJoined)` only when none of the pids
    /// were removed (matching OTP `pg:leave/3` list-path semantics).
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    pub async fn leave_many(
        &mut self,
        node: &Node,
        group: &Term,
        pids: &[Pid],
    ) -> Result<(), PgHostError> {
        // Validate ALL pids before touching state (OTP atomicity).
        for pid in pids {
            self.ensure_local(node, pid).await?;
        }
        let mut any_removed = false;
        for pid in pids {
            if self.leave(node, group, pid).await.is_ok() {
                any_removed = true;
            }
        }
        if !any_removed {
            return Err(PgHostError::NotJoined {
                group: group.clone(),
            });
        }
        Ok(())
    }

    /// Return all known groups in this scope: local groups unioned with the
    /// remote overlay's groups (deduplicated). OTP `which_groups/1` reflects
    /// the global table, which includes remote-only groups inserted by the
    /// non-local update branch -- so a group that exists only on a peer must
    /// appear here, matching the overlay that `get_members` already merges.
    /// Both `groups` and `remote` prune empty groups (local `retain`; remote
    /// `remove` when a group's last contribution leaves), so their key sets
    /// are exactly the groups with members.
    ///
    /// Reference: `pg.erl::which_groups/1` lines 410-412; the remote-only
    /// rows from the non-local update branch, `pg.erl` lines 543-552.
    pub fn which_groups(&self) -> Vec<Term> {
        let mut seen: std::collections::HashSet<&Term> =
            std::collections::HashSet::with_capacity(self.groups.len() + self.remote.len());
        let mut out = Vec::new();
        for group in self.groups.keys().chain(self.remote.keys()) {
            if seen.insert(group) {
                out.push(group.clone());
            }
        }
        out
    }

    /// Return the local members of `group`.
    ///
    /// Returns an empty list for an unknown group.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    ///
    /// Reference: `pg.erl::get_local_members/2` lines 380-398.
    pub fn get_local_members(&self, group: &Term) -> Vec<Pid> {
        match self.groups.get(group) {
            Some(entry) => entry.members.clone(),
            None => vec![],
        }
    }

    /// Return all members of `group` across the overlay: local members plus
    /// every connected peer's contribution.
    ///
    /// OTP keeps the merged "all members" set per group in the scope's ETS
    /// `global_view` table; `get_members` returns it
    /// (`pg.erl::get_members/2` lines 357-375,
    /// `data_publisher.erl::update_global_view_and_notify` maintains it).
    /// Here the local members are concatenated with the per-peer remote view.
    /// Order is unspecified, matching OTP (`pg.erl` "no specific order").
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    pub fn get_members(&self, group: &Term) -> Vec<Pid> {
        let mut all = self.get_local_members(group);
        if let Some(per_peer) = self.remote.get(group) {
            for pids in per_peer.values() {
                all.extend(pids.iter().cloned());
            }
        }
        all
    }

    /// Return the connected peer scope pids in the overlay.
    ///
    /// Empty until [`PgHost::enable_peer_broadcast`] is called and at least
    /// one peer has completed the discover exchange.
    pub fn peers(&self) -> Vec<Pid> {
        self.peers.keys().cloned().collect()
    }

    /// Process a single mailbox event from the host's own mailbox.
    ///
    /// Handles:
    /// - `Message(Term)` carrying an inbound pg protocol message
    ///   (`discover` / `local_data` / `update` and their v0 legacy forms) by
    ///   driving the peer-broadcast state machine. Non-protocol messages are
    ///   ignored.
    /// - `MonitorDown` for a monitored member pid (automatic removal on exit).
    /// - `MonitorDown` for a monitored peer node (peer disconnect: remove the
    ///   peer's whole contribution). In `erly-node-tokio` Mode A a node-name
    ///   monitor fires on nodedown, which is when the peer scope process dies.
    ///
    /// All other event types are ignored.
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), PgHostError> {
        match event {
            MailboxEvent::Message(term) => {
                self.handle_peer_message(&term, node).await?;
            }
            MailboxEvent::MonitorDown { ref_, .. } => {
                if let Some(peer_node) = self.peer_monitor_refs.remove(&ref_) {
                    self.handle_peer_disconnected(node, &peer_node).await;
                } else {
                    self.on_monitor_down(ref_, node).await;
                }
            }
            // Exit / Killed signals are not part of the pg host contract.
            _ => {}
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn ensure_local(&self, node: &Node, pid: &Pid) -> Result<(), PgHostError> {
        if pid.node().as_str() != node.name().as_str() {
            return Err(PgHostError::PidNotLocal);
        }
        Ok(())
    }

    async fn ensure_monitored(&mut self, node: &Node, pid: Pid) -> Result<(), PgHostError> {
        if self.pid_to_ref.contains_key(&pid) {
            return Ok(());
        }
        let ref_ = node
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .await?;
        self.monitor_map.insert(ref_.clone(), pid.clone());
        self.pid_to_ref.insert(pid, ref_);
        Ok(())
    }

    async fn remove_monitor(&mut self, node: &Node, pid: &Pid) {
        if let Some(ref_) = self.pid_to_ref.remove(pid) {
            self.monitor_map.remove(&ref_);
            let _ = node.demonitor(self.self_pid.clone(), ref_).await;
        }
    }

    async fn on_monitor_down(&mut self, ref_: Ref, node: &Node) {
        let pid = match self.monitor_map.remove(&ref_) {
            Some(p) => p,
            None => return,
        };
        self.pid_to_ref.remove(&pid);

        // Collect the groups the pid leaves, with the per-group leave count,
        // before mutating so we can notify subscribers afterwards. OTP's
        // pg handle_down removes the pid from every group it was in and
        // notifies each with the removed pids (pg.erl handle_info({DOWN, ...})).
        let mut affected: Vec<(Term, Vec<Pid>)> = Vec::new();
        self.groups.retain(|group, entry| {
            let before = entry.members.len();
            entry.members.retain(|p| p != &pid);
            let removed = before - entry.members.len();
            if removed > 0 {
                affected.push((group.clone(), vec![pid.clone(); removed]));
            }
            !entry.members.is_empty()
        });

        for (group, removed) in &affected {
            self.notify(node, group, &[], removed).await;
        }

        // OTP's pg detects a local member exit and broadcasts the resulting
        // leave delta to every peer (pg.erl module-doc lines 55-57:
        // "when process exits ... local instance ... sends 'leave' to all
        // nodes"). Mirror that: one delta per affected group.
        if !affected.is_empty() {
            let deltas = affected
                .into_iter()
                .map(|(group, removed)| GroupDelta {
                    group,
                    add: vec![],
                    remove: removed,
                })
                .collect::<Vec<_>>();
            self.broadcast_update(node, &deltas).await;
        }
    }

    /// Send `{Ref, join, Group, Add}` / `{Ref, leave, Group, Remove}` to
    /// every subscription matching `group`.
    ///
    /// Scope subscriptions match every group; group subscriptions match only
    /// their own group key. A message is sent only for a non-empty add or
    /// remove set, matching OTP `pg.erl::notify/5` (lines 644-645):
    ///
    /// ```erlang
    /// Add =/= [] andalso erlang:send(Pid, {Ref, join, Group, Add}, [noconnect]),
    /// Remove =/= [] andalso erlang:send(Pid, {Ref, leave, Group, Remove}, [noconnect]).
    /// ```
    async fn notify(&self, node: &Node, group: &Term, add: &[Pid], remove: &[Pid]) {
        if add.is_empty() && remove.is_empty() {
            return;
        }
        for (ref_, sub) in &self.subscriptions {
            let matches = match &sub.kind {
                SubscriptionKind::Scope => true,
                SubscriptionKind::Group(g) => g == group,
            };
            if !matches {
                continue;
            }
            if !add.is_empty() {
                let msg = notification(ref_.clone(), "join", group.clone(), add);
                let _ = node
                    .send(SendTarget::LocalPid(sub.subscriber.clone()), msg)
                    .await;
            }
            if !remove.is_empty() {
                let msg = notification(ref_.clone(), "leave", group.clone(), remove);
                let _ = node
                    .send(SendTarget::LocalPid(sub.subscriber.clone()), msg)
                    .await;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Peer-broadcast internals
    // -----------------------------------------------------------------------

    /// Our full local membership snapshot as `[(Group, [Pid])]`, the payload
    /// of an outgoing `local_data` / `sync`.
    fn local_snapshot(&self) -> Vec<(Term, Vec<Pid>)> {
        self.groups
            .iter()
            .map(|(g, e)| (g.clone(), e.members.clone()))
            .collect()
    }

    /// Send `{discover, Self, Version}` to the scope on `peer_node`.
    ///
    /// Targets the scope's registered name on the peer (`{Scope, Node}`),
    /// matching OTP's `do_send({Scope, Node}, {discover, self(), Version})`
    /// (`data_publisher.erl::init/1` line 173, `{nodeup,...}` line 257).
    async fn send_discover_to_node(
        &self,
        node: &Node,
        peer_node: &NodeName,
    ) -> Result<(), PgHostError> {
        node.send(
            SendTarget::RemoteName {
                node: peer_node.clone(),
                name: self.scope.clone(),
            },
            protocol::encode_discover(&self.self_pid),
        )
        .await?;
        Ok(())
    }

    /// Handle an inbound `{discover, Peer, Version}`.
    ///
    /// Replies with our local snapshot (`local_data` for a v1 peer, `sync`
    /// for a v0 peer) and, if the peer is new, monitors it and sends our own
    /// `discover` back so the peer learns our state too -- the mutual
    /// discovery in `data_publisher.erl::handle_info({discover,...})`
    /// lines 208-217.
    async fn on_discover(
        &mut self,
        node: &Node,
        peer: Pid,
        version: PeerVersion,
    ) -> Result<(), PgHostError> {
        // Reply with our local snapshot, version-negotiated for the peer.
        let snapshot = self.local_snapshot();
        let reply = protocol::encode_local_data(&self.self_pid, version, &snapshot);
        node.send(SendTarget::RemotePid(peer.clone()), reply)
            .await?;

        if self.peers.contains_key(&peer) {
            // Already known: refresh the negotiated version but do not
            // re-monitor or re-probe (data_publisher.erl line 211).
            if let Some(state) = self.peers.get_mut(&peer) {
                state.version = version;
            }
            return Ok(());
        }

        self.register_peer(node, peer.clone(), version).await?;
        // Send our own discover back so the peer replies with its snapshot.
        node.send(
            SendTarget::RemotePid(peer),
            protocol::encode_discover(&self.self_pid),
        )
        .await?;
        Ok(())
    }

    /// Handle an inbound `{local_data, Peer, Version, LocalData}` (or v0
    /// `sync`): diff the peer's new snapshot against its last-known one, apply
    /// the delta to the remote view, and notify subscribers.
    ///
    /// Mirrors `data_publisher.erl::handle_info({local_data,...})`
    /// lines 218-235: an unknown peer is monitored and diffed against empty.
    async fn on_local_data(
        &mut self,
        node: &Node,
        peer: Pid,
        version: PeerVersion,
        local: Vec<(Term, Vec<Pid>)>,
    ) -> Result<(), PgHostError> {
        if !self.peers.contains_key(&peer) {
            self.register_peer(node, peer.clone(), version).await?;
        }
        let new_local: HashMap<Term, Vec<Pid>> = local.into_iter().collect();
        let old_local = self
            .peers
            .get(&peer)
            .map(|s| s.last_local.clone())
            .unwrap_or_default();
        let deltas = data_diff(&old_local, &new_local);
        self.apply_remote_deltas(node, &peer, &deltas).await;
        if let Some(state) = self.peers.get_mut(&peer) {
            state.version = version;
            state.last_local = new_local;
        }
        Ok(())
    }

    /// Handle an inbound `{update, Peer, Update}` (or v0 `join`/`leave`):
    /// apply the delta to the remote view and to the peer's stored local
    /// data. An update from an unknown peer is dropped (the disconnect race
    /// in `data_publisher.erl::handle_info({update,...})` lines 236-253).
    async fn on_update(&mut self, node: &Node, peer: Pid, deltas: Vec<GroupDelta>) {
        if !self.peers.contains_key(&peer) {
            return;
        }
        self.apply_remote_deltas(node, &peer, &deltas).await;
        if let Some(state) = self.peers.get_mut(&peer) {
            apply_deltas_to_local(&mut state.last_local, &deltas);
        }
    }

    /// Register a new peer: record it, monitor its node for disconnect, and
    /// index it for node-down lookup. The monitor is on the peer *node*
    /// (Mode A fires `MonitorDown` on nodedown, the moment the peer scope
    /// process dies), mirroring OTP's monitor of the peer scope pid
    /// (`data_publisher.erl` line 214).
    async fn register_peer(
        &mut self,
        node: &Node,
        peer: Pid,
        version: PeerVersion,
    ) -> Result<(), PgHostError> {
        let peer_node = NodeName::parse(peer.node().as_str())
            .map_err(|_| PgHostError::PeerPidNotRemote { pid: peer.clone() })?;
        let monitor_ref = node
            .monitor_named(self.self_pid.clone(), self.scope.clone(), peer_node.clone())
            .await?;
        self.peer_monitor_refs
            .insert(monitor_ref.clone(), peer_node.clone());
        self.peer_node_to_pid
            .insert(peer_node.clone(), peer.clone());
        self.peers.insert(
            peer,
            PeerState {
                node: peer_node,
                monitor_ref,
                version,
                last_local: HashMap::new(),
            },
        );
        Ok(())
    }

    /// Drop a peer and remove every member it contributed, notifying
    /// subscribers of the removals. Diffs the peer's last-known local data
    /// against empty (`data_publisher.erl::handle_info({{'DOWN', peer},...})`
    /// lines 263-274).
    async fn drop_peer(&mut self, node: &Node, peer: &Pid) {
        let state = match self.peers.remove(peer) {
            Some(s) => s,
            None => return,
        };
        self.peer_node_to_pid.remove(&state.node);
        self.peer_monitor_refs.remove(&state.monitor_ref);
        let _ = node
            .demonitor(self.self_pid.clone(), state.monitor_ref)
            .await;
        // Removing the peer's contribution: diff its last local against empty.
        let deltas = data_diff(&state.last_local, &HashMap::new());
        self.apply_remote_deltas(node, peer, &deltas).await;
    }

    /// Apply a set of remote deltas (from `peer`) to the per-peer remote view
    /// and notify local subscribers, exactly as OTP's non-local branch of
    /// `update_global_view_and_notify` updates the global view and calls
    /// `notify/4` (`data_publisher.erl` lines 518-526).
    async fn apply_remote_deltas(&mut self, node: &Node, peer: &Pid, deltas: &[GroupDelta]) {
        for delta in deltas {
            let per_peer = self.remote.entry(delta.group.clone()).or_default();
            let members = per_peer.entry(peer.clone()).or_default();
            for pid in &delta.remove {
                if let Some(pos) = members.iter().position(|p| p == pid) {
                    members.remove(pos);
                }
            }
            members.extend(delta.add.iter().cloned());
            if members.is_empty() {
                per_peer.remove(peer);
            }
            if per_peer.is_empty() {
                self.remote.remove(&delta.group);
            }
            self.notify(node, &delta.group, &delta.add, &delta.remove)
                .await;
        }
    }

    /// Broadcast a set of local deltas to every connected peer, version-
    /// translated per peer.
    ///
    /// Mirrors OTP's `do_update` peer fan-out: for each peer, send
    /// `translate_update(Update, PeerVersion)` (`data_publisher.erl`
    /// line 333). No-op when there are no peers (the local-only case).
    async fn broadcast_update(&self, node: &Node, deltas: &[GroupDelta]) {
        for (peer, state) in &self.peers {
            for msg in protocol::encode_update(&self.self_pid, state.version, deltas) {
                let _ = node.send(SendTarget::RemotePid(peer.clone()), msg).await;
            }
        }
    }
}

/// Build the `{Ref, join|leave, Group, Pids}` notification tuple.
fn notification(ref_: Ref, action: &str, group: Term, pids: &[Pid]) -> Term {
    Term::Tuple(vec![
        Term::Reference(ref_),
        Term::Atom(Atom::from_utf8(action.as_bytes()).expect("static action atom")),
        group,
        pid_list(pids),
    ])
}

/// Build a proper Erlang list term from a slice of pids.
fn pid_list(pids: &[Pid]) -> Term {
    if pids.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: pids.iter().cloned().map(Term::Pid).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Compute the per-group delta between an old and a new local snapshot.
///
/// Mirrors OTP `pg:data_diff/2` (`pg.erl` lines 529-550): for every group in
/// either map, `Add = New -- Old` and `Remove = Old -- New`; groups with no
/// change are omitted. `New -- Old` and `Old -- New` are multiset differences
/// (`lists:subtract` semantics), so a pid that joined a group twice and left
/// once nets a single occurrence.
fn data_diff(old: &HashMap<Term, Vec<Pid>>, new: &HashMap<Term, Vec<Pid>>) -> Vec<GroupDelta> {
    let mut groups: Vec<&Term> = old.keys().chain(new.keys()).collect();
    groups.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    groups.dedup();

    let mut deltas = Vec::new();
    for group in groups {
        let empty = Vec::new();
        let old_pids = old.get(group).unwrap_or(&empty);
        let new_pids = new.get(group).unwrap_or(&empty);
        let add = multiset_sub(new_pids, old_pids);
        let remove = multiset_sub(old_pids, new_pids);
        if !add.is_empty() || !remove.is_empty() {
            deltas.push(GroupDelta {
                group: group.clone(),
                add,
                remove,
            });
        }
    }
    deltas
}

/// Multiset difference `a -- b` with `lists:subtract/2` semantics: each
/// element of `b` removes the first matching occurrence in `a`.
fn multiset_sub(a: &[Pid], b: &[Pid]) -> Vec<Pid> {
    let mut result = a.to_vec();
    for pid in b {
        if let Some(pos) = result.iter().position(|p| p == pid) {
            result.remove(pos);
        }
    }
    result
}

/// Apply deltas to a peer's stored local-data map in place.
///
/// Mirrors OTP `pg:update_local_data/2` (`pg.erl` lines 454-468): for each
/// `{Group, Add, Remove}`, the new pid list is `Add ++ (Pids -- Remove)`; a
/// group that empties out is dropped.
fn apply_deltas_to_local(local: &mut HashMap<Term, Vec<Pid>>, deltas: &[GroupDelta]) {
    for delta in deltas {
        let current = local.remove(&delta.group).unwrap_or_default();
        let mut next = delta.add.clone();
        next.extend(multiset_sub(&current, &delta.remove));
        if !next.is_empty() {
            local.insert(delta.group.clone(), next);
        }
    }
}
