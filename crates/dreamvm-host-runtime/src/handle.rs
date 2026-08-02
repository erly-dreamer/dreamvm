//! [`PgHostHandle`]: the asynchronous API the pg BIFs drive, plus
//! [`SupervisedPgHost`], the `RustProcess` that ties the host task's lifecycle
//! to a DREAM process.
//!
//! # The bridge, end to end
//!
//! ```text
//!          scheduler / async caller              async host task
//!   ----------------------------------    -----------------------------
//!   PgHostHandle::join(...)  -> cmd ->     command_rx.recv()
//!                            <- reply -    oneshot (await)
//!                                          pg.join(...) / notify / broadcast
//!   scheduler.drain_events() <- HostEvent  scope mailbox -> std::mpsc
//! ```
//!
//! - Commands flow over a `tokio::sync::mpsc` (the caller enqueues
//!   synchronously; the async task `recv`s). Query commands carry a `oneshot`
//!   reply exposed as a future. Enqueue-before-return is load-bearing: once an
//!   operation is admitted, dropping its completion does not cancel the host
//!   side effect.
//! - Notifications flow back over a `std::sync::mpsc` the scheduler drains
//!   ([`PgHostHandle::drain_events`]), modelled on the active-mode
//!   socket_delivery path.
//!
//! Each scope the task serves is backed by a real DREAM process; the `task`
//! module documents why, and why every scope owns its own substrate.

use std::future::Future;
use std::sync::Arc;
use std::sync::mpsc::{Receiver as StdReceiver, Sender as StdSender, channel as std_channel};

