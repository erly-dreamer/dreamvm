//! [`SupervisorHost`]: the substrate-generic supervisor tree state machine.
//!
//! The host logic is generic over [`NodeSubstrate`] and parameterized by the
//! mailbox type `M` (the supervisor owns the registered pid's mailbox, which
//! a substrate guard cannot always thread through the struct). Every
//! substrate operation (spawn / monitor / demonitor / exit) goes through the
//! trait, so the same supervisor serves synchronous, async, and
//! cooperative-scheduler runtimes.
//!
//! ## Starters live with the driver
//!
//! The code that starts a child lives with the driver, not in this module:
//! a synchronous driver calls a plain function, an async one awaits a future,
//! and no single signature works for both. The host therefore stores
//! metadata-only [`ChildSpec`]s and asks the driver to start children via the
//! [`next_pending_start`](SupervisorHost::next_pending_start) /
//! [`apply_start_result`](SupervisorHost::apply_start_result) protocol.
//!
//! ## Synchronous shutdown as a resumable state machine
//!
//! OTP's `supervisor` blocks in a selective receive inside its `gen_server`
//! callback while a child is shutting down (`shutdown/1`,
//! `supervisor.erl:1609-1657`). `NodeSubstrate` carries no `recv` by design, so
//! the host cannot block inside its generic logic. Instead, a termination that
//! must wait for a child's DOWN is modelled as a `PendingTermination`: the
//! generic logic *sends the exit signal* (`substrate.exit`) and records the
//! awaited child, then **returns to the driver**. When the awaited
//! `MonitorDown` is fed back in via [`handle_event`](SupervisorHost::handle_event),
//! the state machine advances: it terminates the next child in the sequence or
//! runs the deferred completion (drop temporaries, then queue the survivors
//! for the driver to start via `next_pending_start`).

use std::collections::{HashMap, VecDeque};

use crate::substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::supervisor::error::SupervisorHostError;
use crate::supervisor::event::SupervisorEvent;
use crate::supervisor::restart::{AutoShutdown, IntensityTracker, RestartStrategy};
use crate::supervisor::spec::{
    ChildEntry, ChildSpec, ChildState, ChildType, Modules, RestartType, Shutdown,
};

/// Shorthand for the crate error specialised to a substrate's error type.
type SubErr<S> = SupervisorHostError<<S as NodeSubstrate>::Error>;

/// A child whose termination has been requested: its exit signal was sent and
/// the supervisor is awaiting its `MonitorDown`.
struct AwaitingChild {
    /// Index into `children`.
    idx: usize,
    /// The child's pid.
    pid: Pid,
    /// The monitor ref the awaited DOWN must carry.
    mon_ref: Ref,
    /// The child's shutdown policy (drives the driver's deadline / escalation).
    shutdown: Shutdown,
    /// The child id (for the `ShutdownError` event).
    id: Atom,
    /// Whether a `Timeout` child has already been sent `kill`.
    escalated: bool,
}

/// Which group-restart strategy a [`Completion::GroupRestart`] resumes.
#[derive(Clone, Copy)]
enum GroupKind {
    /// `one_for_all`: terminate every alive child, restart all survivors.
    All,
    /// `rest_for_one`: terminate the children after the failed one, restart
    /// from the failed index forward.
    Rest,
}

/// The non-blocking action a termination sequence runs once every child in it
/// is confirmed dead.
enum Completion {
    /// `terminate_child` on a **temporary** child: remove the entry. No
    /// restart, no spec retention (OTP `del_child/2` line 1832: temporary
    /// children are dropped from the map via `maps:remove`).
    RemoveEntry {
        /// The index to remove (stable across the single-child wait).
        idx: usize,
    },
    /// `terminate_child` on a **non-temporary** child: keep the spec with
    /// `pid = undefined` so the child can be restarted later via
    /// `restart_child/2`. OTP `del_child/2` line 1835:
    /// `{Ids, Db#{Id=>Child#child{pid=undefined}}}`.
    RetainEntry {
        /// The index whose spec to retain.
        idx: usize,
    },
    /// A group restart: drop temporaries, then restart survivors.
    GroupRestart {
        /// Which group strategy is resuming.
        kind: GroupKind,
        /// The failed child's index (the `rest_for_one` pivot).
        failed_idx: usize,
    },
}

/// A termination sequence in progress: the inverted, resumable form of OTP's
/// blocking `shutdown/1` loop.
struct PendingTermination {
    /// The child currently being awaited (`None` only transiently inside
    /// [`SupervisorHost::pump_next`]).
    awaiting: Option<AwaitingChild>,
    /// Child indices still to terminate, in termination order.
    remaining: VecDeque<usize>,
    /// What to run once the sequence completes.
    completion: Completion,
}

/// A view of the child whose DOWN the supervisor is currently awaiting.
///
/// A driver inspects this to decide what to feed (the DOWN for `mon_ref`) and,
/// for a `Timeout` child, how long to wait before calling
/// [`SupervisorHost::escalate_in_flight`].
#[derive(Debug, Clone)]
pub struct PendingAwait {
    /// The awaited child's pid.
    pub pid: Pid,
    /// The monitor ref the awaited DOWN must carry.
    pub mon_ref: Ref,
    /// The awaited child's shutdown policy.
    pub shutdown: Shutdown,
    /// Whether the child has already been sent `kill`.
    pub escalated: bool,
}

/// A local supervisor tree, generic over the [`NodeSubstrate`] it runs on and
/// parameterized by the mailbox type `M`.
///
/// `SupervisorHost` tracks child processes and reacts to their failures by
/// applying the configured [`RestartStrategy`]. It monitors each child via
/// `NodeSubstrate::monitor` (the supervisor's own pid is the monitor `from`).
///
/// # Drive loop integration
///
/// The supervisor does not own a thread. A driver runs it by:
///
/// 1. Feeding [`SubstrateEvent`]s into [`handle_event`](Self::handle_event)
///    (events derived from the supervisor's own mailbox).
/// 2. Draining queued starts via [`next_pending_start`](Self::next_pending_start),
///    running the child's starter for each, and feeding the result via
///    [`apply_start_result`](Self::apply_start_result).
/// 3. When a shutdown is in flight (see [`pending_await`](Self::pending_await)),
///    feeding the awaited DOWN and, for a `Timeout` child, calling
///    [`escalate_in_flight`](Self::escalate_in_flight) once the grace period
///    elapses. Once the sequence completes, replaying the events it buffered
///    via [`next_buffered`](Self::next_buffered).
/// 4. Calling [`drive_retries`](Self::drive_retries) while
///    [`has_pending_retries`](Self::has_pending_retries) holds.
pub struct SupervisorHost<M> {
    /// The supervisor's own local pid (used as the `from` in monitor calls).
    self_pid: Pid,
    /// The mailbox owned by the supervisor's self pid. Opaque to the generic
    /// logic; used by the driver's concrete drive loop.
    mailbox: M,
    /// The restart strategy.
    strategy: RestartStrategy,
    /// Intensity tracker for restart flooding.
    intensity: IntensityTracker,
    /// Ordered child entries (insertion order is the restart order for
    /// `rest_for_one` and `one_for_all`).
    children: Vec<ChildEntry>,
    /// Monitor ref -> child index, for fast dispatch of `MonitorDown` events.
    monitor_map: HashMap<Ref, usize>,
    /// Events received while a termination is in flight (a different child's
    /// DOWN, an `Exit`, a stray message), replayed once the sequence completes.
    /// Deferring keeps `children` indices stable across the in-progress
    /// group-restart loop while preserving OTP's selective-receive ordering.
    pending_redispatch: VecDeque<SubstrateEvent>,
    /// The in-flight termination sequence, if any.
    pending_termination: Option<PendingTermination>,
    /// The automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag). Defaults
    /// to [`AutoShutdown::Never`] (OTP's default), set via
    /// [`SupervisorHost::set_auto_shutdown`].
    auto_shutdown: AutoShutdown,
    /// Observability event accumulator. Drained by [`SupervisorHost::take_events`].
    events: Vec<SupervisorEvent>,
    /// Child indices whose start the driver has yet to run, FIFO.
    pending_starts: VecDeque<usize>,
    /// Child indices the driver took from `pending_starts` and has not yet
    /// reported on. A reported outcome must name one of them, so a start
    /// whose child was removed or terminated meanwhile is refused.
    issued_starts: Vec<usize>,
}

impl<M> SupervisorHost<M> {
    /// Create a new `SupervisorHost` over `substrate`.
    ///
    /// Spawns a local pid for the supervisor with a trap-exit mailbox (so that
    /// `MonitorDown` and `Exit` signals are delivered). The mailbox is
    /// accessible via [`SupervisorHost::mailbox`].
    pub fn with_substrate<S>(
        substrate: &mut S,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let (self_pid, mailbox) = substrate
            .spawn_local(SpawnOptions { trap_exit: true })
            .map_err(substrate_err("spawn"))?;
        Ok(Self::with_pid(
            self_pid,
            mailbox,
            strategy,
            max_restarts,
            max_seconds,
        ))
    }

