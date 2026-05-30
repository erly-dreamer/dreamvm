//! [`PgHost`]: the main pg scope participant type, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).

use std::collections::HashMap;

use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::PgHostError;

/// `PgHostError` specialised to a substrate's error -- the return type of the
/// fallible `PgHost<S>` operations.
type SubErr<S> = PgHostError<<S as NodeSubstrate>::Error>;

/// Local state for a single group: tracks the list of member pids and
/// monitor references so departing pids are detected when they exit without
/// an explicit `leave` call.
#[derive(Default)]
struct GroupEntry {
    /// Ordered list of member pids, with duplicates preserved.
    ///
    /// OTP allows a process to join the same group multiple times; each join
    /// increments the membership count and each leave decrements it. We keep
    /// the full list (with duplicates) to match OTP semantics for `get_members`
    /// returning the right count.
    members: Vec<Pid>,
}

/// A local pg scope participant hosted on a
/// [`NodeSubstrate`](erly_node_substrate::NodeSubstrate).
///
/// `PgHost` tracks local process-group memberships, monitors member pids via
/// the substrate's `monitor` op, and automatically removes a pid from all its
/// groups when the pid exits. It implements the same local-node surface as OTP
/// `pg:join/3`, `pg:leave/3`, `pg:get_members/2`, `pg:get_local_members/2`, and
/// `pg:which_groups/1`, restricted to this node's local processes.
///
/// The host is generic over the substrate: the same logic serves
/// `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own cooperative
/// scheduler (e.g. DREAM). The generic surface ([`with_substrate`](Self::with_substrate),
/// [`join`](Self::join) / [`leave`](Self::leave) / ..., [`handle_event`](Self::handle_event))
/// runs over any substrate; the concrete blocking convenience
/// [`handle_mailbox_event`](Self::handle_mailbox_event) wrapper -- which converts
/// a `MailboxEvent` into a [`SubstrateEvent`] -- is provided for the concrete
/// `Node`.
///
/// # Peer broadcast: not implemented
///
/// The full OTP pg protocol broadcasts join/leave/sync/discover messages to
/// remote pg scope servers. This implementation is local-node only: no
/// messages are sent to remote nodes, and remote membership is not tracked.
/// See `docs/crates/erly-pg-host-blocking.md` Out-of-scope for the
/// engineering reasons and deferred trigger.
///
/// # Drive loop integration
///
/// `PgHost` does not own a thread. The consumer drives it by feeding
/// [`SubstrateEvent`]s into [`PgHost::handle_event`] (or, on the concrete
/// blocking `Node`, draining the mailbox and calling
/// [`PgHost::handle_mailbox_event`]) from their poll loop:
///
/// ```ignore
/// loop {
///     let _events = node.poll(timeout);
///     while let Ok(Some(event)) = pg_host.mailbox().try_recv() {
///         pg_host.handle_mailbox_event(event)?;
///     }
/// }
/// ```
///
/// # OTP version compatibility
///
/// Requires OTP 23+. The pg module shipped in OTP 23 as the replacement
/// for `pg2`. This crate implements OTP 23+ semantics. See
/// `docs/crates/erly-pg-host-blocking.md` for the pinned peer-OTP range.
pub struct PgHost<S: NodeSubstrate> {
    /// The scope name (e.g. `pg` for the default scope, or any atom).
    pub(crate) scope: Atom,
    /// The host's own local pid (used as the `from` in monitor calls, and as
    /// the locality reference: a member pid is local iff its node atom matches
    /// `self_pid`'s).
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the host's self pid. Opaque to the generic logic;
    /// used only by the concrete blocking driver to source events.
    pub(crate) mailbox: S::Mailbox,
    /// Per-group membership state.
    ///
    /// Key: group term encoded as `Term` (OTP allows `group() :: term()`).
    /// We use the `Atom` representation for the key since callers pass
    /// `Atom` at the API level; a generalized group key (arbitrary `Term`)
    /// is deferred -- see scope doc.
    groups: HashMap<Atom, GroupEntry>,
    /// Monitor ref -> the monitored pid.
    ///
    /// When a monitor fires, we look up which pid it was for and remove
    /// that pid from all its groups.
    monitor_map: HashMap<Ref, Pid>,
    /// Pid -> monitor ref (inverse of monitor_map, for deduplication).
    ///
    /// If a pid is already monitored (joined at least once), we reuse the
    /// same monitor rather than creating a duplicate.
    pid_to_ref: HashMap<Pid, Ref>,
}

