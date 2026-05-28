//! [`PgHost`]: the main async pg scope participant type.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_tokio::{AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::PgHostError;

/// Local state for a single group.
#[derive(Default)]
struct GroupEntry {
    /// Member pids (with duplicates; OTP multi-join semantics).
    members: Vec<Pid>,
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
        self.groups.entry(group).or_default().members.push(pid);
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
        for pid in pids {
            self.ensure_monitored(node, pid.clone()).await?;
            self.groups
                .entry(group.clone())
                .or_default()
                .members
                .push(pid);
        }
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

        self.groups.retain(|_, entry| {
            entry.members.retain(|p| p != &pid);
            !entry.members.is_empty()
        });

        let _ = node;
    }
}