    /// Create a `SupervisorHost` around a **pre-minted** self pid + mailbox,
    /// rather than spawning one via the substrate.
    ///
    /// The counterpart of [`with_substrate`](Self::with_substrate) for a
    /// caller whose supervisor process is created outside the substrate and
    /// whose mailbox is driven by the caller's own runtime -- for example,
    /// when the supervisor is a real scheduled process with a driven
    /// trap-exit mailbox and `NodeSubstrate::spawn_local` only mints a bare
    /// pid with no process-table slot. The child monitors this host installs
    /// are established from `self_pid`
    /// ([`register_started_child`](Self::register_started_child) calls
    /// `substrate.monitor(self_pid, child)`), so `self_pid` must be the pid
    /// whose mailbox actually receives the resulting `MonitorDown` signals:
    /// the caller's own supervisor-process pid, not a substrate-minted
    /// placeholder.
    ///
    /// `mailbox` is the associated `NodeSubstrate::Mailbox`; a caller that
    /// drives its supervisor mailbox out-of-band (not through this handle)
    /// passes its placeholder mailbox type. The supervisor traps exits by
    /// construction (OTP `supervisor` sets `process_flag(trap_exit, true)`);
    /// the caller is responsible for having spawned `self_pid` with that
    /// flag set.
    pub fn with_pid(
        self_pid: Pid,
        mailbox: M,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Self {
        Self {
            self_pid,
            mailbox,
            strategy,
            intensity: IntensityTracker::new(max_restarts, max_seconds),
            children: Vec::new(),
            monitor_map: HashMap::new(),
            pending_redispatch: VecDeque::new(),
            pending_termination: None,
            auto_shutdown: AutoShutdown::Never,
            events: Vec::new(),
            pending_starts: VecDeque::new(),
            issued_starts: Vec::new(),
        }
    }

    /// Set the automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag).
    ///
    /// Rejects changes while a termination sequence is in flight, rejects
    /// `AnySignificant` / `AllSignificant` on a `SimpleOneForOne` supervisor
    /// (OTP's `validAutoShutdownForStrategy/2`, `supervisor.erl:2080-2083`),
    /// and rejects switching to `AutoShutdown::Never` while any registered
    /// child spec has `significant == true`.
    pub fn set_auto_shutdown<E>(
        &mut self,
        policy: AutoShutdown,
    ) -> Result<(), SupervisorHostError<E>> {
        self.ensure_idle()?;
        if policy != AutoShutdown::Never && self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "auto_shutdown any_significant/all_significant is invalid for \
                         simple_one_for_one",
            });
        }
        if policy == AutoShutdown::Never && self.children.iter().any(|e| e.spec.significant) {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "cannot set auto_shutdown to never while significant children are \
                         registered",
            });
        }
        self.auto_shutdown = policy;
        Ok(())
    }

    /// The supervisor's own local pid.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Return a reference to the supervisor's own mailbox.
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    /// Drain and return all [`SupervisorEvent`]s accumulated since the last
    /// call (or since construction).
    pub fn take_events(&mut self) -> Vec<SupervisorEvent> {
        std::mem::take(&mut self.events)
    }

    /// The configured restart strategy.
    pub fn strategy(&self) -> RestartStrategy {
        self.strategy
    }

    /// The configured `auto_shutdown` policy.
    pub fn auto_shutdown(&self) -> AutoShutdown {
        self.auto_shutdown
    }

    // ---- Spec validation (driver calls before running a starter) ----

    /// Validate a spec for a named `start_child` operation. The driver calls
    /// this before running the child's starter; on success it runs the
    /// starter and feeds the pid into
    /// [`register_started_child`](Self::register_started_child).
    ///
    /// Mirrors OTP's pre-start checks: rejects on `SimpleOneForOne` (must use
    /// dynamic), duplicate id, and invalid `significant` flag combinations.
    pub fn validate_for_start<E>(&self, spec: &ChildSpec) -> Result<(), SupervisorHostError<E>> {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        if self.children.iter().any(|e| e.spec.id == spec.id) {
            return Err(SupervisorHostError::ChildAlreadyRegistered {
                id: spec.id.clone(),
            });
        }
        self.validate_significant(spec)?;
        Ok(())
    }

    /// Validate a spec for a dynamic start under a `SimpleOneForOne`
    /// supervisor, before [`register_dynamic_started_child`](Self::register_dynamic_started_child).
    pub fn validate_for_dynamic_start<E>(
        &self,
        spec: &ChildSpec,
    ) -> Result<(), SupervisorHostError<E>> {
        self.ensure_idle()?;
        if self.strategy != RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "a dynamic start is only valid for simple_one_for_one",
            });
        }
        self.validate_significant(spec)?;
        Ok(())
    }

    /// Register a successfully-started child (the driver ran its starter and
    /// got a pid). Validates `spec` under [`validate_for_start`](Self::validate_for_start),
    /// installs the monitor, and emits `ChildStarted`.
    ///
    /// If validation or `substrate.monitor` fails, host state is unchanged and
    /// the caller remains responsible for retiring the already-spawned `pid`.
    /// For dynamic children use
    /// [`register_dynamic_started_child`](Self::register_dynamic_started_child).
    pub fn register_started_child<S>(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec,
        pid: Pid,
    ) -> Result<usize, SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.validate_for_start(&spec)?;
        self.register_started_child_validated(substrate, spec, pid)
    }

    /// Register a dynamic child under a `SimpleOneForOne` supervisor. Validates
    /// `spec` under [`validate_for_dynamic_start`](Self::validate_for_dynamic_start)
    /// before installing the monitor.
    ///
    /// If validation or `substrate.monitor` fails, host state is unchanged and
    /// the caller remains responsible for retiring the already-spawned `pid`.
    pub fn register_dynamic_started_child<S>(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec,
        pid: Pid,
    ) -> Result<usize, SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.validate_for_dynamic_start(&spec)?;
        self.register_started_child_validated(substrate, spec, pid)
    }

    fn register_started_child_validated<S>(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec,
        pid: Pid,
    ) -> Result<usize, SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        // Monitor before mutating `children`, so a failed monitor leaves no
        // half-registered child.
        let mon_ref = self.monitor_child(substrate, &pid)?;
        let id = spec.id.clone();
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            state: ChildState::Running {
                pid: pid.clone(),
                mon_ref: mon_ref.clone(),
            },
        });
        self.monitor_map.insert(mon_ref, idx);
        self.events.push(SupervisorEvent::ChildStarted { id, pid });
        Ok(idx)
    }

    // ---- Termination ----

    /// Request termination of a child by id, returning once the exit signal has
    /// been sent (NOT once the child is dead).
    ///
    /// This is the substrate-neutral half of `terminate_child`: it sends the
    /// child's exit signal and records a pending termination, then returns.
    /// Once the child's DOWN is fed back through
    /// [`handle_event`](Self::handle_event), a temporary child's entry is
    /// removed and any other child's spec is kept as
    /// [`ChildStatus::NotRunning`], as OTP's `terminate_child/2` does. Until
    /// then the child still reports as running, and
    /// [`has_pending_termination`](Self::has_pending_termination) holds. A
    /// child that is not running settles immediately, and any retry pending
    /// for it is cancelled.
    ///
    /// A `SimpleOneForOne` supervisor rejects termination by id, as OTP does
    /// (`supervisor.erl:1098-1101`). `SupervisorHost` has no termination by
    /// pid, so its dynamic children stop through crashes or whole-supervisor
    /// shutdown.
    pub fn request_terminate_child<S>(
        &mut self,
        substrate: &mut S,
        id: &Atom,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneTerminateByPid);
        }
        let idx = self.position_of(id)?;

        if !self.children[idx].is_running() {
            // Nothing to wait for: apply the retention / removal rule now.
            // A pending retry is cancelled (OTP `del_child/2`,
            // `supervisor.erl:1835`): the caller asked for the child to stop.
            match self.children[idx].spec.restart_type {
                RestartType::Temporary => self.remove_child_at(substrate, idx),
                _ => {
                    self.children[idx].state = ChildState::Stopped;
                    self.cancel_starts(idx);
                }
            }
            return Ok(());
        }

        // Choose the completion based on restart type (OTP del_child/2):
        // temporary -> remove the spec; non-temporary -> retain with pid=None.
        let completion = match self.children[idx].spec.restart_type {
            RestartType::Temporary => Completion::RemoveEntry { idx },
            _ => Completion::RetainEntry { idx },
        };
        self.pending_termination = Some(PendingTermination {
            awaiting: None,
            remaining: VecDeque::from([idx]),
            completion,
        });
        self.pump_next(substrate)
    }

    /// Validate an explicit `restart_child` request and return the retained
    /// child index whose starter the driver should run.
    ///
    /// The child specification must exist without a running or already
    /// restarting process. The driver runs its starter and passes a
    /// successful pid to [`register_restarted_child`](Self::register_restarted_child).
    /// A starter failure leaves the retained specification unchanged.
    pub fn validate_for_restart<E>(&self, id: &Atom) -> Result<usize, SupervisorHostError<E>> {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneUnsupported {
                operation: "restart_child",
            });
        }
        let idx = self.position_of(id)?;
        match self.children[idx].state {
            ChildState::Restarting => Err(SupervisorHostError::ChildRestarting { id: id.clone() }),
            ChildState::Running { .. } => Err(SupervisorHostError::ChildRunning { id: id.clone() }),
            ChildState::Stopped => Ok(idx),
        }
    }

    /// Install the pid produced by an explicit `restart_child` starter.
    ///
    /// This is separate from [`apply_start_result`](Self::apply_start_result):
    /// an explicit restart failure returns to the caller and does not enter the
    /// automatic retry/intensity state machine. If validation or
    /// `substrate.monitor` fails, host state is unchanged and the caller
    /// remains responsible for retiring `pid`.
    pub fn register_restarted_child<S>(
        &mut self,
        substrate: &mut S,
        id: &Atom,
        pid: Pid,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let idx = self.validate_for_restart(id)?;
        let mon_ref = self.monitor_child(substrate, &pid)?;
        self.children[idx].state = ChildState::Running {
            pid: pid.clone(),
            mon_ref: mon_ref.clone(),
        };
        self.monitor_map.insert(mon_ref, idx);
        self.events.push(SupervisorEvent::ChildStarted {
            id: id.clone(),
            pid,
        });
        Ok(())
    }

    /// Delete a stopped child specification.
    ///
    /// Running and restarting children must first settle through
    /// [`request_terminate_child`](Self::request_terminate_child), matching
    /// OTP `supervisor:delete_child/2`.
    pub fn delete_child<S>(&mut self, substrate: &mut S, id: &Atom) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneUnsupported {
                operation: "delete_child",
            });
        }
        let idx = self.position_of(id)?;
        match self.children[idx].state {
            ChildState::Restarting => Err(SupervisorHostError::ChildRestarting { id: id.clone() }),
            ChildState::Running { .. } => Err(SupervisorHostError::ChildRunning { id: id.clone() }),
            ChildState::Stopped => {
                self.remove_child_at(substrate, idx);
                Ok(())
            }
        }
    }

    // ---- Observability ----

    /// Return a snapshot of `which_children` information.
    ///
    /// Each entry is `(id, status, child_type, modules)` matching OTP's
    /// `supervisor:which_children/1` tuple shape (`supervisor.erl:1169-1180`).
    /// For `simple_one_for_one` supervisors the `id` is the atom `undefined`
    /// (`supervisor.erl:1162-1167`).
    pub fn which_children(&self) -> Vec<WhichChild> {
        let simple = self.strategy == RestartStrategy::SimpleOneForOne;
        self.children
            .iter()
            .map(|e| WhichChild {
                id: if simple {
                    undefined_atom()
                } else {
                    e.spec.id.clone()
                },
                status: match &e.state {
                    ChildState::Running { pid, .. } => ChildStatus::Running(pid.clone()),
                    ChildState::Restarting => ChildStatus::Restarting,
                    ChildState::Stopped => ChildStatus::NotRunning,
                },
                child_type: e.spec.child_type,
                modules: e.spec.modules.clone(),
            })
            .collect()
    }

    /// Return child counts, matching OTP's `supervisor:count_children/1`.
    ///
    /// A `SimpleOneForOne` supervisor has one shared child spec, so `specs`
    /// is `1` however many dynamic children run (`supervisor.erl:1213-1224`);
    /// `workers` and `supervisors` count the dynamic children.
    pub fn count_children(&self) -> ChildCounts {
        let mut counts = ChildCounts::default();
        for entry in &self.children {
            counts.specs += 1;
            match entry.spec.child_type {
                ChildType::Worker => counts.workers += 1,
                ChildType::Supervisor => counts.supervisors += 1,
            }
            if entry.is_running() {
                counts.active += 1;
            }
        }
        if self.strategy == RestartStrategy::SimpleOneForOne {
            counts.specs = 1;
        }
        counts
    }

    /// Whether a child-termination sequence is currently in flight.
    pub fn has_pending_termination(&self) -> bool {
        self.pending_termination.is_some()
    }

    /// A view of the child whose DOWN is currently awaited, if any.
    pub fn pending_await(&self) -> Option<PendingAwait> {
        self.pending_termination
            .as_ref()
            .and_then(|pt| pt.awaiting.as_ref())
            .map(|aw| PendingAwait {
                pid: aw.pid.clone(),
                mon_ref: aw.mon_ref.clone(),
                shutdown: aw.shutdown,
                escalated: aw.escalated,
            })
    }

    /// Whether [`drive_retries`](Self::drive_retries) has a retry to run: the
    /// supervisor is idle and some child awaits a retry that is not queued or
    /// running yet.
    pub fn has_pending_retries(&self) -> bool {
        self.pending_termination.is_none() && self.next_retry().is_some()
    }

    // ---- Pending-start protocol (starter call-points the driver runs) ----

    /// Take the next child index the driver should start.
    ///
    /// After [`handle_event`](Self::handle_event),
    /// [`request_terminate_child`](Self::request_terminate_child), and
    /// [`drive_retries`](Self::drive_retries), the driver drains pending
    /// starts in a loop:
    ///
    /// ```ignore
    /// while let Some(idx) = host.next_pending_start() {
    ///     let spec = host.spec_at(idx).clone();
    ///     let result = run_starter(&spec);
    ///     host.apply_start_result(sub, idx, result)?;
    /// }
    /// ```
    ///
    /// The index stays outstanding until its result is applied. If the child
    /// is removed or terminated meanwhile, the result is refused with
    /// [`SupervisorHostError::StartNotOutstanding`].
    ///
    /// OTP's `start_children` (`supervisor.erl:1550-1561`) stops at the first
    /// start failure in a group restart; [`apply_start_result`](Self::apply_start_result)
    /// on an `Err` clears the rest of that group's queue, and the retry picks
    /// it up again.
    pub fn next_pending_start(&mut self) -> Option<usize> {
        let idx = self.pending_starts.pop_front()?;
        self.issued_starts.push(idx);
        Some(idx)
    }

    /// Read-only access to a child's spec by index. The driver looks this up
    /// when it needs the starter for the child returned by
    /// [`next_pending_start`](Self::next_pending_start).
    pub fn spec_at(&self, idx: usize) -> &ChildSpec {
        &self.children[idx].spec
    }

    /// The number of currently-tracked children (the upper bound on a valid
    /// child index).
    pub fn child_count(&self) -> usize {
        self.children.len()
    }

    /// Feed the outcome of a driver-run starter back into the host during a
    /// (re-)start. `idx` must come from
    /// [`next_pending_start`](Self::next_pending_start).
    ///
    /// This is the restart-path callback (initial named/dynamic starts go via
    /// [`register_started_child`](Self::register_started_child) /
    /// [`register_dynamic_started_child`](Self::register_dynamic_started_child)).
    ///
    /// ## Outcomes
    ///
    /// - [`StartOutcome::Started`]: install the pid, set the monitor,
    ///   emit `ChildRestarted`.
    /// - [`StartOutcome::Ignored`]: retain the spec with `pid = undefined`
    ///   (OTP `start_children` line 1006: non-temporary `{ok, undefined}` ->
    ///   `{update, Child#child{pid=undefined}}`). The child is visible as
    ///   `NotRunning` in `which_children`.
    /// - `Err(reason)`: the starter failed with `reason` (OTP's
    ///   `{error, Reason}`). Emit `ChildStartError` and `RestartRetryScheduled`
    ///   and mark the child restarting for [`drive_retries`](Self::drive_retries).
    ///   In a group restart this also drops the rest of the group's queued
    ///   starts, since OTP's `start_children` stops at the first failure.
    ///
    /// ## Errors
    ///
    /// [`SupervisorHostError::StartNotOutstanding`] when `idx` is not an
    /// outstanding start, because its child was removed or terminated after
    /// the start was issued; the caller retires any pid it started. If
    /// monitoring a started pid fails, the child stays restarting so a retry
    /// starts it again, and the caller retires the unmonitored pid.
    pub fn apply_start_outcome<S>(
        &mut self,
        substrate: &mut S,
        idx: usize,
        outcome: Result<StartOutcome, Term>,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.ensure_idle()?;
        let Some(pos) = self.issued_starts.iter().position(|&i| i == idx) else {
            return Err(SupervisorHostError::StartNotOutstanding { idx });
        };
        self.issued_starts.swap_remove(pos);
        let id = self.children[idx].spec.id.clone();
        match outcome {
            Ok(StartOutcome::Started(pid)) => {
                let mon_ref = match self.monitor_child(substrate, &pid) {
                    Ok(mon_ref) => mon_ref,
                    Err(error) => {
                        self.children[idx].state = ChildState::Restarting;
                        return Err(error);
                    }
                };
                self.children[idx].state = ChildState::Running {
                    pid: pid.clone(),
                    mon_ref: mon_ref.clone(),
                };
                self.monitor_map.insert(mon_ref, idx);
                self.events
                    .push(SupervisorEvent::ChildRestarted { id, pid });
            }
            Ok(StartOutcome::Ignored) => {
                // A temporary child is never queued for a restart: it is
                // removed when it goes down (OTP `do_restart`,
                // `supervisor.erl:1441`). Its initial `ignore` goes through
                // `register_ignored_child` instead.
                debug_assert!(
                    self.children[idx].spec.restart_type != RestartType::Temporary,
                    "temporary child {id:?} reached the restart path"
                );
                self.children[idx].state = ChildState::Stopped;
            }
            Err(reason) => {
                // OTP `?report_error(start_error, Reason, ...)` + `{try_again, Id}`
                // (`supervisor.erl:1536-1539`).
                self.events.push(SupervisorEvent::ChildStartError {
                    id: id.clone(),
                    reason,
                });
                self.events
                    .push(SupervisorEvent::RestartRetryScheduled { id });
                self.children[idx].state = ChildState::Restarting;
                if matches!(
                    self.strategy,
                    RestartStrategy::OneForAll | RestartStrategy::RestForOne
                ) {
                    self.pending_starts.clear();
                }
            }
        }
        Ok(())
    }

    /// Feed the result of a driver-run starter back into the host during a
    /// (re-)start: `Ok(pid)` for [`StartOutcome::Started`], or the starter's
    /// failure reason.
    ///
    /// Use [`apply_start_outcome`](Self::apply_start_outcome) directly when the
    /// starter can return `ignore` (OTP's `{ok, undefined}` semantics).
    pub fn apply_start_result<S>(
        &mut self,
        substrate: &mut S,
        idx: usize,
        result: Result<Pid, Term>,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.apply_start_outcome(substrate, idx, result.map(StartOutcome::Started))
    }

    /// Record that the initial start of a child returned `ignore`.
    ///
    /// OTP semantics (`handle_start_child`, `supervisor.erl:1395-1396`):
    /// when the start function returns `ignore` (`{ok, undefined}`) for a
    /// non-temporary child, the spec is retained with `pid = undefined` so
    /// the child can be restarted later via `restart_child/2`. For a temporary
    /// child, `ignore` is treated as a clean exit and the spec is dropped.
    ///
    /// This is the initial-start counterpart to
    /// [`apply_start_outcome`](Self::apply_start_outcome) (which handles the
    /// restart path). `spec` is validated as in
    /// [`validate_for_start`](Self::validate_for_start); there is no pid and
    /// no monitor to install.
    pub fn register_ignored_child<E>(
        &mut self,
        spec: ChildSpec,
    ) -> Result<(), SupervisorHostError<E>> {
        self.validate_for_start(&spec)?;
        if spec.restart_type != RestartType::Temporary {
            self.children.push(ChildEntry {
                spec,
                state: ChildState::Stopped,
            });
        }
        Ok(())
    }

    // ---- Event handling ----

    /// Process one driver-fed [`SubstrateEvent`].
    ///
    /// The substrate-neutral entry point. When a termination is in flight, only
    /// the awaited `MonitorDown` advances the sequence; every other event is
    /// buffered for [`next_buffered`](Self::next_buffered) (OTP's selective
    /// receive). When idle, the event is dispatched normally and may *begin* a
    /// termination sequence (a group restart) or queue pending starts (an
    /// OneForOne restart-on-down).
    ///
    /// Returns `Err(MaxRestartIntensityExceeded)` / `Err(AutoShutdownTriggered)`
    /// when the supervisor should stop.
    pub fn handle_event<S>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        if let Some(pt) = self.pending_termination.as_ref() {
            if let Some(aw) = pt.awaiting.as_ref()
                && let SubstrateEvent::MonitorDown { ref_, reason, .. } = &event
                && *ref_ == aw.mon_ref
            {
                let reason = reason.clone();
                self.settle_awaited(reason);
                return self.pump_next(substrate);
            }
            self.pending_redispatch.push_back(event);
            return Ok(());
        }
        self.dispatch_idle(substrate, event)
    }

    /// Pop the next event buffered during a termination sequence (FIFO,
    /// preserving arrival order), for the driver to feed back through
    /// [`handle_event`](Self::handle_event).
    ///
    /// Returns `None` while a termination is still in flight: a replayed event
    /// would only be buffered again.
    pub fn next_buffered(&mut self) -> Option<SubstrateEvent> {
        if self.pending_termination.is_some() {
            return None;
        }
        self.pending_redispatch.pop_front()
    }

    /// Escalate the in-flight child's shutdown to an untrappable `kill`.
    ///
    /// A no-op unless a `Timeout` child is being awaited and has not already
    /// been sent `kill` (mirroring OTP's grace-period escalation in
    /// `shutdown/1`, `supervisor.erl:1635-1656`). The driver calls this once
    /// the child's `Timeout` grace window elapses. If the substrate rejects the
    /// signal, the error is returned and the child stays unescalated, so the
    /// driver may call this again.
    pub fn escalate_in_flight<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let Some(aw) = self
            .pending_termination
            .as_mut()
            .and_then(|pt| pt.awaiting.as_mut())
            .filter(|aw| !aw.escalated && matches!(aw.shutdown, Shutdown::Timeout(_)))
        else {
            return Ok(());
        };
        substrate
            .exit(aw.pid.clone(), kill_term())
            .map_err(substrate_err("exit"))?;
        aw.escalated = true;
        Ok(())
    }

    /// Retry the restart of the first child awaiting one.
    ///
    /// Mirrors OTP's `try_again_restart` handling (`supervisor.erl:1261-1272`):
    /// each retry counts one restart against the intensity limit and restarts
    /// with the supervisor's strategy. A `OneForOne` or `SimpleOneForOne`
    /// supervisor queues that child's start; `OneForAll` terminates every
    /// running child and restarts them all; `RestForOne` terminates and
    /// restarts the children from the failed one onward. Queued starts are
    /// drained via [`next_pending_start`](Self::next_pending_start).
    ///
    /// Each call runs one retry; call it again while
    /// [`has_pending_retries`](Self::has_pending_retries) holds.
    pub fn drive_retries<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.ensure_idle()?;
        let Some(idx) = self.next_retry() else {
            return Ok(());
        };
        if self.intensity.record_restart() {
            self.events
                .push(SupervisorEvent::MaxRestartIntensityReached);
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }
        match self.strategy {
            RestartStrategy::OneForOne | RestartStrategy::SimpleOneForOne => {
                self.pending_starts.push_back(idx);
                Ok(())
            }
            RestartStrategy::OneForAll => self.begin_group_restart(substrate, GroupKind::All, idx),
            RestartStrategy::RestForOne => {
                self.begin_group_restart(substrate, GroupKind::Rest, idx)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Reject a mutating operation while a termination sequence is in flight.
    fn ensure_idle<E>(&self) -> Result<(), SupervisorHostError<E>> {
        if self.pending_termination.is_some() {
            return Err(SupervisorHostError::TerminationInProgress);
        }
        Ok(())
    }

    /// The index of the child with spec id `id`.
    fn position_of<E>(&self, id: &Atom) -> Result<usize, SupervisorHostError<E>> {
        self.children
            .iter()
            .position(|entry| &entry.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })
    }

    /// Monitor `pid` from the supervisor's own pid.
    fn monitor_child<S>(&self, substrate: &mut S, pid: &Pid) -> Result<Ref, SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        substrate
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .map_err(substrate_err("monitor"))
    }

    /// Whether a start for `idx` is queued or outstanding with the driver.
    fn start_in_flight(&self, idx: usize) -> bool {
        self.pending_starts.contains(&idx) || self.issued_starts.contains(&idx)
    }

    /// The first restarting child whose retry is neither queued nor running.
    fn next_retry(&self) -> Option<usize> {
        (0..self.children.len())
            .find(|&idx| self.children[idx].is_restarting() && !self.start_in_flight(idx))
    }

    /// Drop any queued or outstanding start for `idx`.
    fn cancel_starts(&mut self, idx: usize) {
        self.pending_starts.retain(|&i| i != idx);
        self.issued_starts.retain(|&i| i != idx);
    }

    /// Dispatch a single event while idle (no termination in flight).
    fn dispatch_idle<S>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        match event {
            SubstrateEvent::MonitorDown { ref_, reason, .. } => {
                match self.monitor_map.remove(&ref_) {
                    Some(idx) => self.on_child_down(idx, reason, substrate),
                    None => Ok(()),
                }
            }
            // A trapped exit signal from a child counts as its exit, as in
            // OTP's `handle_info({'EXIT', Pid, Reason}, ...)`.
            SubstrateEvent::Exit { from, reason } => {
                match self.children.iter().position(|e| e.pid() == Some(&from)) {
                    Some(idx) => self.on_child_down(idx, reason, substrate),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// Validate a child spec's `significant` flag.
    fn validate_significant<E>(&self, spec: &ChildSpec) -> Result<(), SupervisorHostError<E>> {
        if !spec.significant {
            return Ok(());
        }
        if self.auto_shutdown == AutoShutdown::Never {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "a significant child requires auto_shutdown != never",
            });
        }
        if spec.restart_type == RestartType::Permanent {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "a significant child cannot be permanent (it would always restart)",
            });
        }
        Ok(())
    }

    /// Evaluate the `auto_shutdown` policy after the child at `idx` has
    /// terminated WITHOUT being restarted. Returns `true` when the supervisor
    /// should self-shut-down.
    ///
    /// `AllSignificant` waits while any other significant child has a process
    /// or a pending retry (OTP's `do_auto_shutdown/2`,
    /// `supervisor.erl:1446-1470`, counts every significant child whose pid is
    /// not `undefined`, including `{restarting, _}`).
    fn auto_shutdown_triggered(&self, idx: usize) -> bool {
        match self.auto_shutdown {
            AutoShutdown::Never => false,
            _ if !self.children[idx].spec.significant => false,
            AutoShutdown::AnySignificant => true,
            AutoShutdown::AllSignificant => !self.children.iter().enumerate().any(|(i, e)| {
                i != idx && e.spec.significant && !matches!(e.state, ChildState::Stopped)
            }),
        }
    }

    /// Remove the child entry at `idx`, keeping every index owner (monitor map,
    /// queued and outstanding starts) pointing at the same rows.
    fn remove_child_at<S>(&mut self, substrate: &mut S, idx: usize)
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        if let ChildState::Running { mon_ref, .. } = &self.children[idx].state {
            self.monitor_map.remove(mon_ref);
            // A failed demonitor only leaves a DOWN that no longer matches.
            let _ = substrate.demonitor(self.self_pid.clone(), mon_ref.clone());
        }
        self.children.remove(idx);
        self.cancel_starts(idx);
        let shift = |i: &mut usize| {
            if *i > idx {
                *i -= 1;
            }
        };
        self.monitor_map.values_mut().for_each(shift);
        self.pending_starts.iter_mut().for_each(shift);
        self.issued_starts.iter_mut().for_each(shift);
    }

    #[cfg(test)]
    fn monitor_index_is_consistent(&self) -> bool {
        self.children
            .iter()
            .enumerate()
            .all(|(idx, child)| match &child.state {
                ChildState::Running { mon_ref, .. } => self.monitor_map.get(mon_ref) == Some(&idx),
                ChildState::Restarting | ChildState::Stopped => true,
            })
            && self.monitor_map.iter().all(|(ref_, idx)| {
                matches!(
                    self.children.get(*idx).map(|child| &child.state),
                    Some(ChildState::Running { mon_ref, .. }) if mon_ref == ref_
                )
            })
    }

    /// Record the awaited child's DOWN with `reason`: report an unexpected
    /// reason and mark the child stopped.
    fn settle_awaited(&mut self, reason: Term) {
        let aw = self
            .pending_termination
            .as_mut()
            .and_then(|pt| pt.awaiting.take())
            .expect("settle_awaited requires an awaiting child");
        let is_permanent = self.children[aw.idx].spec.restart_type == RestartType::Permanent;
        if !is_clean_shutdown(&reason, aw.shutdown, is_permanent) {
            self.events.push(SupervisorEvent::ShutdownError {
                id: aw.id,
                pid: aw.pid,
                reason,
            });
        }
        self.monitor_map.remove(&aw.mon_ref);
        self.children[aw.idx].state = ChildState::Stopped;
    }

    /// Drive the in-flight termination forward: send the next child its exit
    /// signal, settling any DOWN that already arrived, until a DOWN must be
    /// awaited or the sequence completes.
    ///
    /// The awaited child is recorded before its exit signal is sent, so if
    /// the substrate rejects the signal the error is returned with the
    /// termination still waiting on that child's DOWN.
    fn pump_next<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        loop {
            let Some(pt) = self.pending_termination.as_mut() else {
                return Ok(());
            };
            if let Some(aw) = pt.awaiting.as_ref() {
                let mon_ref = aw.mon_ref.clone();
                let Some(reason) = self.take_buffered_down(&mon_ref) else {
                    return Ok(());
                };
                self.settle_awaited(reason);
                continue;
            }
            let Some(idx) = pt.remaining.pop_front() else {
                let completion = self
                    .pending_termination
                    .take()
                    .expect("pending_termination present in pump_next")
                    .completion;
                return self.run_completion(substrate, completion);
            };
            let ChildState::Running { pid, mon_ref } = &self.children[idx].state else {
                continue;
            };
            let (pid, mon_ref) = (pid.clone(), mon_ref.clone());
            let shutdown = self.children[idx].spec.shutdown;
            pt.awaiting = Some(AwaitingChild {
                idx,
                pid: pid.clone(),
                mon_ref,
                shutdown,
                id: self.children[idx].spec.id.clone(),
                escalated: false,
            });
            let signal = if matches!(shutdown, Shutdown::BrutalKill) {
                kill_term()
            } else {
                shutdown_term()
            };
            substrate.exit(pid, signal).map_err(substrate_err("exit"))?;
        }
    }

    /// Remove and return the exit reason of a buffered `MonitorDown` matching
    /// `mon_ref`, if one is queued in `pending_redispatch`.
    fn take_buffered_down(&mut self, mon_ref: &Ref) -> Option<Term> {
        let pos = self.pending_redispatch.iter().position(
            |e| matches!(e, SubstrateEvent::MonitorDown { ref_, .. } if ref_ == mon_ref),
        )?;
        match self.pending_redispatch.remove(pos) {
            Some(SubstrateEvent::MonitorDown { reason, .. }) => Some(reason),
            _ => unreachable!("position matched a buffered MonitorDown"),
        }
    }

    /// Run the deferred completion of a finished termination sequence.
    fn run_completion<S>(
        &mut self,
        substrate: &mut S,
        completion: Completion,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        match completion {
            Completion::RemoveEntry { idx } => self.remove_child_at(substrate, idx),
            // The spec stays, now stopped (OTP del_child/2,
            // supervisor.erl:1835: `Child#child{pid=undefined}`).
            Completion::RetainEntry { idx } => self.cancel_starts(idx),
            Completion::GroupRestart { kind, failed_idx } => {
                let range_from = match kind {
                    GroupKind::All => 0,
                    GroupKind::Rest => failed_idx,
                };
                // Removing from the back keeps `range_from` in place.
                for i in (range_from..self.children.len()).rev() {
                    if self.children[i].spec.restart_type == RestartType::Temporary {
                        self.remove_child_at(substrate, i);
                    }
                }
                self.queue_starts_from(range_from);
            }
        }
        Ok(())
    }

    /// React to the child at `idx` going down with the given reason.
    fn on_child_down<S>(
        &mut self,
        idx: usize,
        reason: Term,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let ChildState::Running { pid, mon_ref } =
            std::mem::replace(&mut self.children[idx].state, ChildState::Stopped)
        else {
            unreachable!("only a running child can go down");
        };
        // A `MonitorDown` dispatch already removed the monitor. After an exit
        // signal the monitor is still live; release it so its later DOWN is
        // not left pending in the substrate. A failed demonitor only leaves a
        // DOWN that no longer matches.
        if self.monitor_map.remove(&mon_ref).is_some() {
            let _ = substrate.demonitor(self.self_pid.clone(), mon_ref);
        }
        let child_id = self.children[idx].spec.id.clone();

        if !self.should_restart(idx, &reason) {
            let shutdown = self.auto_shutdown_triggered(idx);
            if self.children[idx].spec.restart_type == RestartType::Temporary {
                self.remove_child_at(substrate, idx);
            }
            if shutdown {
                self.events.push(SupervisorEvent::AutoShutdownTriggered {
                    trigger_id: child_id,
                });
                return Err(SupervisorHostError::AutoShutdownTriggered);
            }
            return Ok(());
        }

        self.events.push(SupervisorEvent::ChildTerminated {
            id: child_id,
            pid,
            reason,
        });

        if self.intensity.record_restart() {
            self.events
                .push(SupervisorEvent::MaxRestartIntensityReached);
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }

        match self.strategy {
            RestartStrategy::OneForOne | RestartStrategy::SimpleOneForOne => {
                self.pending_starts.push_back(idx);
                Ok(())
            }
            RestartStrategy::OneForAll => self.begin_group_restart(substrate, GroupKind::All, idx),
            RestartStrategy::RestForOne => {
                self.begin_group_restart(substrate, GroupKind::Rest, idx)
            }
        }
    }

    /// Decide whether to restart the child at `idx` given the exit `reason`.
    fn should_restart(&self, idx: usize, reason: &Term) -> bool {
        match self.children[idx].spec.restart_type {
            RestartType::Permanent => true,
            RestartType::Temporary => false,
            RestartType::Transient => !is_normal_or_shutdown(reason),
        }
    }

    /// Begin a group restart: terminate the affected running children (in
    /// reverse start order), then -- once all are confirmed dead -- drop
    /// temporaries and queue restarts.
    fn begin_group_restart<S>(
        &mut self,
        substrate: &mut S,
        kind: GroupKind,
        failed_idx: usize,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let from = match kind {
            GroupKind::All => 0,
            GroupKind::Rest => failed_idx + 1,
        };
        let remaining: VecDeque<usize> = (from..self.children.len())
            .rev()
            .filter(|&i| self.children[i].is_running())
            .collect();
        self.pending_termination = Some(PendingTermination {
            awaiting: None,
            remaining,
            completion: Completion::GroupRestart { kind, failed_idx },
        });
        self.pump_next(substrate)
    }

    /// Queue a start for every child at `from..` that is not running and has
    /// no start queued or outstanding yet, in forward order.
    fn queue_starts_from(&mut self, from: usize) {
        for i in from..self.children.len() {
            if !self.children[i].is_running() && !self.start_in_flight(i) {
                self.pending_starts.push_back(i);
            }
        }
    }
}

