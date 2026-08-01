//! [`PgHost`]: the substrate-generic `pg` scope participant.
//!
//! Registers the scope on a [`NodeSubstrate`], routes inbound
//! [`SubstrateEvent`]s for the `pg` peer-broadcast protocol
//! (`discover` / `local_data` / `update` and their v0 legacy forms),
//! dispatches recognised events to the peer-broadcast state machine,
//! and maintains local membership. Generic over any
//! `S: NodeSubstrate<Mailbox = M>`; never bound to a concrete
//! `erly-node`.
//!
//! Reference: `kernel/src/pg.erl` and `kernel/src/data_publisher.erl`.

use std::collections::HashMap;

use erly_etf::{Term, compare_terms};
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

use crate::error::PgHostError;
use crate::protocol::{self, GroupDelta, PeerMessage, PeerVersion};

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// Convenience alias: the substrate-error-flavoured `PgHostError` for `S`.
type SubErr<S> = PgHostError<<S as NodeSubstrate>::Error>;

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
/// (`data_publisher.erl` line 78): the negotiated version and the peer's
/// last-known local membership snapshot.
///
/// Note: no `monitor_ref` field. Peer-disconnect detection uses
/// `SubstrateEvent::NodeDown` delivered to the host's event handler rather
/// than a named monitor. The substrate seam deliberately excludes
/// `monitor_named` (cross-node registered-name monitoring is the node/VM's
/// concern, not the host's); peer lifecycle is signalled via
/// `SubstrateEvent::NodeUp` / `NodeDown` instead.
struct PeerState {
    /// The node the peer scope process runs on.
    node: NodeName,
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

// ---------------------------------------------------------------------------
// PgHost
// ---------------------------------------------------------------------------

/// Global membership snapshot returned by [`PgHost::monitor_scope`].
pub type ScopeSnapshot = Vec<(Term, Vec<Pid>)>;

/// A substrate-generic `pg` scope participant.
///
/// `PgHost` tracks process-group memberships on the local node, monitors
/// member pids via [`NodeSubstrate::monitor`], and automatically removes a
/// pid from all its groups when the pid exits without an explicit `leave`
/// call.
///
/// # Group keys
///
/// OTP defines `group() :: term()`. Any `Term` value may serve as a group
/// key: atoms, tuples (`{node, Role}` is a common pattern), integers,
/// pids, and so on. `erly_etf::Term` derives `Hash + Eq`, so it is
/// directly usable as a `HashMap` key.
///
/// # Cross-node peer broadcast
///
/// After [`PgHost::enable_peer_broadcast`] the host registers under the
/// scope name, sends `discover` to `initial_peers`, replies to inbound
/// `discover` with its local snapshot, broadcasts join/leave deltas to
/// peered scopes, maintains a per-node remote membership view, and
/// removes a departed peer's members when `SubstrateEvent::NodeDown`
/// fires. Both the OTP-29 `data_publisher` wire form (version 1) and the
/// OTP 23-28 legacy form (version 0) are supported, negotiated per peer.
///
/// # Drive loop integration
///
/// `PgHost` owns no task. The caller drives it by feeding
/// [`SubstrateEvent`]s into [`PgHost::handle_event`] from their loop:
///
/// ```ignore
/// loop {
///     let event = /* receive from substrate */;
///     pg_host.handle_event(&mut substrate, event)?;
/// }
/// ```
///
/// # Why parameterized by the mailbox type `M`, not the substrate `S`
///
/// The host owns a spawned pid and must hold that pid's mailbox to
/// receive inbound events. The natural shape would be
/// `PgHost<S: NodeSubstrate>` storing `S::Mailbox` -- but that breaks
/// the tokio runtime: `erly-node-tokio` implements `NodeSubstrate` on
/// a **transient** `NodeSubstrateGuard<'a>` (a lock guard re-acquired
/// per drive iteration), so `PgHost<NodeSubstrateGuard<'a>>` would be
/// bound to a single lock acquisition's lifetime and could never
/// persist. Parameterizing by the mailbox type `M` (which carries no
/// lifetime: `Mailbox` for blocking, `AsyncMailbox` for tokio, `()` for
/// a foreign stub) keeps the host long-lived while the
/// substrate-touching methods stay generic over any
/// `S: NodeSubstrate<Mailbox = M>` acquired transiently at call time.
///
/// # OTP reference
///
/// `data_publisher.erl` owns the peer map, sync-on-connect,
/// disconnect-driven removal, and version-translated broadcast.
/// `pg.erl` is the `data_publisher` callback module.
pub struct PgHost<M> {
    /// The scope name.
    pub(crate) scope: Atom,
    /// The host's own local pid (used as the `from` in monitor calls).
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the host's self pid.
    pub(crate) mailbox: M,
    /// Whether `enable_peer_broadcast` has been called.
    enabled: bool,
    /// Per-group membership state. OTP `group() :: term()` (pg.erl:168).
    groups: HashMap<Term, GroupEntry>,
    /// Monitor ref -> pid (for MonitorDown dispatch).
    monitor_map: HashMap<Ref, Pid>,
    /// Pid -> monitor ref (deduplication; reuse existing monitor across multi-join).
    pid_to_ref: HashMap<Pid, Ref>,
    /// Pid -> groups it belongs to (reverse index for `groups`). One entry
    /// per join, so duplicate joins produce duplicate entries (multiset
    /// semantics). Mirrors OTP's `Monitors` map
    /// `#{Pid => {Ref, Groups}}` in `pg.erl::translate_message` (line 613):
    /// a process exit resolves to exactly the groups it was in without
    /// scanning every group.
    pid_to_groups: HashMap<Pid, Vec<Term>>,
    /// Membership-change subscriptions keyed on the subscriber monitor `Ref`.
    /// OTP `pg`'s `data_publisher` subscription table (`pg.erl::notify/4`).
    subscriptions: HashMap<Ref, Subscription>,
    /// Per-peer protocol state: peer scope pid -> what we know about it.
    /// OTP `data_publisher`'s `peers` map (`data_publisher.erl` line 78).
    peers: HashMap<Pid, PeerState>,
    /// Reverse index: peer node name -> peer scope pid, so a `NodeDown`
    /// event (keyed on node) can find the peer to remove.
    peer_node_to_pid: HashMap<NodeName, Pid>,
    /// Remote membership view: group -> (peer scope pid -> member pids).
    /// The cluster overlay OTP keeps in its ETS `global_view` table; here it
    /// is partitioned by peer so a single peer's disconnect removes exactly
    /// its contribution (`data_publisher.erl::update_global_view_and_notify`
    /// non-local branch, lines 518-526).
    remote: HashMap<Term, HashMap<Pid, Vec<Pid>>>,
}

impl<M> PgHost<M> {
    /// Create a new `PgHost` for the given `scope_name` using `substrate` as
    /// its backing.
    ///
    /// Allocates a local pid for the host and subscribes a mailbox so that
    /// `MonitorDown` events are delivered when monitored member pids exit.
    ///
    /// Unlike the tokio bridge's `with_node` (which is infallible because
    /// `spawn_local` is async-infallible there), this constructor is
    /// fallible: `spawn_local` on a synchronous substrate can fail if the
    /// substrate's process table is exhausted.
    ///
    /// Generic over any `S: NodeSubstrate` whose `Mailbox` is this host's
    /// `M`, so the returned host outlives the (possibly transient) substrate
    /// borrow.
    ///
    /// # Errors
    ///
    /// Returns [`PgHostError::Substrate`] if `spawn_local` fails.
    pub fn with_substrate<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
        scope_name: Atom,
    ) -> Result<Self, SubErr<S>> {
        let options = SpawnOptions { trap_exit: false };
        let (self_pid, mailbox) = substrate
            .spawn_local(options)
            .map_err(PgHostError::Substrate)?;
        Ok(Self::new(scope_name, self_pid, mailbox))
    }