impl<S: NodeSubstrate> PgHost<S> {
    /// Create a new `PgHost` for the given `scope_name` over `substrate`.
    ///
    /// Spawns a local pid for the host (with a non-trap-exit mailbox) so that
    /// `MonitorDown` events are delivered when monitored member pids exit.
    ///
    /// # Parameters
    ///
    /// - `substrate`: the node/scheduler to host the pg scope in.
    /// - `scope_name`: the scope atom (use `pg` for the OTP default scope,
    ///   or any atom for a custom scope).
    ///
    /// Returns `Err(Substrate(_))` if the substrate cannot spawn the host's own
    /// pid (infallible for `erly-node-blocking`'s `Node`; the trait surface is
    /// fallible for foreign substrates).
    pub fn with_substrate(substrate: &mut S, scope_name: Atom) -> Result<Self, SubErr<S>> {
        let (self_pid, mailbox) = substrate
            .spawn_local(SpawnOptions { trap_exit: false })
            .map_err(PgHostError::Substrate)?;
        Ok(Self {
            scope: scope_name,
            self_pid,
            mailbox,
            groups: HashMap::new(),
            monitor_map: HashMap::new(),
            pid_to_ref: HashMap::new(),
        })
    }

    /// Return the scope name.
    pub fn scope(&self) -> &Atom {
        &self.scope
    }