use dreamvm_atom_table::AtomTable;
use dreamvm_node_substrate::HostOpSender;
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator};
use dreamvm_sched::{Scheduler, SpawnChildRequest};
use dreamvm_term::{
    Pid as DreamPid, Ref as DreamRef, Term, VmActiveIdentityError, VmIdentityDomain, VmWireIdentity,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::command::{HostCommand, HostEvent, PgOutbound, ScopeSnapshot};
use crate::error::HostRuntimeError;
use crate::task::{self, PgInbound};

/// The scheduler-side channels and shared tables the pg host needs to give each
/// scope a real resident process.
///
/// Every pg scope is a process in the scheduler's `ProcessTable`: that is what
/// makes its member monitors fire, its scope-name registration land, and its
/// outbound protocol sends carry an authoritative sender (see the `task`
/// module's construction notes). Building one therefore needs both the trusted
/// host-effect lane (`host_op_tx`) and the scheduler-owned spawn lane
/// (`spawn_child_tx`); the pid generator and atom table are the VM-scoped
/// authorities every substrate mints and converts through.
///
/// Build one with [`PgSchedulerWiring::from_scheduler`] rather than by hand
/// wherever a `Scheduler` is in reach.
#[derive(Clone)]
pub struct PgSchedulerWiring {
    /// Trusted native-host effect lane.
    pub host_op_tx: HostOpSender,
    /// VM-scoped pid generator.
    pub pid_gen: Arc<PidGenerator>,
    /// VM-scoped atom table.
    pub atom_table: Arc<AtomTable>,
    /// Scheduler-owned child-spawn lane: each scope's resident process is
    /// created through it.
    pub spawn_child_tx: StdSender<SpawnChildRequest>,
}

impl PgSchedulerWiring {
    /// Take every lane from one scheduler, so the pg host and the thing that
    /// drains its effects are guaranteed to be the same VM.
    #[must_use]
    pub fn from_scheduler(scheduler: &Scheduler) -> Self {
        Self {
            host_op_tx: scheduler.host_op_sender(),
            pid_gen: scheduler.arc_pid_gen(),
            atom_table: scheduler.arc_atom_table(),
            spawn_child_tx: scheduler.spawn_child_sender(),
        }
    }
}

/// A nonblocking handle onto the supervised pg host task.
///
/// Clone cheaply: every clone shares the same command channel into the one host
/// task. The pg BIF surface holds a handle and drives the local pg BIFs
/// (`join` / `leave` / `monitor_scope` / `monitor` / `demonitor` /
/// `get_members` / `which_groups` / `get_local_members`); the node coordinator
/// drives the peer-event entry points.
///
/// Query methods enqueue their command synchronously and return a future for
/// the reply. They never drive a Tokio runtime or block the calling thread.
/// Dropping the returned future abandons only the reply; the admitted host
/// operation still runs.
#[derive(Clone)]
pub struct PgHostHandle {
    /// Outbound command channel into the host task.
    command_tx: UnboundedSender<HostCommand>,
    /// The VM authority which owns every identity the host creates.
    identity_domain: VmIdentityDomain,
    /// Exact distributed incarnation captured when the host was created.
    bound_identity: VmWireIdentity,
    /// The default scope (the atom passed to [`Self::spawn_in_domain`],
    /// conventionally
    /// `pg`). The scope-free convenience methods (`join` / `get_members` / ...)
    /// target this scope; the scope-explicit `*_in` methods take their own. The
    /// default scope is pre-created in the host task so single-scope consumers
    /// (Phoenix.PubSub uses the default `pg` scope) are unchanged.
    default_scope: Atom,
}

impl PgHostHandle {
    /// Spawn the host task on `runtime` and return the driving handle plus the
    /// event receiver the scheduler drains.
    ///
    /// Each pg scope the host serves is a real process in `wiring`'s scheduler:
    /// the task spawns one through the scheduler's child-spawn lane and builds
    /// that scope's registry and substrate around the resulting resident pid.
    /// That is what makes the scope's member monitors fire, its scope-name
    /// registration land, and its outbound protocol sends carry an
    /// authoritative sender. The `task` module documents why nothing weaker
    /// works.
    ///
    /// `scope` is the *default* scope (conventionally `pg`, matching OTP's
    /// `pg:start_link/0` default scope). It is the scope the scope-free
    /// convenience methods target, and it is created as the host task starts.
    /// Additional scopes are created on demand inside the host task the first
    /// time a scope-explicit `*_in` method names them, so a single spawned host
    /// serves every scope: one independent registry per scope name, exactly as
    /// OTP `pg`'s multiple `pg:start_link(Scope)` servers are independent.
    ///
    /// `identity_domain` must be the domain `wiring`'s scheduler mints from, and
    /// must already have an active, nonzero distribution incarnation. A host
    /// cannot be rebound after distribution restarts: shut it down and create a
    /// fresh host for the new incarnation.
    ///
    /// # Returns
    ///
    /// The driving handle, the membership-notification receiver
    /// ([`PgHostEvents`], the scheduler drains it), and the outbound-protocol
    /// receiver ([`PgOutboundEvents`]).
    ///
    /// # Errors
    ///
    /// Returns [`HostRuntimeError::IdentityDormant`] or
    /// [`HostRuntimeError::IdentityTerminal`] when the domain is not active.
    pub fn spawn_in_domain(
        identity_domain: VmIdentityDomain,
        scope: Atom,
        wiring: PgSchedulerWiring,
        runtime: Handle,
    ) -> Result<(Self, PgHostEvents, PgOutboundEvents), HostRuntimeError> {
        let bound_identity = active_identity(&identity_domain)?;

        let (command_tx, command_rx) = unbounded_channel::<HostCommand>();
        let (event_tx, event_rx): (StdSender<HostEvent>, StdReceiver<HostEvent>) = std_channel();
        // The outbound-capture leg retired with the host's private erly node:
        // each scope's substrate now queues its `discover` / `local_data` /
        // `update` sends straight into the scheduler's own distribution queue
        // (`HostOp::Send` with a remote `SendDest`), so re-emitting them through
        // the coordinator would send each twice. The receiver stays so the
        // coordinator's drain compiles and runs unchanged; it simply has nothing
        // to carry. See [`PgOutboundEvents`].
        let (outbound_tx, outbound_rx): (StdSender<PgOutbound>, StdReceiver<PgOutbound>) =
            std_channel();
        drop(outbound_tx);

        // P2 exit-to-peers: unlike the mint-pid-first hosts (file/code/io/
        // global/net_kernel/erpc), the pg host's BEAM-visible ProcessTable pid
        // is NOT minted here -- it is minted caller-side by wrapping this handle
        // in a `SupervisedPgHost` and calling `spawn_rust_process` AFTER
        // `spawn_in_domain()` returns and this task has already started. So there is no
        // pid to hand the watcher at task-start, and pg stays log-only on a
        // panic for now. Closing this needs a mint-pid-first restructure of the
        // pg spawn path (see the A1 report); `None` keeps today's behaviour.
        let default_scope = scope.clone();
        crate::supervise::spawn_supervised(
            &runtime,
            "pg",
            None,
            task::run(
                default_scope.clone(),
                wiring,
                command_rx,
                PgInbound::new(),
                event_tx,
            ),
        );

        Ok((
            Self {
                command_tx,
                identity_domain,
                bound_identity,
                default_scope,
            },
            PgHostEvents { rx: event_rx },
            PgOutboundEvents { rx: outbound_rx },
        ))
    }

    /// The default scope this handle's scope-free methods target (the atom
    /// passed to [`Self::spawn_in_domain`], conventionally `pg`).
    pub fn default_scope(&self) -> &Atom {
        &self.default_scope
    }

    /// The VM identity authority to which this host is bound.
    #[doc(hidden)]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Validate that this host belongs to `identity_domain` and still matches
    /// its active distribution incarnation.
    #[doc(hidden)]
    pub fn validate_identity_domain(
        &self,
        identity_domain: &VmIdentityDomain,
    ) -> Result<(), HostRuntimeError> {
        if !self.identity_domain.same_vm(identity_domain) {
            return Err(HostRuntimeError::ForeignIdentityDomain);
        }
        self.ensure_current_binding()
    }

    /// `pg:join(Scope, Group, PidOrPids)` -- add `pids` to `group` in `scope`
    /// atomically.
    ///
    /// The returned future resolves after the host task applies the join (a single
    /// `PgHost::join_many`, OTP-atomic over the whole add set). A non-local
    /// pid surfaces as the typed [`HostRuntimeError::PidNotLocal`] carrying the
    /// offending pid, so the BIF can build OTP's `error:{nolocal, Pid}`. `scope`
    /// names the independent registry to join in; an unknown scope is created
    /// on first use.
    ///
    /// # Errors
    ///
    /// Returns `Err(HostRuntimeError::IdentityDormant)` or
    /// `Err(HostRuntimeError::IdentityTerminal)` when this handle's identity
    /// domain has no active distribution incarnation. Returns
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })` when
    /// distribution has restarted under a new incarnation since this handle
    /// was bound. Returns `Err(HostRuntimeError::HostGone)` once the host
    /// task has stopped (command or reply channel closed). Returns
    /// `Err(HostRuntimeError::PidNotLocal { pid })` when `pids` contains a
    /// pid that is not local to this node -- `PgHost::join_many` validates
    /// every pid before applying the batch. Any other underlying
    /// `PgHostError` (a substrate failure) surfaces as
    /// `Err(HostRuntimeError::Host { reason })`.
    pub fn join_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        pids: Vec<DreamPid>,
    ) -> impl Future<Output = Result<(), HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::Join {
            scope,
            group,
            pids: pids.into_iter().map(|pid| pid.to_erly()).collect(),
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)?
        }
    }

    /// `pg:join/3` against the default scope. See [`Self::join_in`].
    pub fn join(
        &self,
        group: EtfTerm,
        pids: Vec<DreamPid>,
    ) -> impl Future<Output = Result<(), HostRuntimeError>> + Send + 'static {
        self.join_in(self.default_scope.clone(), group, pids)
    }

    /// `pg:leave(Scope, Group, PidOrPids)` -- remove `pids` from `group` in
    /// `scope`.
    ///
    /// Returns `Ok(true)` when at least one pid was removed, `Ok(false)` when
    /// none of the pids were members (OTP `not_joined`), via a single
    /// `PgHost::leave_many`. A non-local pid surfaces as the typed
    /// [`HostRuntimeError::PidNotLocal`].
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]:
    /// `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`,
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })`, or
    /// `Err(HostRuntimeError::HostGone)`. Returns
    /// `Err(HostRuntimeError::PidNotLocal { pid })` when `pids` contains a
    /// non-local pid. `PgHost::leave_many` reporting that none of `pids`
    /// were members (OTP's `not_joined`) is not an error here -- it resolves
    /// `Ok(false)`. Any other underlying `PgHostError` surfaces as
    /// `Err(HostRuntimeError::Host { reason })`.
    pub fn leave_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        pids: Vec<DreamPid>,
    ) -> impl Future<Output = Result<bool, HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::Leave {
            scope,
            group,
            pids: pids.into_iter().map(|pid| pid.to_erly()).collect(),
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)?
        }
    }

    /// `pg:leave/3` against the default scope. See [`Self::leave_in`].
    pub fn leave(
        &self,
        group: EtfTerm,
        pids: Vec<DreamPid>,
    ) -> impl Future<Output = Result<bool, HostRuntimeError>> + Send + 'static {
        self.leave_in(self.default_scope.clone(), group, pids)
    }

    /// `pg:monitor_scope(Scope)` -- subscribe `subscriber` to every group in
    /// `scope`.
    ///
    /// Returns the fresh monitor `Ref` and the current scope snapshot. Future
    /// membership changes arrive as [`HostEvent`]s (drained via
    /// [`PgHostEvents`]) carrying this `Ref`.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]. The host
    /// subscribes the scope's own resident pid, not `subscriber`, as
    /// `PgHost::monitor_scope`'s locality check target -- that pid is always
    /// local to this node, so this cannot fail with
    /// [`HostRuntimeError::PidNotLocal`] in practice. The realistic
    /// remaining failure is the underlying substrate `monitor` call, which
    /// surfaces as `Err(HostRuntimeError::Host { reason })`.
    pub fn monitor_scope_in(
        &self,
        scope: Atom,
        subscriber: ErlPid,
    ) -> impl Future<Output = Result<(ErlRef, ScopeSnapshot), HostRuntimeError>> + Send + 'static
    {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::MonitorScope {
            scope,
            subscriber,
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)?
        }
    }

    /// `pg:monitor_scope/1` against the default scope. See
    /// [`Self::monitor_scope_in`].
    pub fn monitor_scope(
        &self,
        subscriber: ErlPid,
    ) -> impl Future<Output = Result<(ErlRef, ScopeSnapshot), HostRuntimeError>> + Send + 'static
    {
        self.monitor_scope_in(self.default_scope.clone(), subscriber)
    }

    /// `pg:monitor(Scope, Group)` -- subscribe `subscriber` to one group in
    /// `scope`.
    ///
    /// Returns the fresh monitor `Ref` and the group's current members.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]. The host
    /// subscribes the scope's own resident pid, not `subscriber`, as
    /// `PgHost::monitor`'s locality check target -- that pid is always local
    /// to this node, so this cannot fail with
    /// [`HostRuntimeError::PidNotLocal`] in practice. The realistic
    /// remaining failure is the underlying substrate `monitor` call, which
    /// surfaces as `Err(HostRuntimeError::Host { reason })`.
    pub fn monitor_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> impl Future<Output = Result<(ErlRef, Vec<ErlPid>), HostRuntimeError>> + Send + 'static
    {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::Monitor {
            scope,
            group,
            subscriber,
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)?
        }
    }

    /// `pg:monitor/2` against the default scope. See [`Self::monitor_in`].
    pub fn monitor(
        &self,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> impl Future<Output = Result<(ErlRef, Vec<ErlPid>), HostRuntimeError>> + Send + 'static
    {
        self.monitor_in(self.default_scope.clone(), group, subscriber)
    }

    /// `pg:demonitor(Scope, Ref)` -- stop the subscription `ref_` in `scope`.
    ///
    /// Returns `true` if a subscription was removed, `false` for an unknown ref.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]:
    /// `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`,
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })`, or
    /// `Err(HostRuntimeError::HostGone)`. The host-side `PgHost::demonitor`
    /// step is infallible (it only reports whether a subscription existed),
    /// so this method never returns a host-task error once the command is
    /// admitted.
    pub fn demonitor_in(
        &self,
        scope: Atom,
        ref_: DreamRef,
    ) -> impl Future<Output = Result<bool, HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::Demonitor {
            scope,
            ref_: ref_.to_erly(),
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)
        }
    }

    /// `pg:demonitor/2` against the default scope. See [`Self::demonitor_in`].
    pub fn demonitor(
        &self,
        ref_: DreamRef,
    ) -> impl Future<Output = Result<bool, HostRuntimeError>> + Send + 'static {
        self.demonitor_in(self.default_scope.clone(), ref_)
    }

    /// `pg:get_members(Scope, Group)` -- all members across `scope`'s overlay.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]:
    /// `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`,
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })`, or
    /// `Err(HostRuntimeError::HostGone)`. The host-side read
    /// (`PgHost::get_members`) is infallible -- an unknown group answers
    /// `[]`, matching OTP's `pg:get_members/2` -- so this method never
    /// returns a host-task error once the command is admitted.
    pub fn get_members_in(
        &self,
        scope: Atom,
        group: EtfTerm,
    ) -> impl Future<Output = Result<Vec<ErlPid>, HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::GetMembers {
            scope,
            group,
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)
        }
    }

    /// `pg:get_members/2` against the default scope. See [`Self::get_members_in`].
    pub fn get_members(
        &self,
        group: EtfTerm,
    ) -> impl Future<Output = Result<Vec<ErlPid>, HostRuntimeError>> + Send + 'static {
        self.get_members_in(self.default_scope.clone(), group)
    }

    /// `pg:get_local_members(Scope, Group)` -- members on this node in `scope`.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]:
    /// `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`,
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })`, or
    /// `Err(HostRuntimeError::HostGone)`. The host-side read
    /// (`PgHost::get_local_members`) is infallible -- an unknown group
    /// answers `[]` -- so this method never returns a host-task error once
    /// the command is admitted.
    pub fn get_local_members_in(
        &self,
        scope: Atom,
        group: EtfTerm,
    ) -> impl Future<Output = Result<Vec<ErlPid>, HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::GetLocalMembers {
            scope,
            group,
            reply,
        });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)
        }
    }

    /// `pg:get_local_members/2` against the default scope. See
    /// [`Self::get_local_members_in`].
    pub fn get_local_members(
        &self,
        group: EtfTerm,
    ) -> impl Future<Output = Result<Vec<ErlPid>, HostRuntimeError>> + Send + 'static {
        self.get_local_members_in(self.default_scope.clone(), group)
    }

    /// `pg:which_groups(Scope)` -- all known groups in `scope` (local + remote).
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as [`Self::join_in`]:
    /// `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`,
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })`, or
    /// `Err(HostRuntimeError::HostGone)`. The host-side read
    /// (`PgHost::which_groups`) is infallible, so this method never returns
    /// a host-task error once the command is admitted.
    pub fn which_groups_in(
        &self,
        scope: Atom,
    ) -> impl Future<Output = Result<Vec<EtfTerm>, HostRuntimeError>> + Send + 'static {
        let (reply, rx) = oneshot::channel();
        let admitted = self.send(HostCommand::WhichGroups { scope, reply });
        async move {
            admitted?;
            rx.await.map_err(|_| HostRuntimeError::HostGone)
        }
    }

    /// `pg:which_groups/1` against the default scope. See [`Self::which_groups_in`].
    pub fn which_groups(
        &self,
    ) -> impl Future<Output = Result<Vec<EtfTerm>, HostRuntimeError>> + Send + 'static {
        self.which_groups_in(self.default_scope.clone())
    }

    /// Cancel every subscription owned by an exited DREAM process.
    ///
    /// This is fire-and-forget and is ordered behind commands already admitted
    /// through this handle. In particular, a `Monitor` command is enqueued
    /// before its completion future is returned, so an immediate process exit
    /// cannot let the later subscription escape this cleanup.
    #[doc(hidden)]
    pub fn subscriber_down(&self, pid: DreamPid) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::SubscriberDown { pid: pid.to_erly() })
    }

    /// Register `scope` under its name and enter peer-broadcast mode
    /// (`PgHost::enable_peer_broadcast`).
    ///
    /// Call once per scope at host start, *after* the DREAM-side scope name is
    /// registered in the `ProcessTable` so inbound REG_SEND to the scope name
    /// reaches this host. Fire-and-forget: the discover/local_data exchange
    /// completes asynchronously over DREAM's distribution (inbound terms arrive
    /// via [`PgHostHandle::peer_message_in`]).
    ///
    /// # Errors
    ///
    /// Returns `Err(HostRuntimeError::IdentityDormant)`,
    /// `Err(HostRuntimeError::IdentityTerminal)`, or
    /// `Err(HostRuntimeError::IdentityIncarnationMismatch { .. })` under the
    /// same identity conditions as [`Self::join_in`], or
    /// `Err(HostRuntimeError::HostGone)` if the command channel is already
    /// closed. This call is fire-and-forget: `Ok(())` means the command was
    /// admitted, not that peer broadcast enabled successfully.
    pub fn enable_peer_broadcast_in(&self, scope: Atom) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::EnablePeerBroadcast { scope })
    }

    /// Enable peer broadcast for the default scope. See
    /// [`Self::enable_peer_broadcast_in`].
    ///
    /// # Errors
    ///
    /// See [`Self::enable_peer_broadcast_in`].
    pub fn enable_peer_broadcast(&self) -> Result<(), HostRuntimeError> {
        self.enable_peer_broadcast_in(self.default_scope.clone())
    }

    /// Feed an inbound pg protocol term (a REG_SEND to `scope`'s name that
    /// arrived over DREAM's distribution) into that scope's peer-broadcast state
    /// machine (`PgHost::handle_peer_message`).
    ///
    /// Fire-and-forget. Driven by `SupervisedPgHost::handle_message` (the DREAM
    /// process registered under the scope name converts the inbound DREAM term
    /// to ETF and calls this) -- or by C7's node-coordinator inbound router.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as
    /// [`Self::enable_peer_broadcast_in`]. Fire-and-forget: `Ok(())` means
    /// the command was admitted, not that the host accepted `term` as a
    /// protocol message (a non-protocol term is dropped inside the host).
    pub fn peer_message_in(&self, scope: Atom, term: EtfTerm) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerMessage { scope, term })
    }

    /// Feed an inbound pg protocol term to the default scope. See
    /// [`Self::peer_message_in`].
    ///
    /// # Errors
    ///
    /// See [`Self::peer_message_in`].
    pub fn peer_message(&self, term: EtfTerm) -> Result<(), HostRuntimeError> {
        self.peer_message_in(self.default_scope.clone(), term)
    }

    fn tracked_peer_message(&self, term: PendingMessage<EtfTerm>) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::TrackedPeerMessage {
            scope: self.default_scope.clone(),
            term,
        })
    }

    /// Tell the host a local member process exited: reap it from every group
    /// in every scope and fire the resulting `leave` notifications.
    ///
    /// Fire-and-forget, and no longer the primary route: each scope monitors
    /// its members from its own resident pid, so the scheduler's `{'DOWN', ...}`
    /// reaches the registry on its own. This stays as the explicit entry point
    /// for a caller that observed the exit itself, and is idempotent against
    /// that route -- whichever arrives second finds nothing left to remove.
    /// Maps to `PgHost::leave` per group, which removes the local occurrences
    /// and notifies subscribers, mirroring OTP's
    /// `handle_info({'DOWN', ...})` for a member process.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as
    /// [`Self::enable_peer_broadcast_in`]. Fire-and-forget: `Ok(())` means
    /// the command was admitted, not that any group membership was actually
    /// removed.
    pub fn member_down(&self, pid: DreamPid) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::MemberDown { pid: pid.to_erly() })
    }

    /// Tell the host a cluster peer connected: probe it so the overlay syncs.
    ///
    /// Fire-and-forget (the discover/local_data exchange completes
    /// asynchronously). Driven by the node coordinator's peer-connect path.
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as
    /// [`Self::enable_peer_broadcast_in`]. Fire-and-forget: `Ok(())` means
    /// the command was admitted, not that the discover/local_data exchange
    /// with `peer_node` completed.
    pub fn peer_connected(&self, peer_node: &NodeName) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerConnected {
            peer_node: peer_node.clone(),
        })
    }

    /// Tell the host a cluster peer disconnected: drop its overlay contribution.
    ///
    /// Fire-and-forget. Driven by the node coordinator's nodedown path (C4).
    ///
    /// # Errors
    ///
    /// Same identity and channel errors as
    /// [`Self::enable_peer_broadcast_in`]. Fire-and-forget: `Ok(())` means
    /// the command was admitted, not that the overlay's contribution from
    /// `peer_node` was actually dropped.
    pub fn peer_disconnected(&self, peer_node: &NodeName) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerDisconnected {
            peer_node: peer_node.clone(),
        })
    }

    /// Send a [`HostCommand::Shutdown`], stopping the host task.
    ///
    /// Called by the supervising [`SupervisedPgHost`] on its own exit so the
    /// host's lifecycle is tied to the DREAM process.
    pub fn shutdown(&self) {
        let _ = self.command_tx.send(HostCommand::Shutdown);
    }

    /// Push a command, mapping a closed channel to [`HostRuntimeError::HostGone`].
    fn send(&self, cmd: HostCommand) -> Result<(), HostRuntimeError> {
        self.ensure_current_binding()?;
        self.command_tx
            .send(cmd)
            .map_err(|_| HostRuntimeError::HostGone)
    }

    fn ensure_current_binding(&self) -> Result<(), HostRuntimeError> {
        let current = active_identity(&self.identity_domain)?;
        if current != self.bound_identity {
            return Err(HostRuntimeError::IdentityIncarnationMismatch {
                bound_node: self.bound_identity.node().clone(),
                bound_creation: self.bound_identity.creation(),
                current_node: current.node().clone(),
                current_creation: current.creation(),
            });
        }
        Ok(())
    }
}