/// Wraps a substrate error with the operation that produced it.
fn substrate_err<E>(operation: &'static str) -> impl FnOnce(E) -> SupervisorHostError<E> {
    move |source| SupervisorHostError::Substrate { operation, source }
}

// ---------------------------------------------------------------------------
// Public start-outcome type
// ---------------------------------------------------------------------------

/// The outcome of a child starter the driver ran during a (re-)start.
///
/// Mirrors OTP `supervisor`'s `handle_do_start_child_i_result/1`
/// (`supervisor.erl:1049-1057`):
///
/// ```text
/// handle_do_start_child_i_result({ok, Pid}) -> {ok, Pid}
/// handle_do_start_child_i_result(ignore)    -> {ok, undefined}
/// handle_do_start_child_i_result({error,_}) -> {error, _}
/// ```
///
/// `Started(Pid)` maps to `{ok, Pid}`; `Ignored` maps to `{ok, undefined}`
/// (OTP's `ignore` return). The error case is the enclosing `Result`'s
/// `Err(reason)`.
///
/// # Choosing `Ignored`
///
/// Return `Ignored` when the child process cannot (or need not) be started
/// for a transient reason, but the spec should be retained so the child can
/// be restarted later via `restart_child/2`. For a **temporary** child,
/// `Ignored` drops the spec (OTP `start_children` line 1006 -- the remove
/// arm). For **permanent** and **transient** children, `Ignored` retains the
/// spec with `pid = undefined`, visible as
/// [`ChildStatus::NotRunning`](crate::supervisor::ChildStatus) in
/// [`SupervisorHost::which_children`].
#[derive(Debug, Clone)]
pub enum StartOutcome {
    /// The child was started successfully with the given pid.
    ///
    /// The pid must be one the hosting substrate recognises as a process.
    /// The host monitors it, and a monitor on a local pid with no process
    /// behind it fires an immediate `noproc` DOWN (as OTP's `monitor/2`
    /// does). A bare identity with no process therefore reads as a child
    /// that died the instant it was registered, and the supervisor restarts
    /// it in a loop until `max_restarts` trips.
    Started(Pid),
    /// The child returned `ignore`: the spec is retained (unless temporary),
    /// and no pid is installed. Equivalent to OTP's `{ok, undefined}`.
    Ignored,
}

