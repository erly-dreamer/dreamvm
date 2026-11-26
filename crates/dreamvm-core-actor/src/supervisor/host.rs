//! [`SupervisorHost`]: the substrate-generic supervisor tree state machine.
//!
//! The host logic is generic over [`NodeSubstrate`] and parameterized by the
//! mailbox type `M` (the supervisor owns the registered pid's mailbox, which
//! a substrate guard cannot always thread through the struct). Every
//! substrate operation (spawn / monitor / demonitor / exit / register) goes
//! through the trait, so the same supervisor serves synchronous, async, and
//! cooperative-scheduler runtimes.
//!
//! ## Closures live in the bridges
//!
//! The user-facing `start_fn` closure lives in the runtime bridges
//! (such as `dreamvm-host-runtime`), not in
//! this module. Reason: the closure shape differs across runtimes (a blocking
//! bridge's is synchronous; an async bridge's returns a future), and no single signature
//! works for both. The core is therefore closure-free: it stores metadata-only
//! [`ChildSpec`]s and asks the bridge to start children via the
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
//! the state machine advances -- terminating the next child in the sequence or
//! running the deferred completion (drop temporaries + restart survivors --
//! survivors are queued for the bridge to start via `next_pending_start`).

use std::collections::{HashMap, VecDeque};

use crate::substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::supervisor::error::SupervisorHostError;
use crate::supervisor::event::SupervisorEvent;
use crate::supervisor::restart::{AutoShutdown, IntensityTracker, RestartStrategy};
use crate::supervisor::spec::{ChildEntry, ChildSpec, ChildType, Modules, RestartType, Shutdown};

/// Shorthand for the crate error specialised to a substrate's error type.
type SubErr<S> = SupervisorHostError<<S as NodeSubstrate>::Error>;

/// A child whose termination has been requested: its exit signal was sent and
/// the supervisor is awaiting its `MonitorDown`.
struct AwaitingChild {
    /// Index into `children`.
    idx: usize,
    /// The child's pid (for diagnostics / the synthetic-DOWN fallback).
    pid: Pid,
    /// The monitor ref the awaited DOWN must carry.
    mon_ref: Ref,
    /// The child's shutdown policy (drives the bridge's deadline / escalation).
    shutdown: Shutdown,
    /// The child id (for the `ShutdownError` event).
    id: Atom,
    /// Whether a `Timeout` child has already been escalated to `kill`.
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
        /// The index whose spec to retain (pid cleared, `restarting` cleared).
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

/// A termination sequence in progress -- the inverted, resumable form of OTP's
/// blocking `shutdown/1` loop.
struct PendingTermination {
    /// The child currently being awaited (`None` only transiently inside
    /// [`SupervisorHost::pump_next`]; externally, `Some` whenever a
    /// `PendingTermination` is active).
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
    /// Whether the child has already been escalated to `kill`.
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
/// The supervisor does not own a thread. A bridge drives it by:
///
/// 1. Feeding [`SubstrateEvent`]s into [`handle_event`](Self::handle_event)
///    (events derived from the supervisor's own mailbox).
/// 2. Draining queued starts via [`next_pending_start`](Self::next_pending_start),
///    invoking the user closure for each, and feeding the result via
///    [`apply_start_result`](Self::apply_start_result).
/// 3. When a shutdown is in flight (see [`pending_await`](Self::pending_await)),
///    feeding the awaited DOWN and -- for a `Timeout` child -- calling
///    [`escalate_in_flight`](Self::escalate_in_flight) once the grace period
///    elapses.
/// 4. Calling [`drive_retries`](Self::drive_retries) when
///    [`has_pending_retries`](Self::has_pending_retries) holds.
pub struct SupervisorHost<M> {
    /// The supervisor's own local pid (used as the `from` in monitor calls).
    self_pid: Pid,
    /// The mailbox owned by the supervisor's self pid. Opaque to the generic
    /// logic; used by the bridge's concrete drive loop.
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
    /// Events buffered while a termination is in flight (a different child's
    /// DOWN, an `Exit`, a stray message), replayed once the sequence completes.
    /// Deferring keeps `children` indices stable across the in-progress
    /// group-restart loop while preserving OTP's selective-receive ordering.
    /// A deque rather than a vector so draining via
    /// [`next_buffered`](Self::next_buffered) is FIFO without quadratic
    /// left-shifts.
    pending_redispatch: VecDeque<SubstrateEvent>,
    /// The in-flight termination sequence, if any.
    pending_termination: Option<PendingTermination>,
    /// The automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag). Defaults
    /// to [`AutoShutdown::Never`] (OTP's default), set via
    /// [`SupervisorHost::set_auto_shutdown`].
    auto_shutdown: AutoShutdown,
    /// Observability event accumulator. Drained by [`SupervisorHost::take_events`].
    events: Vec<SupervisorEvent>,
    /// Pending start work the bridge must run, FIFO. Each entry is a child
    /// index. The bridge calls
    /// [`next_pending_start`](Self::next_pending_start) to pop the next index,
    /// invokes the user closure, then feeds the result via
    /// [`apply_start_result`](Self::apply_start_result).
    pending_starts: VecDeque<usize>,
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
            .map_err(SupervisorHostError::Substrate)?;
        Ok(Self {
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
        })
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

