//! [`PgHost`]: the main async pg scope participant type.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, SendTarget,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::PgHostError;

/// Local state for a single group.
#[derive(Default)]
struct GroupEntry {
    /// Member pids (with duplicates; OTP multi-join semantics).
    members: Vec<Pid>,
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
/// # Mode A only
///
/// `erly-node-tokio` at v0.1 ships Mode A (initiator-only with local
/// mailboxes). `PgHost` composes against the Mode A surface: it allocates
/// a local pid and monitors member pids. Mode B/C extensions (inbound
/// peer connections) are deferred per ADR 0028; this host crate's
/// peer-broadcast path is equally deferred.
///
/// # Peer broadcast: not implemented
///
/// The full OTP pg protocol broadcasts join/leave/sync/discover messages to
/// remote pg scope servers. This implementation is local-node only. See
/// `docs/crates/erly-pg-host-tokio.md` Out-of-scope for the engineering
/// reasons and deferred trigger.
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
        }
    }

    /// Return the scope name.
    pub fn scope(&self) -> &Atom {
        &self.scope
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
        self.notify(node, &group, &[pid], &[]).await;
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
        // notify once with all added pids rather than per-pid.
        self.notify(node, &group, &pids, &[]).await;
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

    /// Return all known groups in this scope (local view only).
    ///
    /// Reference: `pg.erl::which_groups/1` lines 410-412.
    pub fn which_groups(&self) -> Vec<Term> {
        self.groups.keys().cloned().collect()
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

    /// Return all members of `group` (local view only; remote view deferred).
    ///
    /// OTP `group() :: term()` (pg.erl:168): any term value is a valid
    /// group key.
    ///
    /// Reference: `pg.erl::get_members/2` lines 357-375.
    pub fn get_members(&self, group: &Term) -> Vec<Pid> {
        self.get_local_members(group)
    }

    /// Process a single mailbox event from the host's own mailbox.
    ///
    /// Handles `MonitorDown` events (automatic pid removal on exit) and
    /// ignores all other event types.
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), PgHostError> {
        if let MailboxEvent::MonitorDown {
            ref_,
            target: _,
            reason: _,
        } = event
        {
            self.on_monitor_down(ref_, node).await;
        }
        // All other events are silently ignored by the pg host.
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