// ---------------------------------------------------------------------------
// Public snapshot types
// ---------------------------------------------------------------------------

/// The running state of a child in a [`WhichChild`] snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildStatus {
    /// The child is running with this pid (OTP reports the `pid()`).
    Running(Pid),
    /// A (re-)start failed and a deferred retry is pending (OTP's
    /// `{restarting, _}`, reported as the atom `restarting`).
    Restarting,
    /// The child is not running and no retry is pending (OTP's `undefined`).
    NotRunning,
}

/// A snapshot entry from [`SupervisorHost::which_children`].
///
/// Matches OTP's `supervisor:which_children/1` 4-tuple
/// `{Id, Pid, Type, Modules}` (`supervisor.erl:1169-1180`).
#[derive(Debug, Clone)]
pub struct WhichChild {
    /// The child id. For `simple_one_for_one` this is the atom `undefined`.
    pub id: Atom,
    /// The child's running state (OTP's pid slot: a pid, `undefined`, or
    /// `restarting`).
    pub status: ChildStatus,
    /// Whether this is a worker or nested supervisor.
    pub child_type: ChildType,
    /// The modules the child uses (OTP's fourth tuple element).
    pub modules: Modules,
}

impl WhichChild {
    /// The child's pid if it is currently running, else `None`.
    pub fn pid(&self) -> Option<&Pid> {
        match &self.status {
            ChildStatus::Running(pid) => Some(pid),
            ChildStatus::Restarting | ChildStatus::NotRunning => None,
        }
    }
}