fn active_identity(domain: &VmIdentityDomain) -> Result<VmWireIdentity, HostRuntimeError> {
    let identity = domain.active_wire_identity().map_err(|error| match error {
        VmActiveIdentityError::Dormant => HostRuntimeError::IdentityDormant,
        VmActiveIdentityError::Terminal => HostRuntimeError::IdentityTerminal,
    })?;
    if identity.creation() == 0 {
        return Err(HostRuntimeError::IdentityDormant);
    }
    Ok(identity)
}

/// The scheduler-side receiver for membership notifications.
///
/// The scheduler drains this each slot via [`PgHostEvents::drain`] (the
/// analogue of `dreamvm_resources::socket_delivery::drain`), converts each
/// [`HostEvent`] to a DREAM term, and enqueues it into the subscriber's
/// mailbox. That conversion and enqueue belong with the native pg host's
/// scheduler-runtime installation and the `pg_monitor` verb.
pub struct PgHostEvents {
    rx: StdReceiver<HostEvent>,
}

impl PgHostEvents {
    /// Drain all currently-buffered membership notifications. Never blocks.
    ///
    /// Returns the events in arrival order. An empty `Vec` means no
    /// notifications are pending (or the host task has stopped).
    pub fn drain(&self) -> Vec<HostEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            out.push(event);
        }
        out
    }
}