    /// Create a `PgHost` around a pre-minted self pid and mailbox.
    ///
    /// The counterpart to [`with_substrate`](Self::with_substrate) for a
    /// caller that already owns the host's process, matching
    /// `GlobalHost::with_pid` and `SupervisorHost::with_pid`. Infallible:
    /// nothing is allocated from a substrate, so there is no `Substrate` error
    /// to surface.
    ///
    /// `self_pid` must be a pid the substrate's own process table knows about,
    /// and this is a correctness requirement rather than a convenience.
    /// `PgHost` is not a reply-only host: it monitors every member it is asked
    /// to `join`, it is registered under its scope name, and peers address it
    /// at this very pid (it rides in the `Peer` field of the outbound
    /// `discover` / `local_data` / `update` terms, so a peer's reply is
    /// directed straight back to it). A substrate that mints identities
    /// without installing processes -- DREAM's `DreamSubstrateTx::spawn_local`
    /// is the in-tree example -- yields a pid whose monitors are never
    /// established, whose name registration is refused, and whose inbound mail
    /// has nowhere to land. `with_substrate` is the right constructor only
    /// when the substrate's `spawn_local` really does spawn.
    ///
    /// `mailbox` is the associated [`NodeSubstrate::Mailbox`]; a caller that
    /// drives inbound out-of-band rather than through
    /// [`mailbox`](Self::mailbox) passes its placeholder mailbox type. The host
    /// needs no `trap_exit` on `self_pid`: it consumes `MonitorDown`, which is
    /// delivered regardless, which is why `with_substrate` spawns with
    /// `trap_exit: false`.
    ///
    /// Registers no name. A caller wanting OTP's scope registration
    /// (`pg:start_link(Scope)` registers the scope process under `Scope`) binds
    /// the name itself, which keeps this constructor usable by a caller whose
    /// substrate registers names through a different path.
    pub fn with_pid(self_pid: Pid, mailbox: M, scope_name: Atom) -> Self {
        Self::new(scope_name, self_pid, mailbox)
    }