/// Counts returned by [`SupervisorHost::count_children`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChildCounts {
    /// Total number of child specs.
    pub specs: usize,
    /// Number of specs for worker children.
    pub workers: usize,
    /// Number of specs for supervisor children.
    pub supervisors: usize,
    /// Number of currently active (running) children.
    pub active: usize,
}

// ---------------------------------------------------------------------------
// Term helpers (atoms used as exit reasons)
// ---------------------------------------------------------------------------

fn shutdown_term() -> Term {
    Term::Atom(Atom::known("shutdown"))
}

fn kill_term() -> Term {
    Term::Atom(Atom::known("kill"))
}

fn undefined_atom() -> Atom {
    Atom::known("undefined")
}

/// Return `true` for exit reasons that should NOT trigger restart of
/// `Transient` children.
///
/// Matches OTP supervisor's `restart_child_p/2` logic:
/// `normal`, `shutdown`, and `{shutdown, _}` are "normal" exits for transient.
fn is_normal_or_shutdown(reason: &Term) -> bool {
    match reason {
        Term::Atom(a) => a.as_str() == "normal" || a.as_str() == "shutdown",
        Term::Tuple(els) if els.len() == 2 => {
            matches!(&els[0], Term::Atom(a) if a.as_str() == "shutdown")
        }
        _ => false,
    }
}