/// The coordinator-side receiver for the host's self-initiated outbound pg
/// protocol sends ([`PgOutbound`]).
///
/// The node coordinator (`dreamvm-node`) drains this each service cycle and
/// re-emits each [`PgOutbound`] as a `DOP_REG_SEND` to the scope name on the
/// peer over DREAM's distribution.
///
/// # Currently empty by construction
///
/// This existed because the host's own erly node had no peer transport: it
/// dropped every `discover` / `local_data` / `update` the registry sent, and the
/// coordinator had to re-emit them from a capture queue.
/// Now that each scope drives DREAM's substrate directly, those sends are
/// `HostOp::Send` values with a remote `SendDest` and enter the same
/// distribution queue a BEAM `!` uses. Feeding this channel as well would put
/// each protocol term on the wire twice, so nothing is fed into it. The type and
/// the coordinator's drain remain so the wiring is unchanged while the
/// coordinator-side retirement lands separately.
pub struct PgOutboundEvents {
    rx: StdReceiver<PgOutbound>,
}

impl PgOutboundEvents {
    /// Drain all currently-buffered outbound pg sends. Never blocks.
    ///
    /// Returns the sends in arrival order. An empty `Vec` means none are
    /// pending (or the host task has stopped).
    pub fn drain(&self) -> Vec<PgOutbound> {
        let mut out = Vec::new();
        while let Ok(send) = self.rx.try_recv() {
            out.push(send);
        }
        out
    }
}