    // ---- Spec validation (bridge calls before invoking closure) ----

    /// Validate a spec for a named `start_child` operation. Bridge calls this
    /// before invoking the user's start closure; on success the bridge then
    /// invokes the closure and feeds the pid into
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

    /// Validate a spec for a `start_dynamic_child` operation (the
    /// `SimpleOneForOne` shared-spec entry point).
    pub fn validate_for_dynamic_start<E>(
        &self,
        spec: &ChildSpec,
    ) -> Result<(), SupervisorHostError<E>> {
        self.ensure_idle()?;
        if self.strategy != RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "start_dynamic_child is only valid for simple_one_for_one",
            });
        }
        self.validate_significant(spec)?;
        Ok(())
    }

    /// Register a successfully-started child (bridge invoked the closure and
    /// got `Ok(pid)`). Validates `spec` under [`validate_for_start`](Self::validate_for_start),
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
        // Acquire the monitor BEFORE mutating self.children: a
        // substrate.monitor failure must leave the supervisor in its
        // pre-call state (no half-registered child). In-memory substrate
        // impls are infallible here;
        // the atomicity matters for fallible substrates and test stubs.
        let ref_ = substrate
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .map_err(SupervisorHostError::Substrate)?;
        let id = spec.id.clone();
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
            mon_ref: Some(ref_.clone()),
            restarting: false,
        });
        self.monitor_map.insert(ref_, idx);
        self.events.push(SupervisorEvent::ChildStarted { id, pid });
        Ok(idx)
    }

    // ---- Termination ----

    /// Request termination of a child by id, returning once the exit signal has
    /// been sent (NOT once the child is dead).
    ///
    /// This is the substrate-neutral half of `terminate_child`: it sends the
    /// child's exit signal and records a `PendingTermination`, then returns.
    /// The child's entry is removed once its DOWN is fed back through
    /// [`handle_event`](Self::handle_event). A bridge that wants the
    /// synchronous ergonomic (return only once dead) drains the supervisor's
    /// own mailbox until [`has_pending_termination`](Self::has_pending_termination)
    /// reports `false`.
    ///
    /// OTP rejects `terminate_child` by id on a `simple_one_for_one` supervisor
    /// (`supervisor.erl:1098-1101`). `SupervisorHost` currently only exposes
    /// id-based child termination; its `SimpleOneForOne` support covers dynamic
    /// child registration, crash restarts, `which_children`, `count_children`,
    /// and whole-supervisor shutdown, not per-pid `terminate_child`.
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
        let idx = self
            .children
            .iter()
            .position(|e| &e.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })?;

        if self.children[idx].pid.is_none() {
            // Child is not running: apply the retention / removal rule
            // immediately (no DOWN to wait for).
            match self.children[idx].spec.restart_type {
                RestartType::Temporary => self.remove_child_at(substrate, idx),
                _ => {
                    // Non-temporary: keep spec, clear any leftover restarting
                    // flag and cancel any queued restart (OTP del_child/2,
                    // supervisor.erl:1835). The user explicitly terminated
                    // the child; a pending restart would re-spawn it against
                    // the user's intent.
                    self.children[idx].restarting = false;
                    self.pending_starts.retain(|&q_idx| q_idx != idx);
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
    /// child index whose start closure the bridge should invoke.
    ///
    /// The child specification must exist without a running or already
    /// restarting process. The bridge invokes its retained starter and passes
    /// a successful pid to [`register_restarted_child`](Self::register_restarted_child).
    /// A starter failure leaves the retained specification unchanged.
    pub fn validate_for_restart<E>(&self, id: &Atom) -> Result<usize, SupervisorHostError<E>> {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneUnsupported {
                operation: "restart_child",
            });
        }
        let idx = self
            .children
            .iter()
            .position(|entry| &entry.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })?;
        let entry = &self.children[idx];
        if entry.restarting {
            return Err(SupervisorHostError::ChildRestarting { id: id.clone() });
        }
        if entry.pid.is_some() {
            return Err(SupervisorHostError::ChildRunning { id: id.clone() });
        }
        Ok(idx)
    }

    /// Install the pid produced by an explicit `restart_child` start closure.
    ///
    /// This is separate from [`apply_start_result`](Self::apply_start_result):
    /// an explicit restart failure returns to the caller and does not enter the
    /// automatic retry/intensity state machine.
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
        let ref_ = substrate
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .map_err(SupervisorHostError::Substrate)?;
        self.children[idx].pid = Some(pid.clone());
        self.children[idx].mon_ref = Some(ref_.clone());
        self.monitor_map.insert(ref_, idx);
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
        let idx = self
            .children
            .iter()
            .position(|entry| &entry.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })?;
        if self.children[idx].restarting {
            return Err(SupervisorHostError::ChildRestarting { id: id.clone() });
        }
        if self.children[idx].pid.is_some() {
            return Err(SupervisorHostError::ChildRunning { id: id.clone() });
        }
        self.remove_child_at(substrate, idx);
        Ok(())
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
                status: match (&e.pid, e.restarting) {
                    (Some(pid), _) => ChildStatus::Running(pid.clone()),
                    (None, true) => ChildStatus::Restarting,
                    (None, false) => ChildStatus::NotRunning,
                },
                child_type: e.spec.child_type,
                modules: e.spec.modules.clone(),
            })
            .collect()
    }

    /// Return child counts across registered [`ChildSpec`] entries.
    ///
    /// `SupervisorHost` stores per-child [`ChildSpec`] entries directly (including
    /// dynamic children under [`RestartStrategy::SimpleOneForOne`], without OTP's
    /// single shared child template), so `specs`, `workers`, and `supervisors`
    /// report the actual registered entries rather than forcing `specs == 1`.
    pub fn count_children(&self) -> ChildCounts {
        let mut counts = ChildCounts::default();
        for entry in &self.children {
            counts.specs += 1;
            match entry.spec.child_type {
                ChildType::Worker => counts.workers += 1,
                ChildType::Supervisor => counts.supervisors += 1,
            }
            if entry.pid.is_some() {
                counts.active += 1;
            }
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

    /// Whether any child is in the `restarting` state awaiting a deferred retry.
    pub fn has_pending_retries(&self) -> bool {
        self.children.iter().any(|e| e.restarting)
    }

    // ---- Pending-start protocol (closure call-points the bridge runs) ----

    /// Pop the next child-index the bridge should start.
    ///
    /// After [`handle_event`](Self::handle_event),
    /// [`request_terminate_child`](Self::request_terminate_child), and
    /// [`drive_retries`](Self::drive_retries), the bridge drains pending
    /// starts in a loop:
    ///
    /// ```ignore
    /// while let Some(idx) = host.next_pending_start() {
    ///     let spec = host.spec_at(idx).clone();
    ///     let pid_result = bridge_call_closure(&spec);
    ///     host.apply_start_result(sub, idx, pid_result)?;
    /// }
    /// ```
    ///
    /// OTP's `start_children` (`supervisor.erl:1550-1561`) stops at the first
    /// start failure and leaves the remaining children to be picked up by the
    /// deferred retry; [`apply_start_result`](Self::apply_start_result) on an
    /// `Err` clears the rest of the queue accordingly. The bridge does not
    /// need to special-case this -- the loop above simply exits when
    /// `next_pending_start` returns `None`.
    pub fn next_pending_start(&mut self) -> Option<usize> {
        self.pending_starts.pop_front()
    }

    /// Read-only access to a child's spec by index. Bridge looks this up when
    /// it needs the user's starter for the child returned by
    /// [`next_pending_start`](Self::next_pending_start).
    pub fn spec_at(&self, idx: usize) -> &ChildSpec {
        &self.children[idx].spec
    }

    /// The number of currently-tracked children (the upper bound on a valid
    /// child index).
    pub fn child_count(&self) -> usize {
        self.children.len()
    }

    /// Feed the outcome of a bridge-invoked start closure back into the core
    /// during a (re-)start.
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
    ///
    /// ## On error
    ///
    /// Emit `ChildStartError` + `RestartRetryScheduled`, set the `restarting`
    /// flag for `idx`, and clear the rest of the pending-start queue -- OTP's
    /// `start_children` (`supervisor.erl:1550-1561`) stops at the first
    /// failure; the remaining children are picked up by the next
    /// [`drive_retries`](Self::drive_retries) tick.
    pub fn apply_start_outcome<S>(
        &mut self,
        substrate: &mut S,
        idx: usize,
        outcome: Result<StartOutcome, SubErr<S>>,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        // Fail fast on framework invariant: pending_starts is only filled by
        // run_completion / on_child_down (idle paths), so apply_start_outcome
        // is unreachable while a termination is in flight. Enforce rather
        // than rely on the call-graph (cheap defense; the path is a bridge
        // contract that future evolutions could break silently).
        self.ensure_idle()?;
        let id = self.children[idx].spec.id.clone();
        match outcome {
            Ok(StartOutcome::Started(pid)) => {
                // Acquire the monitor BEFORE mutating self.children: a
                // substrate.monitor failure must leave the child entry in
                // its pre-call state (pid=None, restarting flag preserved)
                // so a subsequent drive_retries can re-attempt cleanly.
                // The shipped substrate impls are infallible here; the
                // atomicity matters for foreign substrates.
                let ref_ = substrate
                    .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
                    .map_err(SupervisorHostError::Substrate)?;
                self.children[idx].pid = Some(pid.clone());
                self.children[idx].mon_ref = Some(ref_.clone());
                self.children[idx].restarting = false;
                self.monitor_map.insert(ref_, idx);
                self.events
                    .push(SupervisorEvent::ChildRestarted { id, pid });
                Ok(())
            }
            Ok(StartOutcome::Ignored) => {
                // OTP `start_children` line 1006: `{ok, undefined}` for a
                // non-temporary child -> `{update, Child#child{pid=undefined}}`.
                // The spec is retained; pid stays None; restarting cleared.
                //
                // Temporary children cannot reach this restart path: OTP's
                // `do_restart` (`supervisor.erl:1441`) calls `del_child` for
                // any `?is_temporary(Child)` outcome and never queues a
                // restart, so a Temporary spec never enters `pending_starts`.
                // The Rust port mirrors that invariant: `on_child_down` for
                // a Temporary child removes the spec immediately rather than
                // pushing to `pending_starts`. A debug assertion catches any
                // future bug that would violate the invariant. The
                // initial-start path's Temporary + Ignored case (which
                // removes the spec, matching OTP `start_children:1006`) is
                // handled by `register_ignored_child`, not here.
                debug_assert!(
                    self.children[idx].spec.restart_type != RestartType::Temporary,
                    "temporary child reached apply_start_outcome via restart \
                     path; on_child_down should have removed it. idx={idx}, \
                     id={:?}",
                    self.children[idx].spec.id
                );
                self.children[idx].restarting = false;
                // pid is already None (the child was not running).
                Ok(())
            }
            Err(_) => {
                // OTP `?report_error(start_error, ...)` + `{try_again, Id}`
                // (`supervisor.erl:1538-1539`).
                self.events
                    .push(SupervisorEvent::ChildStartError { id: id.clone() });
                self.events
                    .push(SupervisorEvent::RestartRetryScheduled { id });
                self.children[idx].restarting = true;
                // OTP's start_children stops at the first failure; clear the
                // rest of this pass. drive_retries will re-queue them.
                self.pending_starts.clear();
                Ok(())
            }
        }
    }

    /// Feed the result of a bridge-invoked start closure back into the core
    /// during a (re-)start.
    ///
    /// Thin wrapper over [`apply_start_outcome`](Self::apply_start_outcome):
    /// converts `Ok(pid)` to `Ok(StartOutcome::Started(pid))`.
    ///
    /// Use [`apply_start_outcome`](Self::apply_start_outcome) directly when the
    /// closure can return `ignore` (OTP's `{ok, undefined}` semantics).
    pub fn apply_start_result<S>(
        &mut self,
        substrate: &mut S,
        idx: usize,
        result: Result<Pid, SubErr<S>>,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.apply_start_outcome(substrate, idx, result.map(StartOutcome::Started))
    }

    /// Record that the initial start of the child at `idx` returned `ignore`.
    ///
    /// OTP semantics (`handle_start_child`, `supervisor.erl:1395-1396`):
    /// when the start function returns `ignore` (`{ok, undefined}`) for a
    /// non-temporary child, the spec is retained with `pid = undefined` so
    /// the child can be restarted later via `restart_child/2`. For a temporary
    /// child, `ignore` is treated as a clean exit and the spec is dropped.
    ///
    /// This is the initial-start counterpart to
    /// [`apply_start_outcome`](Self::apply_start_outcome) (which handles the
    /// restart path). It operates on a **spec** rather than an index: the spec
    /// was just validated by [`validate_for_start`](Self::validate_for_start)
    /// but the bridge's start closure returned `ignore` before a pid was
    /// allocated, so there is no pid and no monitor to install.
    pub fn register_ignored_child<S>(
        &mut self,
        _substrate: &mut S,
        spec: ChildSpec,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.validate_for_start(&spec)?;
        match spec.restart_type {
            RestartType::Temporary => {
                // Temporary + ignore: drop the spec.
                // (OTP handle_start_child line 1396: `{{ok, undefined}, State}`
                // -- the State is unchanged, meaning the spec was never added.)
                // Since we're at the initial-start path (the spec is not yet
                // in self.children), there's nothing to remove.
            }
            _ => {
                // Non-temporary + ignore: store spec with pid=None.
                self.children.push(ChildEntry {
                    spec,
                    pid: None,
                    mon_ref: None,
                    restarting: false,
                });
            }
        }
        Ok(())
    }

    // ---- Event handling ----

    /// Process one driver-fed [`SubstrateEvent`].
    ///
    /// The substrate-neutral entry point. When a termination is in flight, only
    /// the awaited `MonitorDown` advances the sequence; every other event is
    /// buffered and replayed once the sequence completes (OTP's selective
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
                return self.advance_termination(substrate, reason);
            }
            self.pending_redispatch.push_back(event);
            return Ok(());
        }
        self.dispatch_idle(substrate, event)
    }

    /// Pop the next buffered re-dispatch event (FIFO, preserving arrival order).
    ///
    /// A bridge processing buffered events between termination sequences pulls
    /// them via this method and feeds them back through
    /// [`handle_event`](Self::handle_event).
    pub fn next_buffered(&mut self) -> Option<SubstrateEvent> {
        self.pending_redispatch.pop_front()
    }

    /// Escalate the in-flight child's shutdown to an untrappable `kill`.
    ///
    /// A no-op unless a `Timeout` child is being awaited and has not already
    /// been escalated (mirroring OTP's grace-period escalation in `shutdown/1`,
    /// `supervisor.erl:1635-1656`). The bridge calls this once the child's
    /// `Timeout` grace window elapses.
    pub fn escalate_in_flight<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let pid_to_kill = self.pending_termination.as_mut().and_then(|pt| {
            pt.awaiting.as_mut().and_then(|aw| {
                if !aw.escalated && matches!(aw.shutdown, Shutdown::Timeout(_)) {
                    aw.escalated = true;
                    Some(aw.pid.clone())
                } else {
                    None
                }
            })
        });
        if let Some(pid) = pid_to_kill {
            let _ = substrate.exit(pid, kill_term());
        }
        Ok(())
    }

    /// Retry the deferred (re-)starts of every child currently in the
    /// `restarting` state, in insertion order.
    ///
    /// Queues pending starts the bridge must drain via
    /// [`next_pending_start`](Self::next_pending_start) +
    /// [`apply_start_result`](Self::apply_start_result).
    ///
    /// Each `drive_retries` call records ONE restart against the intensity
    /// tracker (matching OTP's single `add_restart` per `restart/2` retry pass,
    /// `supervisor.erl:1473`).
    pub fn drive_retries<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        self.ensure_idle()?;
        if !self.has_pending_retries() {
            return Ok(());
        }
        if self.intensity.record_restart() {
            self.events
                .push(SupervisorEvent::MaxRestartIntensityReached);
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }
        let Some(from) = self.children.iter().position(|e| e.pid.is_none()) else {
            for entry in &mut self.children {
                entry.restarting = false;
            }
            return Ok(());
        };
        self.queue_starts_from(substrate, from)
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
                self.on_monitor_down(ref_, reason, substrate)
            }
            SubstrateEvent::Exit { from, reason } => {
                if let Some(idx) = self
                    .children
                    .iter()
                    .position(|e| e.pid.as_ref() == Some(&from))
                {
                    self.on_child_down(idx, reason, substrate)
                } else {
                    Ok(())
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
    fn auto_shutdown_triggered(&self, idx: usize) -> bool {
        match self.auto_shutdown {
            AutoShutdown::Never => false,
            _ if !self.children[idx].spec.significant => false,
            AutoShutdown::AnySignificant => true,
            AutoShutdown::AllSignificant => !self
                .children
                .iter()
                .enumerate()
                .any(|(i, e)| i != idx && e.spec.significant && e.pid.is_some()),
        }
    }

    /// Remove a child entry at `idx`, updating the monitor map for all entries
    /// after it (their indices shift).
    fn remove_child_at<S>(&mut self, substrate: &mut S, idx: usize)
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let demonitor_ref = self.children[idx].mon_ref.take();
        if let Some(ref_) = demonitor_ref {
            self.monitor_map.remove(&ref_);
            let _ = substrate.demonitor(self.self_pid.clone(), ref_);
        }
        self.children.remove(idx);
        for v in self.monitor_map.values_mut() {
            if *v > idx {
                *v -= 1;
            }
        }
        // Pending-start queue: drop the removed child's own entry first
        // (it will never run -- the child is gone), THEN shift the rest.
        // Reachable when an earlier drain aborted via Substrate(_) from
        // `apply_start_result`, leaving idx in the queue; a subsequent
        // `request_terminate_child` for that child hits the pid=None
        // short-circuit here, and without the retain the stale idx would
        // refer to the next-up child after the Vec shrinks.
        self.pending_starts.retain(|&q_idx| q_idx != idx);
        for q_idx in self.pending_starts.iter_mut() {
            if *q_idx > idx {
                *q_idx -= 1;
            }
        }
    }

    /// The monitor ref currently registered for the child at `idx`, if any.
    fn monitor_ref_for(&self, idx: usize) -> Option<Ref> {
        self.children.get(idx)?.mon_ref.clone()
    }

    #[cfg(test)]
    fn monitor_index_is_consistent(&self) -> bool {
        self.children.iter().enumerate().all(|(idx, child)| {
            child
                .mon_ref
                .as_ref()
                .is_none_or(|ref_| self.monitor_map.get(ref_) == Some(&idx))
        }) && self.monitor_map.iter().all(|(ref_, idx)| {
            self.children
                .get(*idx)
                .and_then(|child| child.mon_ref.as_ref())
                == Some(ref_)
        })
    }

    /// Advance an in-flight termination after the awaited child's DOWN arrives.
    fn advance_termination<S>(&mut self, substrate: &mut S, reason: Term) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let (idx, pid, mon_ref, id, shutdown) = {
            let aw = self
                .pending_termination
                .as_ref()
                .and_then(|pt| pt.awaiting.as_ref())
                .expect("advance_termination requires an awaiting child");
            (
                aw.idx,
                aw.pid.clone(),
                aw.mon_ref.clone(),
                aw.id.clone(),
                aw.shutdown,
            )
        };

        let is_permanent = self.children[idx].spec.restart_type == RestartType::Permanent;
        let unexpected = !is_clean_shutdown(&reason, shutdown, is_permanent);
        if unexpected {
            self.events.push(SupervisorEvent::ShutdownError {
                id,
                pid: pid.clone(),
                reason,
            });
        }

        self.monitor_map.remove(&mon_ref);
        self.children[idx].pid = None;
        self.children[idx].mon_ref = None;

        if let Some(pt) = self.pending_termination.as_mut() {
            pt.awaiting = None;
        }
        self.pump_next(substrate)
    }

    /// Drive the in-flight termination forward.
    fn pump_next<S>(&mut self, substrate: &mut S) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        loop {
            let next = match self.pending_termination.as_mut() {
                Some(pt) => pt.remaining.pop_front(),
                None => return Ok(()),
            };
            let Some(idx) = next else {
                let completion = self
                    .pending_termination
                    .take()
                    .expect("pending_termination present in pump_next")
                    .completion;
                return self.run_completion(substrate, completion);
            };
            if self.children[idx].pid.is_none() {
                continue;
            }
            let Some(mon_ref) = self.monitor_ref_for(idx) else {
                self.children[idx].pid = None;
                continue;
            };
            let pid = self.children[idx].pid.clone().expect("checked Some above");
            let shutdown = self.children[idx].spec.shutdown;
            let id = self.children[idx].spec.id.clone();
            let initial = if matches!(shutdown, Shutdown::BrutalKill) {
                kill_term()
            } else {
                shutdown_term()
            };
            let _ = substrate.exit(pid.clone(), initial);
            if let Some(pt) = self.pending_termination.as_mut() {
                pt.awaiting = Some(AwaitingChild {
                    idx,
                    pid,
                    mon_ref: mon_ref.clone(),
                    shutdown,
                    id,
                    escalated: false,
                });
            }
            if let Some(reason) = self.take_buffered_down(&mon_ref) {
                return self.advance_termination(substrate, reason);
            }
            return Ok(());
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
            Completion::RemoveEntry { idx } => {
                self.remove_child_at(substrate, idx);
                Ok(())
            }
            Completion::RetainEntry { idx } => {
                // Retain the spec (pid already cleared in advance_termination).
                // Remove the monitor entry (the child is dead) and clear the
                // restarting flag. The child is now visible as NotRunning in
                // which_children (OTP del_child/2, supervisor.erl:1835:
                // `Child#child{pid=undefined}`).
                let demonitor_ref = self.children[idx].mon_ref.take();
                if let Some(ref_) = demonitor_ref {
                    self.monitor_map.remove(&ref_);
                    let _ = substrate.demonitor(self.self_pid.clone(), ref_);
                }
                // pid was already set to None by advance_termination.
                self.children[idx].restarting = false;
                // Shift pending_starts entries for any indices > idx (the Vec
                // was NOT shrunk, so no shifts needed here -- but guard the
                // pending_starts queue in case a stale entry crept in).
                self.pending_starts.retain(|&q_idx| q_idx != idx);
                Ok(())
            }
            Completion::GroupRestart { kind, failed_idx } => {
                let len = self.children.len();
                let range_from = match kind {
                    GroupKind::All => 0,
                    GroupKind::Rest => failed_idx,
                };
                for i in (range_from..len).rev() {
                    if self.children[i].spec.restart_type == RestartType::Temporary {
                        self.children.remove(i);
                        for v in self.monitor_map.values_mut() {
                            if *v > i {
                                *v -= 1;
                            }
                        }
                    }
                }
                self.queue_starts_from(substrate, range_from)
            }
        }
    }

    /// React to a `MonitorDown` event for a child.
    fn on_monitor_down<S>(
        &mut self,
        ref_: Ref,
        reason: Term,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let idx = match self.monitor_map.remove(&ref_) {
            Some(i) => i,
            None => return Ok(()),
        };
        self.on_child_down(idx, reason, substrate)
    }

    /// React to a child at `idx` going down with the given reason.
    fn on_child_down<S>(
        &mut self,
        idx: usize,
        reason: Term,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let child_id = self.children[idx].spec.id.clone();
        let child_pid = self.children[idx].pid.clone();

        self.children[idx].pid = None;
        if let Some(stale_ref) = self.children[idx].mon_ref.take() {
            // `MonitorDown` dispatch already removed this key; a direct Exit
            // event did not. Idempotent removal keeps both event paths in the
            // same child↔monitor state before restart decisions.
            self.monitor_map.remove(&stale_ref);
        }

        let should_restart = self.should_restart(idx, &reason);

        if !should_restart {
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

        if let Some(pid) = child_pid {
            self.events.push(SupervisorEvent::ChildTerminated {
                id: child_id.clone(),
                pid,
                reason: reason.clone(),
            });
        }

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
                self.queue_single_restart(idx);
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

    /// Queue a single-child restart for the bridge to run.
    fn queue_single_restart(&mut self, idx: usize) {
        self.pending_starts.push_back(idx);
    }

    /// Begin a group restart: terminate the affected alive children (in reverse
    /// start order), then -- once all are confirmed dead -- drop temporaries and
    /// queue restarts.
    fn begin_group_restart<S>(
        &mut self,
        substrate: &mut S,
        kind: GroupKind,
        failed_idx: usize,
    ) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        let len = self.children.len();
        let remaining: VecDeque<usize> = match kind {
            GroupKind::All => (0..len)
                .rev()
                .filter(|&i| self.children[i].pid.is_some())
                .collect(),
            GroupKind::Rest => ((failed_idx + 1)..len)
                .rev()
                .filter(|&i| self.children[i].pid.is_some())
                .collect(),
        };
        self.pending_termination = Some(PendingTermination {
            awaiting: None,
            remaining,
            completion: Completion::GroupRestart { kind, failed_idx },
        });
        self.pump_next(substrate)
    }

    /// Queue restarts for every child at `from..` that is not currently
    /// running, in forward order. The bridge drains the queue via
    /// `next_pending_start` + `apply_start_result`.
    fn queue_starts_from<S>(&mut self, _substrate: &mut S, from: usize) -> Result<(), SubErr<S>>
    where
        S: NodeSubstrate<Mailbox = M>,
    {
        for i in from..self.children.len() {
            if self.children[i].pid.is_none() {
                self.pending_starts.push_back(i);
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public start-outcome type
// ---------------------------------------------------------------------------

/// The outcome of a start closure invoked by the bridge during a (re-)start.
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
/// (OTP's `ignore` return). The error case is represented by the enclosing
/// `Result`'s `Err` variant.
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
    /// [`register_started_child`](SupervisorHost::register_started_child)
    /// monitors it unconditionally, and both shipped nodes answer a monitor
    /// of a local pid they have no trace of with an immediate `noproc` DOWN.
    /// A bare identity -- `Node::local_pid()` with no `subscribe`, no link
    /// and no monitor -- therefore reads as a child that died the instant it
    /// was registered, and the supervisor restarts it in a loop until
    /// `max_restarts` trips. Give the pid a mailbox, or (for an identity the
    /// node hosts on behalf of something else) a link or a monitor.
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

/// The `killed` atom, used as the synthetic DOWN reason when a bridge's
/// supervisor mailbox is torn down mid-wait. Exported so bridges can synthesise
/// the same value when feeding a fallback DOWN through
/// [`SupervisorHost::handle_event`].
pub fn killed_term() -> Term {
    Term::Atom(Atom::known("killed"))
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
mod clean_shutdown_tests {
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
    fn pump_skips_running_entry_whose_monitor_was_consistently_removed() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut supervisor =
            SupervisorHost::with_substrate(&mut substrate, RestartStrategy::OneForOne, 10, 60)
                .expect("supervisor");
        let id = Atom::known("unmonitored");
        let pid = live_pid(&mut substrate);
        supervisor
            .register_started_child(
                &mut substrate,
                child_spec(id.clone(), RestartType::Permanent),
                pid,
            )
            .expect("register child");
        let ref_ = supervisor.children[0]
            .mon_ref
            .take()
            .expect("monitor exists");
        supervisor.monitor_map.remove(&ref_);
        assert!(supervisor.monitor_index_is_consistent());

        supervisor
            .request_terminate_child(&mut substrate, &id)
            .expect("missing monitor is treated as already down");

        assert!(!supervisor.has_pending_termination());
        assert!(supervisor.children[0].pid.is_none());
        assert!(supervisor.monitor_index_is_consistent());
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
            sup.register_ignored_child(&mut substrate, child_spec(id, RestartType::Permanent)),
            Err(SupervisorHostError::ChildAlreadyRegistered { .. })
        ));
        let mut sig = child_spec(Atom::known("sig"), RestartType::Transient);
        sig.significant = true;
        assert!(matches!(
            sup.register_ignored_child(&mut substrate, sig.clone()),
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
    fn simple_one_for_one_counts_registered_entries() {
        let mut substrate = StubSubstrate::new("sup@stub");
        let mut sup = SupervisorHost::with_substrate(
            &mut substrate,
            RestartStrategy::SimpleOneForOne,
            10,
            60,
        )
        .expect("simple_one_for_one supervisor");
        assert_eq!(sup.count_children().specs, 0);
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
        assert_eq!(counts.specs, 2);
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
}