    /// Return a reference to the host's mailbox.
    ///
    /// The blocking consumer drives the host by calling `mailbox().try_recv()`
    /// or `mailbox().recv(timeout)` and passing events to
    /// [`PgHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut S::Mailbox {
        &mut self.mailbox
    }

    /// Join `pid` to `group`.
    ///
    /// The pid must be local to this node (OTP enforces
    /// `node(Pid) =:= node()`). Returns `Err(PgHostError::PidNotLocal)` if
    /// the pid's node does not match our node name.
    ///
    /// A pid may join the same group multiple times; `leave` must be called
    /// the same number of times to fully remove it from the group.
    ///
    /// If `pid` is not yet monitored by this scope host, a monitor is
    /// established so that the pid's departure triggers automatic removal
    /// from all its groups.
    ///
    /// Reference: `pg.erl::join/3` lines 222-226.
    pub fn join(&mut self, substrate: &mut S, group: Atom, pid: Pid) -> Result<(), SubErr<S>> {
        self.ensure_local(&pid)?;
        self.ensure_monitored(substrate, pid.clone())?;
        let entry = self.groups.entry(group).or_default();
        entry.members.push(pid);
        Ok(())
    }

    /// Join multiple pids to `group` in a single call.
    ///
    /// All pids must be local. If any pid is not local, returns
    /// `Err(PgHostError::PidNotLocal)` without modifying state.
    ///
    /// Reference: `pg.erl::join/3` with a list argument.
    pub fn join_many(
        &mut self,
        substrate: &mut S,
        group: Atom,
        pids: Vec<Pid>,
    ) -> Result<(), SubErr<S>> {
        for pid in &pids {
            self.ensure_local(pid)?;
        }
        for pid in pids {
            self.ensure_monitored(substrate, pid.clone())?;
            let entry = self.groups.entry(group.clone()).or_default();
            entry.members.push(pid);
        }
        Ok(())
    }

    /// Remove one occurrence of `pid` from `group`.
    ///
    /// Returns `Err(PgHostError::NotJoined)` if `pid` is not a member (or
    /// has already been fully removed). The pid must be local.
    ///
    /// If this was the last occurrence of `pid` in any group, the monitor
    /// is removed.
    ///
    /// Reference: `pg.erl::leave/3` lines 248-257.
    pub fn leave(&mut self, substrate: &mut S, group: &Atom, pid: &Pid) -> Result<(), SubErr<S>> {
        self.ensure_local(pid)?;

        let entry = self
            .groups
            .get_mut(group)
            .ok_or_else(|| PgHostError::NotJoined {
                group: group.clone(),
            })?;

        // Find and remove the first occurrence of `pid` in the member list.
        let pos =
            entry
                .members
                .iter()
                .position(|p| p == pid)
                .ok_or_else(|| PgHostError::NotJoined {
                    group: group.clone(),
                })?;
        entry.members.remove(pos);

        // If the group is now empty, remove it from the groups map.
        if entry.members.is_empty() {
            self.groups.remove(group);
        }

        // If this pid is no longer in any group, demonitor it.
        let still_member = self
            .groups
            .values()
            .any(|e| e.members.iter().any(|p| p == pid));
        if !still_member {
            self.remove_monitor(substrate, pid);
        }

        Ok(())
    }

    /// Remove multiple pids from `group` in a single call.
    ///
    /// Returns `Err(PgHostError::NotJoined)` if all pids are absent from the
    /// group. If at least one pid was removed, returns `Ok(())`. This matches
    /// OTP's behaviour where `leave/3` returns `not_joined` only when none of
    /// the pids in the list are members.
    ///
    /// Validation is two-pass: all pids are checked via `ensure_local` before
    /// any state mutation. This mirrors OTP `pg.erl::ensure_local/1` which
    /// iterates the entire list and throws at the first non-local pid before
    /// any ETS write occurs (`pg.erl:260-261`).
    ///
    /// Reference: `pg.erl::leave/3` list path, lines 258-267.
    pub fn leave_many(
        &mut self,
        substrate: &mut S,
        group: &Atom,
        pids: &[Pid],
    ) -> Result<(), SubErr<S>> {
        // Pass 1: validate all pids before touching state.
        for pid in pids {
            self.ensure_local(pid)?;
        }
        // Pass 2: mutate only after all pids have passed validation.
        let mut any_removed = false;
        for pid in pids {
            if let Ok(()) = self.leave(substrate, group, pid) {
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
    /// Groups with zero members are not returned (OTP removes the ETS row
    /// when the local member list drops to empty; we mirror this for local
    /// groups).
    ///
    /// Reference: `pg.erl::which_groups/1` lines 410-412.
    pub fn which_groups(&self) -> Vec<Atom> {
        self.groups.keys().cloned().collect()
    }

    /// Return the local members of `group`.
    ///
    /// Returns an empty list for an unknown group (OTP `get_local_members/2`
    /// catches the ETS `badarg` and returns `[]`).
    ///
    /// Because this host is local-only, `get_local_members` and `get_members`
    /// return the same list. The distinction only matters when remote nodes
    /// have joined members via the peer-broadcast path (deferred).
    ///
    /// Reference: `pg.erl::get_local_members/2` lines 380-398.
    pub fn get_local_members(&self, group: &Atom) -> Vec<Pid> {
        match self.groups.get(group) {
            Some(entry) => entry.members.clone(),
            None => vec![],
        }
    }

    /// Return all members of `group` (local + remote view).
    ///
    /// Because peer-broadcast is not implemented, this returns the same list
    /// as [`PgHost::get_local_members`]. A note is written in the scope doc
    /// so consumers understand this limitation.
    ///
    /// Reference: `pg.erl::get_members/2` lines 357-375.
    pub fn get_members(&self, group: &Atom) -> Vec<Pid> {
        self.get_local_members(group)
    }

    /// Process a single driver-fed [`SubstrateEvent`].
    ///
    /// The substrate-neutral event handler: a foreign driver (DREAM) produces
    /// `SubstrateEvent`s on its own scheduler and feeds each one here, exactly
    /// as the concrete blocking [`handle_mailbox_event`](Self::handle_mailbox_event)
    /// does after converting a `MailboxEvent`.
    ///
    /// Handles `MonitorDown` events (a monitored pid exited without calling
    /// `leave`): the pid is removed from all groups it belongs to, and groups
    /// that become empty are pruned. All other event variants are ignored --
    /// pg's only inbound signal is a member's departure.
    ///
    /// No substrate op is performed: a fired monitor is already consumed at the
    /// substrate (OTP delivers the DOWN and drops the monitor), so there is
    /// nothing to demonitor.
    pub fn handle_event(&mut self, event: SubstrateEvent) -> Result<(), SubErr<S>> {
        if let SubstrateEvent::MonitorDown { ref_, .. } = event {
            self.on_monitor_down(ref_);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Verify that `pid`'s node matches this node's name.
    ///
    /// OTP enforces local-only pids in join/leave operations. We mirror this
    /// by comparing the pid's node atom against the host's own pid's node atom
    /// -- the host's pid was allocated by the substrate, so its node atom *is*
    /// this node's name (no separate node-name accessor on the substrate is
    /// needed).
    fn ensure_local(&self, pid: &Pid) -> Result<(), SubErr<S>> {
        if pid.node() != self.self_pid.node() {
            return Err(PgHostError::PidNotLocal);
        }
        Ok(())
    }

    /// Establish a monitor for `pid` if one does not already exist.
    ///
    /// Pids that join multiple times or multiple groups reuse the same monitor
    /// reference. This avoids a `MonitorDown` storm for a pid that is in many
    /// groups.
    fn ensure_monitored(&mut self, substrate: &mut S, pid: Pid) -> Result<(), SubErr<S>> {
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

    /// Remove the monitor for `pid` (if any) and clean up index maps.
    fn remove_monitor(&mut self, substrate: &mut S, pid: &Pid) {
        if let Some(ref_) = self.pid_to_ref.remove(pid) {
            self.monitor_map.remove(&ref_);
            let _ = substrate.demonitor(self.self_pid.clone(), ref_);
        }
    }

    /// React to a `MonitorDown` event: remove the exiting pid from all groups.
    ///
    /// The monitor that fired is already consumed at the substrate, so this
    /// only cleans up the host's own index maps and group membership.
    fn on_monitor_down(&mut self, ref_: Ref) {
        let pid = match self.monitor_map.remove(&ref_) {
            Some(p) => p,
            None => return, // stale monitor; ignore
        };
        self.pid_to_ref.remove(&pid);

        // Remove `pid` from all groups; prune empty groups.
        self.groups.retain(|_, entry| {
            entry.members.retain(|p| p != &pid);
            !entry.members.is_empty()
        });
    }
}

// ---------------------------------------------------------------------------
// Concrete blocking convenience driver (`impl PgHost<Node>`).
//
// The only `Node`-specific surface: the mailbox-event entry point that maps a
// concrete `MailboxEvent` onto the substrate-neutral `handle_event`. A foreign
// substrate produces `SubstrateEvent`s directly and calls `handle_event`.
// ---------------------------------------------------------------------------

use erly_node_blocking::{MailboxEvent, Node, NodeError};

impl PgHost<Node> {
    /// Process a single mailbox event from the host's own mailbox.
    ///
    /// The blocking consumer calls this in their poll loop after draining the
    /// mailbox. It converts the concrete [`MailboxEvent`] into a
    /// [`SubstrateEvent`] (via the `From` bridge in `erly-node-blocking`) and
    /// threads it through the substrate-neutral [`handle_event`](Self::handle_event).
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
    ) -> Result<(), PgHostError<NodeError>> {
        self.handle_event(SubstrateEvent::from(event))
    }
}