/// A `RustProcess` that supervises the pg host task: its lifecycle owns the
/// task's lifecycle.
///
/// Spawned via `dreamvm_rust_process::spawn_rust_process`, this appears in the
/// DREAM `ProcessTable` with a real pid. Its `RustProcessHost` drives it; when
/// the host process exits (via `RustProcessHost::exit`, or the GC drop hook
/// firing on the wrapping `Resource`), `Drop` sends a [`HostCommand::Shutdown`]
/// so the async task stops and every scope's registry is dropped with it. That
/// is the start/link/monitor/shutdown/restart-on-crash tie the scope doc
/// requires: the host task lives exactly as long as this DREAM process.
///
/// Each scope monitors its own group members from its own resident process and
/// removes them when it observes `DOWN`; a scope's mail therefore reaches the
/// host task without passing through this process. Membership notifications are
/// exposed separately through [`PgHostEvents`](crate::PgHostEvents) for the
/// scheduler to deliver.
pub struct SupervisedPgHost {
    handle: PgHostHandle,
    pending: PendingMessageTracker,
}

impl SupervisedPgHost {
    /// Wrap an already-spawned host handle in a supervisable process.
    ///
    /// The returned value is passed to
    /// `dreamvm_rust_process::spawn_rust_process` to register it in the
    /// `ProcessTable` and obtain its supervising `RustProcessHost`. C7 then
    /// registers the scope name to this process's pid in the `ProcessTable`, so
    /// an inbound REG_SEND to the scope name lands in this process's mailbox and
    /// its `RustProcess` implementation forwards the message to the host.
    ///
    pub fn new(handle: PgHostHandle) -> Self {
        Self {
            handle,
            pending: PendingMessageTracker::new(),
        }
    }