fn is_killed(reason: &Term) -> bool {
    matches!(reason, Term::Atom(a) if a.as_str() == "killed")
}

fn is_bare_shutdown(reason: &Term) -> bool {
    matches!(reason, Term::Atom(a) if a.as_str() == "shutdown")
}

/// Whether a child's DOWN reason during synchronous shutdown is in OTP's
/// clean-exit set, i.e. should NOT raise `shutdown_error`.
///
/// Matches OTP `shutdown/1` (`supervisor.erl:1609-1657`).
fn is_clean_shutdown(reason: &Term, shutdown: Shutdown, is_permanent: bool) -> bool {
    match shutdown {
        Shutdown::BrutalKill => {
            is_killed(reason) || (!is_permanent && is_normal_or_shutdown(reason))
        }
        Shutdown::Timeout(_) | Shutdown::Infinity => {
            is_bare_shutdown(reason) || (!is_permanent && is_normal_or_shutdown(reason))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::substrate::{MonitorDownTarget, SubstrateEvent};
    use crate::substrate_conformance::StubSubstrate;

    use super::*;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn shutdown_tuple() -> Term {
        Term::Tuple(vec![atom("shutdown"), atom("graceful")])
    }

    /// A child pid the substrate hosts as a real process.
    ///
    /// Not `local_pid()`: `register_started_child` monitors the pid it is
    /// handed, and every substrate answers a monitor on a local pid it has no
    /// trace of with an immediate `noproc` and records nothing (see
    /// [`StartOutcome::Started`]). A bare identity therefore models a child
    /// that was dead before it was registered, which is not what any test
    /// below is exercising.
    fn live_pid(substrate: &mut StubSubstrate) -> Pid {
        let (pid, ()) = substrate
            .spawn_local(SpawnOptions::default())
            .expect("stub spawn is infallible");
        pid
    }

    fn child_spec(id: Atom, restart_type: RestartType) -> ChildSpec {
        ChildSpec {
            id,
            restart_type,
            shutdown: Shutdown::BrutalKill,
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
        }
    }

    #[test]
    fn brutal_kill_clean_set() {
        assert!(is_clean_shutdown(
            &atom("killed"),
            Shutdown::BrutalKill,
            true
        ));
        assert!(is_clean_shutdown(
            &atom("killed"),
            Shutdown::BrutalKill,
            false
        ));
        for reason in [atom("shutdown"), shutdown_tuple(), atom("normal")] {
            assert!(is_clean_shutdown(&reason, Shutdown::BrutalKill, false));
            assert!(!is_clean_shutdown(&reason, Shutdown::BrutalKill, true));
        }
        assert!(!is_clean_shutdown(
            &atom("bang"),
            Shutdown::BrutalKill,
            false
        ));
    }

    #[test]
    fn timeout_and_infinity_clean_set() {
        for shutdown in [Shutdown::Timeout(1_000), Shutdown::Infinity] {
            assert!(is_clean_shutdown(&atom("shutdown"), shutdown, true));
            assert!(is_clean_shutdown(&atom("shutdown"), shutdown, false));
            for reason in [shutdown_tuple(), atom("normal")] {
                assert!(is_clean_shutdown(&reason, shutdown, false));
                assert!(!is_clean_shutdown(&reason, shutdown, true));
            }
            assert!(!is_clean_shutdown(&atom("killed"), shutdown, false));
            assert!(!is_clean_shutdown(&atom("killed"), shutdown, true));
            assert!(!is_clean_shutdown(&atom("bang"), shutdown, false));
        }
    }

    #[test]
    fn monitor_index_stays_bidirectional_across_randomized_lifecycles() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut supervisor =
            SupervisorHost::with_substrate(&mut substrate, RestartStrategy::OneForOne, 200, 60)
                .expect("supervisor");
        let ids: Vec<_> = (0..12)
            .map(|index| Atom::known(&format!("child_{index}")))
            .collect();
        for (index, id) in ids.iter().enumerate() {
            let pid = live_pid(&mut substrate);
            let restart_type = if index.is_multiple_of(3) {
                RestartType::Temporary
            } else {
                RestartType::Permanent
            };
            supervisor
                .register_started_child(&mut substrate, child_spec(id.clone(), restart_type), pid)
                .expect("register child");
            assert!(supervisor.monitor_index_is_consistent());
        }

        let mut random = 0x5eed_u64;
        for _ in 0..96 {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let id_index = (random as usize) % ids.len();
            let id = &ids[id_index];
            supervisor
                .request_terminate_child(&mut substrate, id)
                .expect("request termination");
            let awaited = supervisor
                .pending_await()
                .expect("running child is awaited");
            let old_ref = awaited.mon_ref.clone();
            supervisor
                .handle_event(
                    &mut substrate,
                    SubstrateEvent::MonitorDown {
                        ref_: awaited.mon_ref,
                        target: MonitorDownTarget::Pid(awaited.pid),
                        reason: atom("killed"),
                    },
                )
                .expect("complete termination");
            assert!(supervisor.monitor_index_is_consistent());

            let new_pid = live_pid(&mut substrate);
            if id_index.is_multiple_of(3) {
                supervisor
                    .register_started_child(
                        &mut substrate,
                        child_spec(id.clone(), RestartType::Temporary),
                        new_pid.clone(),
                    )
                    .expect("re-add temporary child");
            } else {
                supervisor
                    .register_restarted_child(&mut substrate, id, new_pid.clone())
                    .expect("restart retained child");
            }
            assert_ne!(
                substrate
                    .monitor_ref(&new_pid)
                    .expect("replacement monitor"),
                old_ref
            );
            assert!(supervisor.monitor_index_is_consistent());
        }
    }

    #[test]
    fn direct_exit_clears_monitor_map_and_late_down_is_ignored() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut supervisor =
            SupervisorHost::with_substrate(&mut substrate, RestartStrategy::OneForOne, 10, 60)
                .expect("supervisor");
        let id = Atom::known("direct_exit");
        let pid = live_pid(&mut substrate);
        supervisor
            .register_started_child(
                &mut substrate,
                child_spec(id, RestartType::Permanent),
                pid.clone(),
            )
            .expect("register child");
        let ref_ = substrate.monitor_ref(&pid).expect("monitor exists");

        supervisor
            .handle_event(
                &mut substrate,
                SubstrateEvent::Exit {
                    from: pid.clone(),
                    reason: atom("crash"),
                },
            )
            .expect("direct exit");
        assert!(supervisor.monitor_index_is_consistent());
        assert!(!supervisor.monitor_map.contains_key(&ref_));
        assert!(
            !substrate.is_monitored(&ref_),
            "an exit signal releases the substrate monitor too"
        );

        supervisor
            .handle_event(
                &mut substrate,
                SubstrateEvent::MonitorDown {
                    ref_,
                    target: MonitorDownTarget::Pid(pid),
                    reason: atom("late"),
                },
            )
            .expect("late DOWN is ignored");
        assert!(supervisor.monitor_index_is_consistent());
        assert_eq!(supervisor.count_children().active, 0);
    }

    #[test]
    fn register_started_and_ignored_children_enforce_validation() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup =
            SupervisorHost::with_substrate(&mut substrate, RestartStrategy::OneForOne, 10, 60)
                .expect("supervisor");
        let id = Atom::known("dup");
        let p1 = live_pid(&mut substrate);
        let p2 = live_pid(&mut substrate);
        sup.register_started_child(
            &mut substrate,
            child_spec(id.clone(), RestartType::Permanent),
            p1,
        )
        .expect("first register");
        // Duplicate id must be rejected at publication without installing a monitor.
        assert!(matches!(
            sup.register_started_child(
                &mut substrate,
                child_spec(id.clone(), RestartType::Permanent),
                p2.clone(),
            ),
            Err(SupervisorHostError::ChildAlreadyRegistered { .. })
        ));
        assert!(substrate.monitor_ref(&p2).is_none());
        // Ignored child also rejects duplicate id and invalid significant policy.
        assert!(matches!(
            sup.register_ignored_child::<()>(child_spec(id, RestartType::Permanent)),
            Err(SupervisorHostError::ChildAlreadyRegistered { .. })
        ));
        let mut sig = child_spec(Atom::known("sig"), RestartType::Transient);
        sig.significant = true;
        assert!(matches!(
            sup.register_ignored_child::<()>(sig.clone()),
            Err(SupervisorHostError::InvalidChildSpec { .. })
        ));
        // Dynamic start on a non-SimpleOneForOne supervisor returns InvalidChildSpec.
        let p3 = live_pid(&mut substrate);
        assert!(matches!(
            sup.register_dynamic_started_child(
                &mut substrate,
                child_spec(Atom::known("dyn"), RestartType::Temporary),
                p3.clone(),
            ),
            Err(SupervisorHostError::InvalidChildSpec { .. })
        ));
        assert!(substrate.monitor_ref(&p3).is_none());
    }

    #[test]
    fn simple_one_for_one_counts_one_shared_spec() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = SupervisorHost::with_substrate(
            &mut substrate,
            RestartStrategy::SimpleOneForOne,
            10,
            60,
        )
        .expect("simple_one_for_one supervisor");
        assert_eq!(sup.count_children().specs, 1);
        assert_eq!(sup.count_children().active, 0);

        let p1 = live_pid(&mut substrate);
        let p2 = live_pid(&mut substrate);
        sup.register_dynamic_started_child(
            &mut substrate,
            child_spec(Atom::known("w"), RestartType::Temporary),
            p1,
        )
        .expect("dynamic child 1");
        sup.register_dynamic_started_child(
            &mut substrate,
            child_spec(Atom::known("w"), RestartType::Temporary),
            p2,
        )
        .expect("dynamic child 2");
        let counts = sup.count_children();
        assert_eq!(counts.specs, 1);
        assert_eq!(counts.active, 2);
        assert_eq!(counts.workers, 2);
    }

    #[test]
    fn set_auto_shutdown_rejects_never_with_registered_significant_child_and_in_flight_termination()
    {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup =
            SupervisorHost::with_substrate(&mut substrate, RestartStrategy::OneForOne, 10, 60)
                .expect("supervisor");
        sup.set_auto_shutdown::<()>(AutoShutdown::AnySignificant)
            .expect("enable auto_shutdown");
        let mut sig = child_spec(Atom::known("sig"), RestartType::Transient);
        sig.significant = true;
        let pid = live_pid(&mut substrate);
        sup.register_started_child(&mut substrate, sig, pid)
            .expect("register significant child");
        assert!(matches!(
            sup.set_auto_shutdown::<()>(AutoShutdown::Never),
            Err(SupervisorHostError::InvalidChildSpec { .. })
        ));
        // Also rejected while a termination is in flight.
        sup.request_terminate_child(&mut substrate, &Atom::known("sig"))
            .expect("start termination");
        assert!(matches!(
            sup.set_auto_shutdown::<()>(AutoShutdown::AllSignificant),
            Err(SupervisorHostError::TerminationInProgress)
        ));
    }

    type Sup = SupervisorHost<()>;

    fn supervisor(substrate: &mut StubSubstrate, strategy: RestartStrategy) -> Sup {
        SupervisorHost::with_substrate(substrate, strategy, 100, 60).expect("supervisor")
    }

    fn start(substrate: &mut StubSubstrate, sup: &mut Sup, spec: ChildSpec) -> Pid {
        let pid = live_pid(substrate);
        sup.register_started_child(substrate, spec, pid.clone())
            .expect("register child");
        pid
    }

    fn crash(substrate: &mut StubSubstrate, sup: &mut Sup, pid: Pid, reason: &str) {
        sup.handle_event(
            substrate,
            SubstrateEvent::Exit {
                from: pid,
                reason: atom(reason),
            },
        )
        .expect("handle exit");
    }

    /// Feed `killed` DOWNs until no termination is in flight.
    fn settle(substrate: &mut StubSubstrate, sup: &mut Sup) {
        while let Some(awaited) = sup.pending_await() {
            sup.handle_event(
                substrate,
                SubstrateEvent::MonitorDown {
                    ref_: awaited.mon_ref,
                    target: MonitorDownTarget::Pid(awaited.pid),
                    reason: atom("killed"),
                },
            )
            .expect("settle termination");
        }
    }

    /// Fail the restart of the crashed child `pid`, leaving it restarting.
    fn fail_restart(substrate: &mut StubSubstrate, sup: &mut Sup, pid: Pid) {
        crash(substrate, sup, pid, "crash");
        let idx = sup.next_pending_start().expect("restart queued");
        sup.apply_start_result(substrate, idx, Err(atom("no_resource")))
            .expect("record failed restart");
    }

    fn drain_indices(sup: &mut Sup) -> Vec<usize> {
        std::iter::from_fn(|| sup.next_pending_start()).collect()
    }

    #[test]
    fn one_for_one_retry_restarts_only_the_failed_child_once() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("a"), RestartType::Permanent),
        );
        let b = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("b"), RestartType::Permanent),
        );
        sup.request_terminate_child(&mut substrate, &Atom::known("a"))
            .expect("terminate a");
        settle(&mut substrate, &mut sup);
        fail_restart(&mut substrate, &mut sup, b);
        assert!(matches!(
            sup.take_events().as_slice(),
            [
                SupervisorEvent::ChildStarted { .. },
                SupervisorEvent::ChildStarted { .. },
                SupervisorEvent::ChildTerminated { .. },
                SupervisorEvent::ChildStartError { reason: Term::Atom(r), .. },
                SupervisorEvent::RestartRetryScheduled { .. },
            ] if r.as_str() == "no_resource"
        ));

        assert!(sup.has_pending_retries());
        sup.drive_retries(&mut substrate).expect("retry b");
        assert!(!sup.has_pending_retries());
        sup.drive_retries(&mut substrate)
            .expect("nothing more to retry");
        assert_eq!(
            drain_indices(&mut sup),
            vec![1],
            "the terminated child stays stopped and b is queued once"
        );
    }

    #[test]
    fn one_for_all_retry_restarts_the_whole_group() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForAll);
        let a = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("a"), RestartType::Permanent),
        );
        start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("b"), RestartType::Permanent),
        );
        crash(&mut substrate, &mut sup, a, "crash");
        settle(&mut substrate, &mut sup);
        // a's restart fails; b's start is dropped with the rest of the pass.
        assert_eq!(sup.next_pending_start(), Some(0));
        sup.apply_start_result(&mut substrate, 0, Err(atom("no_resource")))
            .expect("a fails");
        assert_eq!(sup.next_pending_start(), None);

        sup.drive_retries(&mut substrate).expect("retry the group");
        assert!(!sup.has_pending_termination(), "nothing was running");
        assert_eq!(drain_indices(&mut sup), vec![0, 1]);
    }

    #[test]
    fn a_start_outcome_follows_its_child_or_is_refused() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        let t = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("t"), RestartType::Temporary),
        );
        let p = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("p"), RestartType::Permanent),
        );
        crash(&mut substrate, &mut sup, p, "crash");
        assert_eq!(sup.next_pending_start(), Some(1));
        // The temporary child exits while p's start is outstanding; p moves
        // to index 0.
        crash(&mut substrate, &mut sup, t, "normal");
        let started = live_pid(&mut substrate);
        assert!(matches!(
            sup.apply_start_result(&mut substrate, 1, Ok(started.clone())),
            Err(SupervisorHostError::StartNotOutstanding { idx: 1 })
        ));
        sup.apply_start_result(&mut substrate, 0, Ok(started.clone()))
            .expect("p's start, at its new index");
        assert_eq!(sup.which_children()[0].pid(), Some(&started));
        assert!(sup.monitor_index_is_consistent());
    }

    #[test]
    fn a_terminated_child_refuses_its_outstanding_start() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        let p = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("p"), RestartType::Permanent),
        );
        fail_restart(&mut substrate, &mut sup, p);
        sup.drive_retries(&mut substrate).expect("retry p");
        let idx = sup.next_pending_start().expect("retry issued");
        sup.request_terminate_child(&mut substrate, &Atom::known("p"))
            .expect("terminate the restarting child");
        let started = live_pid(&mut substrate);
        assert!(matches!(
            sup.apply_start_result(&mut substrate, idx, Ok(started)),
            Err(SupervisorHostError::StartNotOutstanding { .. })
        ));
        assert_eq!(sup.which_children()[0].status, ChildStatus::NotRunning);
    }

    #[test]
    fn a_monitor_failure_on_restart_leaves_the_child_to_retry() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        let p = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("p"), RestartType::Permanent),
        );
        crash(&mut substrate, &mut sup, p, "crash");
        let idx = sup.next_pending_start().expect("restart queued");
        substrate.refuse("monitor");
        let started = live_pid(&mut substrate);
        assert!(matches!(
            sup.apply_start_result(&mut substrate, idx, Ok(started)),
            Err(SupervisorHostError::Substrate {
                operation: "monitor",
                ..
            })
        ));
        assert_eq!(sup.which_children()[0].status, ChildStatus::Restarting);
        assert!(sup.has_pending_retries());
    }

    #[test]
    fn group_cleanup_keeps_queued_starts_on_their_children() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::RestForOne);
        let a = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("a"), RestartType::Permanent),
        );
        start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("t"), RestartType::Temporary),
        );
        start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("b"), RestartType::Permanent),
        );
        let c = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("c"), RestartType::Permanent),
        );
        // c's restart is queued but not yet run when a crashes, which removes
        // the temporary child ahead of c.
        crash(&mut substrate, &mut sup, c, "crash");
        crash(&mut substrate, &mut sup, a, "crash");
        settle(&mut substrate, &mut sup);

        let queued = drain_indices(&mut sup);
        let ids: Vec<_> = queued
            .iter()
            .map(|&idx| sup.spec_at(idx).id.as_str().to_owned())
            .collect();
        assert_eq!(ids, ["c", "a", "b"]);
    }

    #[test]
    fn a_rejected_exit_signal_keeps_the_termination_waiting() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        let mut spec = child_spec(Atom::known("slow"), RestartType::Permanent);
        spec.shutdown = Shutdown::Timeout(1_000);
        start(&mut substrate, &mut sup, spec);

        substrate.refuse("exit");
        assert!(matches!(
            sup.request_terminate_child(&mut substrate, &Atom::known("slow")),
            Err(SupervisorHostError::Substrate {
                operation: "exit",
                ..
            })
        ));
        assert!(
            sup.pending_await().is_some(),
            "the child's DOWN is still awaited"
        );
        assert!(matches!(
            sup.escalate_in_flight(&mut substrate),
            Err(SupervisorHostError::Substrate {
                operation: "exit",
                ..
            })
        ));
        assert!(!sup.pending_await().expect("still awaited").escalated);

        substrate.allow("exit");
        sup.escalate_in_flight(&mut substrate).expect("escalate");
        assert!(sup.pending_await().expect("still awaited").escalated);
        settle(&mut substrate, &mut sup);
        assert_eq!(sup.which_children()[0].status, ChildStatus::NotRunning);
    }

    #[test]
    fn buffered_events_wait_until_the_termination_completes() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        let a = start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("a"), RestartType::Permanent),
        );
        start(
            &mut substrate,
            &mut sup,
            child_spec(Atom::known("b"), RestartType::Permanent),
        );
        sup.request_terminate_child(&mut substrate, &Atom::known("b"))
            .expect("terminate b");
        crash(&mut substrate, &mut sup, a, "crash");
        assert!(sup.next_buffered().is_none(), "a's exit waits for b's DOWN");
        settle(&mut substrate, &mut sup);
        assert!(matches!(
            sup.next_buffered(),
            Some(SubstrateEvent::Exit { .. })
        ));
    }

    #[test]
    fn all_significant_waits_for_a_significant_child_awaiting_retry() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = supervisor(&mut substrate, RestartStrategy::OneForOne);
        sup.set_auto_shutdown::<()>(AutoShutdown::AllSignificant)
            .expect("all_significant");
        let mut s1 = child_spec(Atom::known("s1"), RestartType::Transient);
        s1.significant = true;
        let mut s2 = child_spec(Atom::known("s2"), RestartType::Transient);
        s2.significant = true;
        let p1 = start(&mut substrate, &mut sup, s1);
        let p2 = start(&mut substrate, &mut sup, s2);
        fail_restart(&mut substrate, &mut sup, p1);

        sup.handle_event(
            &mut substrate,
            SubstrateEvent::Exit {
                from: p2,
                reason: atom("normal"),
            },
        )
        .expect("s1 still awaits its retry, so the supervisor keeps running");
    }
}