    /// The one place the struct is built, so the substrate-spawned and
    /// caller-supplied constructors cannot drift in what they initialise.
    fn new(scope_name: Atom, self_pid: Pid, mailbox: M) -> Self {
        Self {
            scope: scope_name,
            self_pid,
            mailbox,
            enabled: false,
            groups: HashMap::new(),
            monitor_map: HashMap::new(),
            pid_to_ref: HashMap::new(),
            pid_to_groups: HashMap::new(),
            subscriptions: HashMap::new(),
            peers: HashMap::new(),
            peer_node_to_pid: HashMap::new(),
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
    /// `local_data` / `update` terms (`data_publisher.erl` sends from the
    /// scope process's own pid).
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Return a mutable reference to the host's mailbox handle.
    ///
    /// A real driver reads this to produce [`SubstrateEvent`]s; a stub test
    /// driver feeds synthetic events directly via
    /// [`handle_event`](Self::handle_event).
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    // -----------------------------------------------------------------------
    // Subscription API
    // -----------------------------------------------------------------------

    /// Subscribe `subscriber` to membership changes across the entire scope
    /// and return the current membership snapshot.
    ///
    /// Returns a fresh subscriber-monitor `Ref` and a snapshot of every
    /// non-empty group's members -- the **global** view (local plus every
    /// connected peer's contribution), taken atomically with the subscription.
    /// After this call, `subscriber` receives `{Ref, join, Group, Pids}` when
    /// pids join any group and `{Ref, leave, Group, Pids}` when pids leave.
    ///
    /// The snapshot is the global membership, not local-only: OTP's
    /// `pg:new_subscription(scope, ...)` reads the all-members column of the
    /// scope ETS table (`pg.erl:554-555`, the `'$2'` column = global view),
    /// which includes remote peers' members. A subscriber must receive the
    /// complete current membership up front, then incremental deltas.
    ///
    /// Reference: `pg.erl::monitor_scope/1` (OTP 25.1+); subscription kind
    /// `scope` in `data_publisher`.
    pub fn monitor_scope<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        subscriber: Pid,
    ) -> Result<(Ref, ScopeSnapshot), SubErr<S>> {
        self.ensure_local(substrate, &subscriber)?;
        let ref_ = substrate
            .monitor(
                self.self_pid.clone(),
                MonitorTarget::Pid(subscriber.clone()),
            )
            .map_err(PgHostError::Substrate)?;
        let snapshot: Vec<(Term, Vec<Pid>)> = self
            .which_groups()
            .into_iter()
            .map(|g| {
                let members = self.get_members(&g);
                (g, members)
            })
            .collect();
        self.subscriptions.insert(
            ref_.clone(),
            Subscription {
                kind: SubscriptionKind::Scope,
                subscriber,
            },
        );
        Ok((ref_, snapshot))
    }

    /// Subscribe `subscriber` to membership changes for a single `group` and
    /// return that group's current members.
    ///
    /// Returns a fresh subscriber-monitor `Ref` and the group's current member
    /// pids -- the **global** view (local plus connected peers), empty for an
    /// unknown group. After this call, `subscriber` receives
    /// `{Ref, join, Group, Pids}` / `{Ref, leave, Group, Pids}` for that
    /// group only.
    ///
    /// The snapshot is the global membership, not local-only: OTP's
    /// `pg:new_subscription({group, Group}, ...)` returns
    /// `get_members(Scope, Group)` (`pg.erl:556-557`), the merged overlay.
    ///
    /// Reference: `pg.erl::monitor/2` (OTP 25.1+); subscription kind
    /// `{group, Group}` in `data_publisher`.
    pub fn monitor<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: Term,
        subscriber: Pid,
    ) -> Result<(Ref, Vec<Pid>), SubErr<S>> {
        self.ensure_local(substrate, &subscriber)?;
        let ref_ = substrate
            .monitor(
                self.self_pid.clone(),
                MonitorTarget::Pid(subscriber.clone()),
            )
            .map_err(PgHostError::Substrate)?;
        let members = self.get_members(&group);
        self.subscriptions.insert(
            ref_.clone(),
            Subscription {
                kind: SubscriptionKind::Group(group),
                subscriber,
            },
        );
        Ok((ref_, members))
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
    /// the subscriber owns its own mailbox, which is a channel the host
    /// cannot selectively rewrite. The contract here is therefore:
    /// `demonitor` stops future notifications; the subscriber drains any
    /// in-flight `{Ref, ...}` messages from its own mailbox.
    pub fn demonitor<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        ref_: Ref,
    ) -> bool {
        self.remove_subscription(substrate, &ref_).is_some()
    }

    // -----------------------------------------------------------------------
    // Peer-broadcast protocol (cross-node sync)
    // -----------------------------------------------------------------------