    /// Return a clone of the host's driving handle.
    pub fn handle(&self) -> PgHostHandle {
        self.handle.clone()
    }
}

impl Drop for SupervisedPgHost {
    /// On process exit (explicit `exit()` or GC drop hook), stop the host task.
    ///
    /// The async task also stops if every `PgHostHandle` clone is dropped (the
    /// command channel closes); this is the deterministic shutdown when the
    /// supervising process goes away while a BIF still holds a handle clone.
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedPgHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound pg protocol message into the host (C7 inbound path).
    ///
    /// The scope name is registered in the `ProcessTable` -> this process's pid,
    /// so `dreamvm_distribution::router` delivers an inbound REG_SEND to the
    /// scope name as a `MailboxEvent::Message` here. We convert the DREAM term
    /// to an `erly_etf::Term` and hand it to the host via the handle, which
    /// drives `PgHost::handle_peer_message` (the discover / local_data / update
    /// state machine). A non-protocol term is dropped inside the host
    /// (`handle_peer_message` returns `false`); a term that does not convert to
    /// ETF is dropped here. Returns no reply terms: the host's own
    /// notifications flow out via `PgHostEvents`, not as `handle_message`
    /// replies.
    ///
    /// OTP mapping: the scope gen_server's `handle_info/2` for inbound
    /// discover / local_data / update messages (`data_publisher.erl`).
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        // A term the converter cannot represent is not a pg protocol message;
        // dropping it is correct (the host would reject it anyway).
        if let Ok(etf) = dreamvm_distribution::term_conv::dream_to_etf(&msg) {
            let _ = self.handle.tracked_peer_message(self.pending.track(etf));
        }
        Vec::new()
    }
}