    /// Register this scope under the scope atom and broadcast `discover` to
    /// every node in `initial_peers`, joining the cross-node overlay.
    ///
    /// This is the cross-node counterpart to OTP `data_publisher:start_link`,
    /// which registers the scope gen_server under the scope name
    /// (`data_publisher.erl::start_link/3` line 145) and, on init, broadcasts
    /// `{discover, self(), Version}` to `{Scope, Node}` for every node in the
    /// cluster (`data_publisher.erl::init/1` line 173).
    ///
    /// Call once after [`PgHost::with_substrate`] to make the host a real
    /// scope participant. A local-only host that never calls this stays a
    /// single-node participant (`get_members` == `get_local_members`).
    ///
    /// Registration uses the scope atom as the registered name so peers'
    /// `{Scope, Node}` sends reach this host's mailbox. The runtime bridge
    /// supplies `initial_peers` by calling `node.peers()` (the substrate
    /// seam has no `peers()` method -- that is distribution-layer state).
    ///
    /// After this call, `SubstrateEvent::NodeUp` will auto-discover newly
    /// connected peers; events arriving before this call are silently ignored
    /// (a local-only host that never enables broadcast must not auto-discover).
    ///
    /// # Errors
    ///
    /// Returns [`PgHostError::Substrate`] if name registration or any
    /// outbound `discover` send fails.
    pub fn enable_peer_broadcast<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        initial_peers: &[NodeName],
    ) -> Result<(), SubErr<S>> {
        substrate
            .register(self.scope.clone(), self.self_pid.clone())
            .map_err(PgHostError::Substrate)?;
        self.enabled = true;
        for peer_node in initial_peers {
            self.send_discover_to_node(substrate, peer_node)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Membership API
    // -----------------------------------------------------------------------

    /// Join `pid` to `group`.
    ///
    /// The pid must be local to this node. Returns
    /// `Err(PgHostError::PidNotLocal)` if the pid's node does not match our
    /// node.
    ///
    /// A pid may join the same group multiple times; `leave` must be called
    /// the same number of times to fully remove it from the group.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
    ///
    /// Reference: `pg.erl::join/3` lines 236-241.
    pub fn join<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: Term,
        pid: Pid,
    ) -> Result<(), SubErr<S>> {
        self.ensure_local(substrate, &pid)?;
        self.ensure_monitored(substrate, pid.clone())?;
        self.groups
            .entry(group.clone())
            .or_default()
            .members
            .push(pid.clone());
        self.pid_to_groups
            .entry(pid.clone())
            .or_default()
            .push(group.clone());
        debug_assert!(self.index_mirrors_groups(), "pid_to_groups drifted");
        self.notify(substrate, &group, std::slice::from_ref(&pid), &[])?;
        self.broadcast_update(
            substrate,
            &[GroupDelta {
                group,
                add: vec![pid],
                remove: vec![],
            }],
        )?;
        Ok(())
    }

    /// Join multiple pids to `group` in a single call.
    ///
    /// All pids must be local. If any pid is not local, returns
    /// `Err(PgHostError::PidNotLocal)` without modifying state.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
    ///
    /// Reference: `pg.erl::join/3` with a list argument.
    pub fn join_many<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: Term,
        pids: Vec<Pid>,
    ) -> Result<(), SubErr<S>> {
        for pid in &pids {
            self.ensure_local(substrate, pid)?;
        }
        for pid in &pids {
            self.ensure_monitored(substrate, pid.clone())?;
        }
        // Resolve the entry once for the whole batch rather than per pid: one
        // hash lookup and one clone of the group key instead of N of each.
        // Guarded on a non-empty batch so `join_many(group, [])` does not
        // `or_default()` an empty group into existence, which `which_groups`
        // would then report and nothing would ever prune.
        if !pids.is_empty() {
            self.groups
                .entry(group.clone())
                .or_default()
                .members
                .extend(pids.iter().cloned());
            for pid in &pids {
                self.pid_to_groups
                    .entry(pid.clone())
                    .or_default()
                    .push(group.clone());
            }
        }
        debug_assert!(self.index_mirrors_groups(), "pid_to_groups drifted");
        // OTP's pg:join/3 with a list issues a single data_publisher:update
        // carrying the full add set (pg.erl::join/3 lines 236-241), so we
        // notify once with all added pids rather than per-pid, and broadcast
        // a single delta to peers.
        self.notify(substrate, &group, &pids, &[])?;
        self.broadcast_update(
            substrate,
            &[GroupDelta {
                group,
                add: pids,
                remove: vec![],
            }],
        )?;
        Ok(())
    }

    /// Remove one occurrence of `pid` from `group`.
    ///
    /// Returns `Err(PgHostError::NotJoined)` if `pid` is not a member.
    /// Removes the monitor when the pid has no remaining group memberships.
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
    ///
    /// Reference: `pg.erl::leave/3` lines 259-268.
    pub fn leave<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: &Term,
        pid: &Pid,
    ) -> Result<(), SubErr<S>> {
        self.ensure_local(substrate, pid)?;
        if !self.group_contains_pid(group, pid) {
            return Err(PgHostError::NotJoined {
                group: group.clone(),
            });
        }
        if !self.remove_member(substrate, group, pid) {
            self.remove_remote_member(group, pid);
        }
        self.notify(substrate, group, &[], std::slice::from_ref(pid))?;
        self.broadcast_update(
            substrate,
            &[GroupDelta {
                group: group.clone(),
                add: vec![],
                remove: vec![pid.clone()],
            }],
        )?;
        Ok(())
    }

    /// Remove one local occurrence of `pid` from `group`, pruning an emptied
    /// group and dropping the pid's monitor once it has no remaining
    /// membership. Returns `true` if a local occurrence was removed, `false`
    /// if `pid` was not a local member of `group`.
    ///
    /// Performs **no** `notify` / `broadcast_update`: the caller batches those.
    /// A single `leave` issues one update for its one pid; a list `leave_many`
    /// issues one update carrying the full removed set, mirroring OTP
    /// `pg:leave/3`'s list path, which calls one `data_publisher:update(Scope,
    /// [{Group, [], Pids}])` (`pg.erl:262-267`).
    fn remove_member<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: &Term,
        pid: &Pid,
    ) -> bool {
        let Some(entry) = self.groups.get_mut(group) else {
            return false;
        };
        let Some(pos) = entry.members.iter().position(|p| p == pid) else {
            return false;
        };
        entry.members.remove(pos);
        if entry.members.is_empty() {
            self.groups.remove(group);
        }
        // Remove one occurrence of this group from the reverse index.
        let still_member = if let Some(groups) = self.pid_to_groups.get_mut(pid) {
            if let Some(idx) = groups.iter().position(|g| g == group) {
                groups.remove(idx);
            }
            !groups.is_empty()
        } else {
            false
        };
        if !still_member {
            self.pid_to_groups.remove(pid);
            self.remove_monitor(substrate, pid);
        }
        debug_assert!(self.index_mirrors_groups(), "pid_to_groups drifted");
        true
    }

    /// Remove one overlay occurrence of `pid` from `group`.
    ///
    /// This is reachable only after `leave` has confirmed the local pid exists
    /// in the global view but not in the local table. OTP's local
    /// `data_publisher:update` removes from the merged ETS view in that shape;
    /// in this partitioned model the corresponding entry can only live in the
    /// remote overlay.
    fn remove_remote_member(&mut self, group: &Term, pid: &Pid) -> bool {
        let Some(per_peer) = self.remote.get_mut(group) else {
            return false;
        };
        // Locate the contributing peer and the pid's position within its
        // member list in the same pass: the previous shape scanned each
        // peer's members to find the peer, then re-looked-up the peer and
        // re-scanned its members to find the position.
        let Some((peer, members, pos)) = per_peer.iter_mut().find_map(|(peer, members)| {
            members
                .iter()
                .position(|p| p == pid)
                .map(|pos| (peer, members, pos))
        }) else {
            return false;
        };
        // The peer key is needed after the borrow ends, to prune the emptied
        // entry and to fix up the peer's last-known snapshot below.
        let peer = peer.clone();
        members.remove(pos);
        if members.is_empty() {
            per_peer.remove(&peer);
        }
        if per_peer.is_empty() {
            self.remote.remove(group);
        }
        if let Some(peer_state) = self.peers.get_mut(&peer)
            && let Some(peer_members) = peer_state.last_local.get_mut(group)
        {
            if let Some(pos) = peer_members.iter().position(|p| p == pid) {
                peer_members.remove(pos);
            }
            if peer_members.is_empty() {
                peer_state.last_local.remove(group);
            }
        }
        true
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
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
    pub fn leave_many<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: &Term,
        pids: &[Pid],
    ) -> Result<(), SubErr<S>> {
        // Validate ALL pids before touching state (OTP atomicity).
        for pid in pids {
            self.ensure_local(substrate, pid)?;
        }
        let present = pids.iter().any(|pid| self.group_contains_pid(group, pid));
        if !present {
            return Err(PgHostError::NotJoined {
                group: group.clone(),
            });
        }
        for pid in pids {
            if !self.remove_member(substrate, group, pid) {
                self.remove_remote_member(group, pid);
            }
        }
        // OTP's pg:leave/3 list path issues a single data_publisher:update with
        // the removed set (pg.erl:262-267), so notify once and broadcast one
        // delta rather than one per pid.
        self.notify(substrate, group, &[], pids)?;
        self.broadcast_update(
            substrate,
            &[GroupDelta {
                group: group.clone(),
                add: vec![],
                remove: pids.to_vec(),
            }],
        )?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Queries
    // -----------------------------------------------------------------------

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
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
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
    /// Order is unspecified, matching OTP ("no specific order").
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid group
    /// key.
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

    // -----------------------------------------------------------------------
    // Event handler
    // -----------------------------------------------------------------------

    /// Handle one substrate-fed event.
    ///
    /// Dispatches:
    ///
    /// - [`SubstrateEvent::Message`] -- decoded as a pg protocol message if
    ///   the shape matches; on a recognised message, drives the peer-broadcast
    ///   state machine. Non-protocol messages are ignored.
    /// - [`SubstrateEvent::MonitorDown`] -- a monitored member pid exited, or
    ///   a subscriber pid exited. Member exits remove the pid from all groups
    ///   and notify subscribers; subscriber exits remove the subscription.
    /// - [`SubstrateEvent::NodeUp`] -- if peer broadcast is enabled, sends
    ///   `discover` to the newly connected node.
    /// - [`SubstrateEvent::NodeDown`] -- removes the departing peer's entire
    ///   contribution from the remote overlay and notifies subscribers.
    /// - All other event types are silently ignored.
    ///
    /// # Errors
    ///
    /// Returns [`PgHostError::Substrate`] if a substrate `send`, `register`,
    /// or `monitor` call fails while processing the event.
    pub fn handle_event<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>> {
        match event {
            SubstrateEvent::Message(term) => {
                self.handle_peer_message(substrate, &term)?;
            }
            // OTP's `data_publisher` sends `local_data` replies via
            // `gen_server:cast` (`data_publisher.erl::handle_info({discover,
            // ...})` line 209), so the substrate pre-strips the
            // `{'$gen_cast', _}` envelope into a typed `Cast` event. The
            // protocol decoder also handles the wrapped shape defensively
            // (`unwrap_gen_cast`), so the same routing applies to the inner
            // payload.
            SubstrateEvent::Cast { msg } => {
                self.handle_peer_message(substrate, &msg)?;
            }
            SubstrateEvent::MonitorDown { ref_, .. } => {
                if !self.on_subscription_monitor_down(substrate, &ref_) {
                    self.on_member_monitor_down(substrate, ref_)?;
                }
            }
            SubstrateEvent::NodeUp(node) => {
                if self.enabled && node.as_str() != self.self_pid.node().as_str() {
                    self.send_discover_to_node(substrate, &node)?;
                }
            }
            SubstrateEvent::NodeDown { node, .. } => {
                self.handle_peer_disconnected(substrate, &node)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Feed an inbound protocol term through the peer-broadcast state machine.
    ///
    /// Returns `true` if the term was a recognised pg protocol message and
    /// was handled, `false` if it was not a protocol message (the caller may
    /// then treat it as an ordinary application message). Unrecognised terms
    /// are dropped by OTP's `data_publisher` catch-all
    /// (`data_publisher.erl` line 275).
    ///
    /// # Errors
    ///
    /// Returns [`PgHostError::Substrate`] or [`PgHostError::PeerPidNotRemote`]
    /// on processing failures.
    pub fn handle_peer_message<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        term: &Term,
    ) -> Result<bool, SubErr<S>> {
        let msg = match protocol::decode_peer_message(term) {
            Some(m) => m,
            None => return Ok(false),
        };
        match msg {
            PeerMessage::Discover { peer, version } => {
                self.on_discover(substrate, peer, version)?;
            }
            PeerMessage::LocalData {
                peer,
                version,
                local,
            } => {
                self.on_local_data(substrate, peer, version, local)?;
            }
            PeerMessage::Update { peer, deltas } => {
                self.on_update(substrate, peer, deltas)?;
            }
        }
        Ok(true)
    }

    /// Handle a peer node disconnecting: drop that peer and remove every
    /// member it contributed from the remote view.
    ///
    /// OTP drives this from the `{'DOWN', peer}` monitor on the peer scope
    /// process, diffing the peer's last-known local data against empty and
    /// applying the resulting removals to the global view
    /// (`data_publisher.erl::handle_info({{'DOWN', peer},...})` lines
    /// 263-274). Here, `SubstrateEvent::NodeDown` is the disconnect trigger
    /// (the substrate seam excludes `monitor_named`; peer lifecycle is
    /// signalled via `NodeUp` / `NodeDown` instead).
    ///
    /// # Errors
    ///
    /// Returns [`PgHostError::Substrate`] if subscriber notification sends
    /// fail.
    pub fn handle_peer_disconnected<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer_node: &NodeName,
    ) -> Result<(), SubErr<S>> {
        // Look up (do not remove) the peer pid; `drop_peer` is the sole owner
        // of peer-index teardown and clears `peer_node_to_pid` itself.
        let peer_pid = match self.peer_node_to_pid.get(peer_node) {
            Some(p) => p.clone(),
            None => return Ok(()),
        };
        self.drop_peer(substrate, &peer_pid)?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn ensure_local<S: NodeSubstrate<Mailbox = M>>(
        &self,
        substrate: &S,
        pid: &Pid,
    ) -> Result<(), SubErr<S>> {
        if !substrate.is_local_pid(pid) {
            return Err(PgHostError::PidNotLocal);
        }
        Ok(())
    }

    fn ensure_monitored<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        pid: Pid,
    ) -> Result<(), SubErr<S>> {
        if self.pid_to_ref.contains_key(&pid) {
            return Ok(());
        }
        let ref_ = substrate
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .map_err(PgHostError::Substrate)?;
        self.monitor_map.insert(ref_.clone(), pid.clone());
        self.pid_to_ref.insert(pid, ref_);
        Ok(())
    }

    /// Whether `pid_to_groups` is still an exact multiset mirror of `groups`.
    ///
    /// The reverse index is only correct while every mutation of `groups`
    /// mutates it too; drift would strand a dead pid in a group (the DOWN
    /// handler would never visit it) or drop a live one. Every mutation path
    /// asserts this under `debug_assert!`, so the workspace's own tests are
    /// the guard. It costs `O(G * M)` -- precisely what the index exists to
    /// avoid -- so it never runs in a release build.
    fn index_mirrors_groups(&self) -> bool {
        let mut forward: HashMap<(&Pid, &Term), usize> = HashMap::new();
        for (group, entry) in &self.groups {
            for pid in &entry.members {
                *forward.entry((pid, group)).or_default() += 1;
            }
        }
        let mut reverse: HashMap<(&Pid, &Term), usize> = HashMap::new();
        for (pid, groups) in &self.pid_to_groups {
            for group in groups {
                *reverse.entry((pid, group)).or_default() += 1;
            }
        }
        forward == reverse
    }

    fn remove_monitor<S: NodeSubstrate<Mailbox = M>>(&mut self, substrate: &mut S, pid: &Pid) {
        if let Some(ref_) = self.pid_to_ref.remove(pid) {
            self.monitor_map.remove(&ref_);
            // Best-effort demonitor: the peer may already be gone.
            let _ = substrate.demonitor(self.self_pid.clone(), ref_);
        }
    }

    fn group_contains_pid(&self, group: &Term, pid: &Pid) -> bool {
        self.groups
            .get(group)
            .is_some_and(|entry| entry.members.iter().any(|p| p == pid))
            || self.remote.get(group).is_some_and(|per_peer| {
                per_peer
                    .values()
                    .any(|members| members.iter().any(|p| p == pid))
            })
    }

    fn remove_subscription<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        ref_: &Ref,
    ) -> Option<Subscription> {
        let sub = self.subscriptions.remove(ref_)?;
        let _ = substrate.demonitor(self.self_pid.clone(), ref_.clone());
        Some(sub)
    }

    fn on_subscription_monitor_down<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        ref_: &Ref,
    ) -> bool {
        if !self.subscriptions.contains_key(ref_) {
            return false;
        }
        self.remove_subscription(substrate, ref_);
        true
    }

    fn on_member_monitor_down<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        ref_: Ref,
    ) -> Result<(), SubErr<S>> {
        let pid = match self.monitor_map.remove(&ref_) {
            Some(p) => p,
            None => return Ok(()),
        };
        self.pid_to_ref.remove(&pid);

        // Use the reverse index to touch only the groups this pid belongs to,
        // instead of scanning every group. Mirrors OTP's pg translate_message
        // DOWN handler: `Monitors#{Pid := {Ref, Groups}}` resolves to exactly
        // those groups (pg.erl line 613-617).
        let groups_for_pid = self.pid_to_groups.remove(&pid).unwrap_or_default();
        let mut affected: Vec<(Term, Vec<Pid>)> = Vec::new();
        for group in &groups_for_pid {
            let Some(entry) = self.groups.get_mut(group) else {
                continue;
            };
            let before = entry.members.len();
            entry.members.retain(|p| p != &pid);
            let removed = before - entry.members.len();
            if removed > 0 {
                affected.push((group.clone(), vec![pid.clone(); removed]));
            }
            if entry.members.is_empty() {
                self.groups.remove(group);
            }
        }
        debug_assert!(self.index_mirrors_groups(), "pid_to_groups drifted");

        for (group, removed) in &affected {
            self.notify(substrate, group, &[], removed)?;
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
            self.broadcast_update(substrate, &deltas)?;
        }

        Ok(())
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
    ///
    /// Notification sends are best-effort (OTP uses `[noconnect]` -- fire and
    /// forget). We propagate substrate errors here to match the return type,
    /// but callers may choose to ignore them if their substrate treats
    /// notification sends as best-effort.
    fn notify<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        group: &Term,
        add: &[Pid],
        remove: &[Pid],
    ) -> Result<(), SubErr<S>> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        // `substrate` is a separate parameter, so iterating `self.subscriptions`
        // while sending through it does not conflict -- no need to collect first.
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
                // Best-effort: OTP uses noconnect; ignore send failure.
                let _ = substrate.send(
                    erly_node_substrate::SendTarget::LocalPid(sub.subscriber.clone()),
                    msg,
                );
            }
            if !remove.is_empty() {
                let msg = notification(ref_.clone(), "leave", group.clone(), remove);
                // Best-effort: OTP uses noconnect; ignore send failure.
                let _ = substrate.send(
                    erly_node_substrate::SendTarget::LocalPid(sub.subscriber.clone()),
                    msg,
                );
            }
        }
        Ok(())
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
    fn send_discover_to_node<S: NodeSubstrate<Mailbox = M>>(
        &self,
        substrate: &mut S,
        peer_node: &NodeName,
    ) -> Result<(), SubErr<S>> {
        substrate
            .send(
                erly_node_substrate::SendTarget::RemoteName {
                    node: peer_node.clone(),
                    name: self.scope.clone(),
                },
                protocol::encode_discover(&self.self_pid),
            )
            .map_err(PgHostError::Substrate)?;
        Ok(())
    }

    /// Handle an inbound `{discover, Peer, Version}`.
    ///
    /// Replies with our local snapshot (`local_data` for a v1 peer, `sync`
    /// for a v0 peer) and, if the peer is new, sends our own `discover` back
    /// so the peer learns our state too -- the mutual discovery in
    /// `data_publisher.erl::handle_info({discover,...})` lines 208-217.
    fn on_discover<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer: Pid,
        version: PeerVersion,
    ) -> Result<(), SubErr<S>> {
        // Reply with our local snapshot, version-negotiated for the peer.
        let snapshot = self.local_snapshot();
        let reply = protocol::encode_local_data(&self.self_pid, version, &snapshot);
        substrate
            .send(
                erly_node_substrate::SendTarget::RemotePid(peer.clone()),
                reply,
            )
            .map_err(PgHostError::Substrate)?;

        if self.peers.contains_key(&peer) {
            // Already known: refresh the negotiated version but do not
            // re-register or re-probe (data_publisher.erl line 211).
            if let Some(state) = self.peers.get_mut(&peer) {
                state.version = version;
            }
            return Ok(());
        }

        self.register_peer::<S>(peer.clone(), version)?;
        // Send our own discover back so the peer replies with its snapshot.
        substrate
            .send(
                erly_node_substrate::SendTarget::RemotePid(peer),
                protocol::encode_discover(&self.self_pid),
            )
            .map_err(PgHostError::Substrate)?;
        Ok(())
    }

    /// Handle an inbound `{local_data, Peer, Version, LocalData}` (or v0
    /// `sync`): diff the peer's new snapshot against its last-known one, apply
    /// the delta to the remote view, and notify subscribers.
    ///
    /// Mirrors `data_publisher.erl::handle_info({local_data,...})`
    /// lines 218-235: an unknown peer is registered and diffed against empty.
    fn on_local_data<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer: Pid,
        version: PeerVersion,
        local: Vec<(Term, Vec<Pid>)>,
    ) -> Result<(), SubErr<S>> {
        if !self.peers.contains_key(&peer) {
            self.register_peer::<S>(peer.clone(), version)?;
        }
        let new_local: HashMap<Term, Vec<Pid>> = local.into_iter().collect();
        let old_local = self
            .peers
            .get(&peer)
            .map(|s| s.last_local.clone())
            .unwrap_or_default();
        let deltas = data_diff(&old_local, &new_local);
        self.apply_remote_deltas(substrate, &peer, &deltas)?;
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
    fn on_update<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer: Pid,
        deltas: Vec<GroupDelta>,
    ) -> Result<(), SubErr<S>> {
        if !self.peers.contains_key(&peer) {
            return Ok(());
        }
        self.apply_remote_deltas(substrate, &peer, &deltas)?;
        if let Some(state) = self.peers.get_mut(&peer) {
            apply_deltas_to_local(&mut state.last_local, &deltas);
        }
        Ok(())
    }

    /// Register a new peer: record it and index it for node-down lookup.
    ///
    /// Note: unlike the tokio bridge, no named monitor is set up here. Peer
    /// disconnect detection uses `SubstrateEvent::NodeDown` instead
    /// (`monitor_named` is not on the `NodeSubstrate` seam -- it is a
    /// distribution-layer operation). The `peer_node_to_pid` reverse index
    /// is maintained so `NodeDown` can find the peer to drop.
    ///
    /// Reference: `data_publisher.erl` line 214 (peer monitoring).
    fn register_peer<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        peer: Pid,
        version: PeerVersion,
    ) -> Result<(), SubErr<S>> {
        let peer_node = NodeName::parse(peer.node().as_str())
            .map_err(|_| PgHostError::PeerPidNotRemote { pid: peer.clone() })?;
        self.peer_node_to_pid
            .insert(peer_node.clone(), peer.clone());
        self.peers.insert(
            peer,
            PeerState {
                node: peer_node,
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
    fn drop_peer<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer: &Pid,
    ) -> Result<(), SubErr<S>> {
        let state = match self.peers.remove(peer) {
            Some(s) => s,
            None => return Ok(()),
        };
        self.peer_node_to_pid.remove(&state.node);
        // Removing the peer's contribution: diff its last local against empty.
        let deltas = data_diff(&state.last_local, &HashMap::new());
        self.apply_remote_deltas(substrate, peer, &deltas)?;
        Ok(())
    }

    /// Apply a set of remote deltas (from `peer`) to the per-peer remote view
    /// and notify local subscribers, exactly as OTP's non-local branch of
    /// `update_global_view_and_notify` updates the global view and calls
    /// `notify/4` (`data_publisher.erl` lines 518-526).
    fn apply_remote_deltas<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        peer: &Pid,
        deltas: &[GroupDelta],
    ) -> Result<(), SubErr<S>> {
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
            self.notify(substrate, &delta.group, &delta.add, &delta.remove)?;
        }
        Ok(())
    }

    /// Broadcast a set of local deltas to every connected peer, version-
    /// translated per peer.
    ///
    /// Mirrors OTP's `do_update` peer fan-out: for each peer, send
    /// `translate_update(Update, PeerVersion)` (`data_publisher.erl`
    /// line 333). No-op when there are no peers (the local-only case).
    fn broadcast_update<S: NodeSubstrate<Mailbox = M>>(
        &self,
        substrate: &mut S,
        deltas: &[GroupDelta],
    ) -> Result<(), SubErr<S>> {
        for (peer, state) in &self.peers {
            for msg in protocol::encode_update(&self.self_pid, state.version, deltas) {
                // Best-effort: OTP's do_send ignores send errors.
                let _ = substrate.send(
                    erly_node_substrate::SendTarget::RemotePid(peer.clone()),
                    msg,
                );
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Free helper functions (pure)
// ---------------------------------------------------------------------------

/// Build the `{Ref, join|leave, Group, Pids}` notification tuple.
fn notification(ref_: Ref, action: &str, group: Term, pids: &[Pid]) -> Term {
    Term::Tuple(vec![
        Term::Reference(ref_),
        Term::Atom(Atom::from_utf8(action.as_bytes()).expect("static action atom")),
        group,
        protocol::pid_list(pids),
    ])
}

/// Compute the per-group delta between an old and a new local snapshot.
///
/// Mirrors OTP `pg:data_diff/2` (`pg.erl` lines 529-550): for every group in
/// either map, `Add = New -- Old` and `Remove = Old -- New`; groups with no
/// change are omitted. `New -- Old` and `Old -- New` are multiset differences
/// (`lists:subtract` semantics), so a pid that joined a group twice and left
/// once nets a single occurrence.
fn data_diff(old: &HashMap<Term, Vec<Pid>>, new: &HashMap<Term, Vec<Pid>>) -> Vec<GroupDelta> {
    // Deltas are emitted in Erlang standard term order over the union of the
    // two key sets, so a diff is reproducible regardless of `HashMap`
    // iteration order. `compare_terms` is the canonical comparator
    // (`erly_etf::compare_terms`).
    //
    // Deduplicate by map-key identity BEFORE sorting, not with `dedup` after.
    // `dedup` collapses only *consecutive* elements equal under `PartialEq`,
    // and `compare_terms` returns `Equal` for terms that are not `==`: `1` and
    // `1.0` compare `Equal` but are distinct keys (`terms_equal` has no
    // cross-variant numeric arm). A union of `[1, 1.0, 1]` is therefore
    // already sorted, `dedup` collapses nothing, and the key present in both
    // maps yields two identical `GroupDelta`s. Hashing on the key's own
    // `Eq`/`Hash` -- the same relation the `HashMap`s use -- is both correct
    // and cheaper than relying on sort adjacency.
    let mut seen = std::collections::HashSet::new();
    let mut groups: Vec<&Term> = old
        .keys()
        .chain(new.keys())
        .filter(|g| seen.insert(*g))
        .collect();
    groups.sort_by(|a, b| compare_terms(a, b));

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
///
/// Counting `b` up front and walking `a` once keeps this at `O(|a| + |b|)`.
/// pg groups can hold thousands of members and this runs on every peer
/// connect, peer disconnect, and membership delta, so the scan-and-shift
/// form it replaces (`O(|a| * |b|)`) had a reachable cliff.
fn multiset_sub(a: &[Pid], b: &[Pid]) -> Vec<Pid> {
    let mut budget: HashMap<&Pid, usize> = HashMap::new();
    for pid in b {
        *budget.entry(pid).or_default() += 1;
    }
    let mut result = Vec::with_capacity(a.len());
    for pid in a {
        match budget.get_mut(pid) {
            // This occurrence is consumed by one element of `b`: spend one
            // of the pid's removal budget and drop it from the output.
            Some(remaining) if *remaining > 0 => *remaining -= 1,
            _ => result.push(pid.clone()),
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

#[cfg(test)]
mod tests {
    use super::{data_diff, multiset_sub};
    use erly_etf::{EtfFloat, Term};
    use erly_symbols::Pid;
    use std::collections::HashMap;

    fn pid(id: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"n@h").expect("valid atom");
        Pid::new(node, id, 0, 1)
    }

    /// A group key present in both maps must yield exactly one delta even when
    /// a numerically-equal but distinct key sits between the two copies in
    /// term order.
    ///
    /// `compare_terms` reports `SmallInteger(1)` and `Float(1.0)` as `Equal`
    /// (Erlang standard term order compares numbers by value), while
    /// `Term`'s `PartialEq` reports them distinct (`=:=` semantics, no
    /// cross-variant numeric arm). A `sort_by(compare_terms)` + `dedup`
    /// therefore leaves `[1, 1.0, 1]` untouched -- `dedup` collapses only
    /// consecutive `PartialEq`-equal neighbours -- and emits `1` twice.
    #[test]
    fn data_diff_emits_one_delta_per_key_across_numeric_aliases() {
        let int_key = Term::SmallInteger(1);
        let float_key = Term::Float(EtfFloat::try_from(1.0).expect("finite"));

        let mut old = HashMap::new();
        old.insert(int_key.clone(), vec![pid(1)]);
        old.insert(float_key.clone(), vec![pid(2)]);

        // `1` is in both maps with a changed membership; `1.0` is unchanged
        // and must be omitted entirely.
        let mut new = HashMap::new();
        new.insert(int_key.clone(), vec![pid(1), pid(3)]);
        new.insert(float_key.clone(), vec![pid(2)]);

        let deltas = data_diff(&old, &new);

        let int_deltas = deltas.iter().filter(|d| d.group == int_key).count();
        assert_eq!(
            int_deltas, 1,
            "the integer key must produce exactly one delta, got {deltas:#?}"
        );
        assert_eq!(
            deltas.len(),
            1,
            "the unchanged float key must be omitted, got {deltas:#?}"
        );
        assert_eq!(deltas[0].add, vec![pid(3)]);
        assert!(deltas[0].remove.is_empty());
    }

    #[test]
    fn multiset_sub_no_removals() {
        let a = vec![pid(1), pid(2), pid(3)];
        let b: Vec<Pid> = vec![];
        assert_eq!(multiset_sub(&a, &b), a);
    }

    #[test]
    fn multiset_sub_removes_one_occurrence() {
        let a = vec![pid(1), pid(2), pid(3)];
        let b = vec![pid(2)];
        assert_eq!(multiset_sub(&a, &b), vec![pid(1), pid(3)]);
    }

    #[test]
    fn multiset_sub_preserves_relative_order() {
        let a = vec![pid(3), pid(1), pid(2), pid(1)];
        let b = vec![pid(1)];
        assert_eq!(multiset_sub(&a, &b), vec![pid(3), pid(2), pid(1)]);
    }

    #[test]
    fn multiset_sub_duplicate_in_b_removes_duplicates() {
        let a = vec![pid(1), pid(1), pid(2)];
        let b = vec![pid(1), pid(1)];
        assert_eq!(multiset_sub(&a, &b), vec![pid(2)]);
    }

    #[test]
    fn multiset_sub_element_in_b_not_in_a_is_noop() {
        let a = vec![pid(1), pid(2)];
        let b = vec![pid(9)];
        assert_eq!(multiset_sub(&a, &b), vec![pid(1), pid(2)]);
    }
}
