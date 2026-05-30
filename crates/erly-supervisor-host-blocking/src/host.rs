//! [`SupervisorHost`]: the main supervisor tree type.
//!
//! The host logic is **generic over [`NodeSubstrate`]** (ADR 0034): every
//! substrate operation (spawn / monitor / demonitor / exit / register) goes
//! through the trait, so the same supervisor serves `erly-node-blocking`,
//! `erly-node-tokio`, and a bring-your-own cooperative scheduler (DREAM). The
//! only concrete pieces live in `impl SupervisorHost<Node>`: the blocking
//! convenience driver ([`drive_pending`](SupervisorHost::drive_pending) and the
//! synchronous [`terminate_child`](SupervisorHost::terminate_child) /
//! [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) wrappers),
//! which own the `Mailbox::recv` wait + the shutdown deadline clock.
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
//! running the deferred completion (drop temporaries + restart survivors, all
//! non-blocking).
//!
//! The blocking driver pumps the supervisor's own mailbox to feed those DOWNs,
//! giving blocking consumers the synchronous ergonomics (a `terminate_child`
//! that returns once the child is dead); a foreign substrate feeds DOWN events
//! from its own scheduler and arms its own timer off
//! [`pending_await`](SupervisorHost::pending_await).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::SupervisorHostError;
use crate::event::SupervisorEvent;
use crate::restart::{AutoShutdown, IntensityTracker, RestartStrategy};
use crate::spec::{ChildEntry, ChildSpec, ChildType, Modules, RestartType, Shutdown};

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
    /// The child's shutdown policy (drives the driver's deadline / escalation).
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
    /// `terminate_child`: remove the entry at this index. No restart.
    RemoveEntry {
        /// The index to remove (stable across the single-child wait).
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

/// A local supervisor tree, generic over the [`NodeSubstrate`] it runs on.
///
/// `SupervisorHost` tracks child processes and reacts to their failures by
/// applying the configured [`RestartStrategy`]. It monitors each child via
/// `NodeSubstrate::monitor` (the supervisor's own pid is the monitor `from`).
///
/// # Drive loop integration
///
/// The supervisor does not own a thread. A blocking consumer drives it by
/// calling [`SupervisorHost::handle_mailbox_event`] from within their poll loop:
///
/// ```ignore
/// loop {
///     let _node_events = node.poll(Duration::from_millis(10));
///     while let Ok(Some(event)) = sup.mailbox().try_recv() {
///         sup.handle_mailbox_event(event, &mut node)?;
///     }
///     if sup.has_pending_retries() {
///         sup.drive_retries(&mut node)?;
///     }
/// }
/// ```
///
/// A foreign substrate instead feeds [`SubstrateEvent`]s into
/// [`handle_event`](SupervisorHost::handle_event) and, when a shutdown is in
/// flight (see [`pending_await`](SupervisorHost::pending_await)), feeds the
/// awaited DOWN from its own scheduler.
///
/// # `SimpleOneForOne` children
///
/// Use [`SupervisorHost::start_dynamic_child`] to add children under a
/// `SimpleOneForOne` supervisor. The dynamic children share the template spec
/// stored at construction time; each call produces a fresh pid.
pub struct SupervisorHost<S: NodeSubstrate> {
    /// The supervisor's own local pid (used as the `from` in monitor calls).
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the supervisor's self pid. Opaque to the generic
    /// logic; used only by the concrete blocking driver.
    pub(crate) mailbox: S::Mailbox,
    /// The restart strategy.
    strategy: RestartStrategy,
    /// Intensity tracker for restart flooding.
    intensity: IntensityTracker,
    /// Ordered child entries (insertion order is the restart order for
    /// `rest_for_one` and `one_for_all`).
    children: Vec<ChildEntry<S>>,
    /// Monitor ref -> child index, for fast dispatch of `MonitorDown` events.
    monitor_map: HashMap<Ref, usize>,
    /// Events buffered while a termination is in flight (a different child's
    /// DOWN, an `Exit`, a stray message), replayed once the sequence completes.
    /// Deferring keeps `children` indices stable across the in-progress
    /// group-restart loop while preserving OTP's selective-receive ordering.
    pending_redispatch: Vec<SubstrateEvent>,
    /// The in-flight termination sequence, if any.
    pending_termination: Option<PendingTermination>,
    /// The automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag). Defaults
    /// to [`AutoShutdown::Never`] (OTP's default), set via
    /// [`SupervisorHost::set_auto_shutdown`].
    auto_shutdown: AutoShutdown,
    /// Observability event accumulator. Drained by [`SupervisorHost::take_events`].
    events: Vec<SupervisorEvent>,
}

impl<S: NodeSubstrate> SupervisorHost<S> {
    /// Create a new `SupervisorHost` over `substrate`.
    ///
    /// Spawns a local pid for the supervisor with a trap-exit mailbox (so that
    /// `MonitorDown` and `Exit` signals are delivered). The mailbox is
    /// accessible via [`SupervisorHost::mailbox`].
    ///
    /// # Parameters
    ///
    /// - `substrate`: the node/scheduler to host the supervisor in.
    /// - `strategy`: the restart strategy.
    /// - `max_restarts`: the maximum number of restarts before the supervisor
    ///   exceeds its intensity limit.
    /// - `max_seconds`: the sliding window width (seconds) for `max_restarts`.
    ///
    /// Returns `Err(Substrate(_))` if the substrate cannot spawn the
    /// supervisor's own pid (infallible for `erly-node-blocking`'s `Node`; the
    /// trait surface is fallible for foreign substrates).
    pub fn with_substrate(
        substrate: &mut S,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Result<Self, SubErr<S>> {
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
            pending_redispatch: Vec::new(),
            pending_termination: None,
            auto_shutdown: AutoShutdown::Never,
            events: Vec::new(),
        })
    }

    /// Set the automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag).
    ///
    /// The default is [`AutoShutdown::Never`] (matching OTP). When set to
    /// `AnySignificant` or `AllSignificant`, the supervisor self-shuts-down
    /// (surfaced as [`SupervisorHostError::AutoShutdownTriggered`]) when
    /// significant children terminate without being restarted, per
    /// `do_auto_shutdown/2` (`supervisor.erl:1446-1470`).
    ///
    /// Rejects `AnySignificant` / `AllSignificant` on a `SimpleOneForOne`
    /// supervisor with [`SupervisorHostError::InvalidChildSpec`], mirroring
    /// OTP's `validAutoShutdownForStrategy/2` throw
    /// (`supervisor.erl:2080-2083`).
    pub fn set_auto_shutdown(&mut self, policy: AutoShutdown) -> Result<(), SubErr<S>> {
        if policy != AutoShutdown::Never && self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::InvalidChildSpec {
                reason: "auto_shutdown any_significant/all_significant is invalid for \
                         simple_one_for_one",
            });
        }
        self.auto_shutdown = policy;
        Ok(())
    }

    /// Return a reference to the supervisor's own mailbox.
    ///
    /// The blocking consumer drives the supervisor by calling `mailbox.try_recv()`
    /// or `mailbox.recv(timeout)` and passing events to
    /// [`SupervisorHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut S::Mailbox {
        &mut self.mailbox
    }

    /// Drain and return all [`SupervisorEvent`]s accumulated since the last
    /// call (or since construction).
    ///
    /// Call this after each drive step to observe what happened. Events are in
    /// causal order within a single drive step. The accumulator is cleared.
    ///
    /// This is the observability analogue of OTP's `report_progress` /
    /// `?report_error` call sites in `supervisor.erl`. The crate itself does
    /// not log; the consumer decides what to do with the events.
    pub fn take_events(&mut self) -> Vec<SupervisorEvent> {
        std::mem::take(&mut self.events)
    }

    /// Add a child to the supervisor and start it immediately.
    ///
    /// Fails with [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] when
    /// the strategy is `SimpleOneForOne` (use
    /// [`SupervisorHost::start_dynamic_child`] instead).
    ///
    /// Fails with [`SupervisorHostError::ChildAlreadyRegistered`] if a child
    /// with the same `id` is already registered.
    pub fn start_child(&mut self, substrate: &mut S, spec: ChildSpec<S>) -> Result<Pid, SubErr<S>> {
        self.ensure_idle()?;
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        if self.children.iter().any(|e| e.spec.id == spec.id) {
            return Err(SupervisorHostError::ChildAlreadyRegistered {
                id: spec.id.clone(),
            });
        }
        self.validate_significant(&spec)?;
        let id = spec.id.clone();
        let pid = Self::do_start(&spec, substrate)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
            restarting: false,
        });
        self.set_monitor(substrate, idx)?;
        // OTP `report_progress` (`supervisor.erl:1024`).
        self.events.push(SupervisorEvent::ChildStarted {
            id,
            pid: pid.clone(),
        });
        Ok(pid)
    }

    /// Add a dynamic child to a `SimpleOneForOne` supervisor.
    ///
    /// The `start_fn` is called immediately; the resulting pid is tracked for
    /// restart. Each dynamic child carries its own spec; they restart
    /// independently (like `one_for_one` per child).
    pub fn start_dynamic_child(
        &mut self,
        substrate: &mut S,
        spec: ChildSpec<S>,
    ) -> Result<Pid, SubErr<S>> {
        self.ensure_idle()?;
        if self.strategy != RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        self.validate_significant(&spec)?;
        let id = spec.id.clone();
        let pid = Self::do_start(&spec, substrate)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
            restarting: false,
        });
        self.set_monitor(substrate, idx)?;
        // OTP `report_progress` (`supervisor.erl:1024`).
        self.events.push(SupervisorEvent::ChildStarted {
            id,
            pid: pid.clone(),
        });
        Ok(pid)
    }

    /// Request termination of a child by id, returning once the exit signal has
    /// been sent (NOT once the child is dead).
    ///
    /// This is the substrate-neutral half of `terminate_child`: it sends the
    /// child's exit signal and records a `PendingTermination`, then returns.
    /// The child's entry is removed once its DOWN is fed back through
    /// [`handle_event`](SupervisorHost::handle_event). A blocking consumer
    /// should use the synchronous [`terminate_child`](SupervisorHost::terminate_child)
    /// wrapper (`impl SupervisorHost<Node>`), which pumps to completion.
    ///
    /// OTP rejects `terminate_child` by id on a `simple_one_for_one` supervisor
    /// (`supervisor.erl:1098-1101`); dynamic children are terminated by pid.
    pub fn request_terminate_child(
        &mut self,
        substrate: &mut S,
        id: &Atom,
    ) -> Result<(), SubErr<S>> {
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
            // Not running: nothing to await; drop the spec directly (OTP removes
            // the child record on terminate_child regardless of running state).
            self.remove_child_at(substrate, idx);
            return Ok(());
        }

        self.pending_termination = Some(PendingTermination {
            awaiting: None,
            remaining: VecDeque::from([idx]),
            completion: Completion::RemoveEntry { idx },
        });
        self.pump_next(substrate)
    }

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

    /// Return child counts.
    ///
    /// Mirrors OTP `supervisor:count_children/1`.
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

    /// Process one driver-fed [`SubstrateEvent`].
    ///
    /// The substrate-neutral entry point. When a termination is in flight, only
    /// the awaited `MonitorDown` advances the sequence; every other event is
    /// buffered and replayed once the sequence completes (OTP's selective
    /// receive). When idle, the event is dispatched normally and may *begin* a
    /// termination sequence (a group restart).
    ///
    /// A blocking consumer feeds concrete `MailboxEvent`s via the
    /// [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) wrapper; a
    /// foreign substrate feeds `SubstrateEvent`s directly.
    ///
    /// Returns `Err(MaxRestartIntensityExceeded)` / `Err(AutoShutdownTriggered)`
    /// when the supervisor should stop.
    pub fn handle_event(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>> {
        if let Some(pt) = self.pending_termination.as_ref() {
            if let Some(aw) = pt.awaiting.as_ref()
                && let SubstrateEvent::MonitorDown { ref_, reason, .. } = &event
                && *ref_ == aw.mon_ref
            {
                let reason = reason.clone();
                return self.advance_termination(substrate, reason);
            }
            // Mid-termination, not the awaited DOWN: buffer for replay.
            self.pending_redispatch.push(event);
            return Ok(());
        }
        self.dispatch_idle(substrate, event)
    }

    /// Whether a child-termination sequence is currently in flight.
    pub fn has_pending_termination(&self) -> bool {
        self.pending_termination.is_some()
    }

    /// A view of the child whose DOWN is currently awaited, if any.
    ///
    /// A driver uses this to know which DOWN to feed and, for a `Timeout`
    /// child, when to call [`escalate_in_flight`](Self::escalate_in_flight).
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

    /// Escalate the in-flight child's shutdown to an untrappable `kill`.
    ///
    /// A no-op unless a `Timeout` child is being awaited and has not already
    /// been escalated (mirroring OTP's grace-period escalation in `shutdown/1`,
    /// `supervisor.erl:1635-1656`). The driver calls this once the child's
    /// `Timeout` grace window elapses.
    pub fn escalate_in_flight(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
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

    /// Whether any child is in the `restarting` state awaiting a deferred retry.
    ///
    /// When `true`, the consumer should call [`SupervisorHost::drive_retries`]
    /// on its next loop tick to attempt the pending (re-)starts. This is the
    /// blocking-host analogue of OTP's `{try_again_restart, ...}` cast sitting
    /// in the supervisor's own mailbox (`supervisor.erl:1567-1569`).
    pub fn has_pending_retries(&self) -> bool {
        self.children.iter().any(|e| e.restarting)
    }

    /// Retry the deferred (re-)starts of every child currently in the
    /// `restarting` state, in insertion order.
    ///
    /// OTP yields control back to its `gen_server` loop between a failed start
    /// and the retry so the supervisor stays responsive (`supervisor.erl:1476-
    /// 1483`); the host has no self-mailbox, so the consumer drives the retry by
    /// calling this on each loop tick while
    /// [`SupervisorHost::has_pending_retries`] holds. Each successful retry
    /// clears the child's `restarting` flag and re-monitors it; a retry that
    /// fails again leaves the child `restarting` for the next tick.
    ///
    /// Each `drive_retries` call records ONE restart against the intensity
    /// tracker (matching OTP's single `add_restart` per `restart/2` retry pass,
    /// `supervisor.erl:1473`), so a child that keeps failing to start eventually
    /// trips `MaxRestartIntensityExceeded`.
    ///
    /// The retry resumes the forward start pass (`start_children_from`) from the
    /// first non-running child (OTP re-runs the whole `restart(Strategy, Child,
    /// State)` on the `try_again_restart` cast, `supervisor.erl:1263-1264`).
    pub fn drive_retries(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        self.ensure_idle()?;
        if !self.has_pending_retries() {
            return Ok(());
        }
        if self.intensity.record_restart() {
            // OTP `?report_error(shutdown, reached_max_restart_intensity, ...)`
            // (`supervisor.erl:1488`). Push before surfacing the error.
            self.events
                .push(SupervisorEvent::MaxRestartIntensityReached);
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }
        let Some(from) = self.children.iter().position(|e| e.pid.is_none()) else {
            // Defensive: a restarting child must have pid None, so this is
            // unreachable; clear stale restarting flags and return.
            for entry in &mut self.children {
                entry.restarting = false;
            }
            return Ok(());
        };
        self.start_children_from(substrate, from)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Reject a mutating operation while a termination sequence is in flight.
    ///
    /// Guards the operations whose state would be corrupted by running
    /// mid-termination (see [`SupervisorHostError::TerminationInProgress`]). The
    /// blocking driver never trips this -- it pumps each sequence to completion
    /// synchronously before returning control -- so this only bites a foreign
    /// driver that issues a mutating call without first draining the in-flight
    /// termination via `handle_event`.
    fn ensure_idle(&self) -> Result<(), SubErr<S>> {
        if self.pending_termination.is_some() {
            return Err(SupervisorHostError::TerminationInProgress);
        }
        Ok(())
    }

    /// Pop the next buffered re-dispatch event (FIFO, preserving arrival order).
    pub(crate) fn next_buffered(&mut self) -> Option<SubstrateEvent> {
        if self.pending_redispatch.is_empty() {
            None
        } else {
            Some(self.pending_redispatch.remove(0))
        }
    }

    /// Dispatch a single event while idle (no termination in flight).
    fn dispatch_idle(&mut self, substrate: &mut S, event: SubstrateEvent) -> Result<(), SubErr<S>> {
        match event {
            SubstrateEvent::MonitorDown { ref_, reason, .. } => {
                self.on_monitor_down(ref_, reason, substrate)
            }
            SubstrateEvent::Exit { from, reason } => {
                // An EXIT signal reaching the supervisor's own mailbox means a
                // linked child exited. Less common since we use monitors; surface
                // it as a MonitorDown-equivalent by scanning children for the pid.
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
            // All other events are silently ignored by the supervisor host.
            _ => Ok(()),
        }
    }

    /// Validate a child spec's `significant` flag against OTP's rules
    /// (`supervisor.erl:2207-2210`): a significant child is rejected under
    /// `AutoShutdown::Never` and with a `Permanent` restart type.
    fn validate_significant(&self, spec: &ChildSpec<S>) -> Result<(), SubErr<S>> {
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
    /// terminated WITHOUT being restarted (OTP `do_auto_shutdown/2`,
    /// `supervisor.erl:1446-1470`). Returns `true` when the supervisor should
    /// self-shut-down.
    ///
    /// `idx` still refers to the just-terminated child (pid already `None`); for
    /// `AllSignificant` the "any significant child still alive" check inspects
    /// the remaining children (a child with a live pid).
    fn auto_shutdown_triggered(&self, idx: usize) -> bool {
        match self.auto_shutdown {
            AutoShutdown::Never => false,
            _ if !self.children[idx].spec.significant => false,
            AutoShutdown::AnySignificant => true,
            AutoShutdown::AllSignificant => {
                // Shut down unless some OTHER significant child is still alive.
                // OTP's `children_any` treats `pid = undefined` as not-alive
                // (`supervisor.erl:1456-1457`).
                !self
                    .children
                    .iter()
                    .enumerate()
                    .any(|(i, e)| i != idx && e.spec.significant && e.pid.is_some())
            }
        }
    }

    /// Call `start_fn` on `spec` and return the child's pid.
    fn do_start(spec: &ChildSpec<S>, substrate: &mut S) -> Result<Pid, SubErr<S>> {
        let id = spec.id.clone();
        let start_fn = Arc::clone(&spec.start_fn);
        start_fn(substrate).map_err(|e| SupervisorHostError::ChildStartFailed {
            id,
            source: Box::new(e),
        })
    }

    /// Establish a monitor from `self_pid` to the child at `idx`.
    fn set_monitor(&mut self, substrate: &mut S, idx: usize) -> Result<(), SubErr<S>> {
        if let Some(pid) = self.children[idx].pid.clone() {
            let ref_ = substrate
                .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))
                .map_err(SupervisorHostError::Substrate)?;
            self.monitor_map.insert(ref_, idx);
        }
        Ok(())
    }

    /// Remove a child entry at `idx`, updating the monitor map for all entries
    /// after it (their indices shift).
    fn remove_child_at(&mut self, substrate: &mut S, idx: usize) {
        // Demonitor first.
        let demonitor_ref = self
            .monitor_map
            .iter()
            .find(|&(_, &i)| i == idx)
            .map(|(r, _)| r.clone());
        if let Some(ref_) = demonitor_ref {
            self.monitor_map.remove(&ref_);
            let _ = substrate.demonitor(self.self_pid.clone(), ref_);
        }
        self.children.remove(idx);
        // Shift monitor_map indices for all entries after `idx`.
        for v in self.monitor_map.values_mut() {
            if *v > idx {
                *v -= 1;
            }
        }
    }

    /// The monitor ref currently registered for the child at `idx`, if any.
    fn monitor_ref_for(&self, idx: usize) -> Option<Ref> {
        self.monitor_map
            .iter()
            .find(|&(_, &i)| i == idx)
            .map(|(r, _)| r.clone())
    }

    /// Advance an in-flight termination after the awaited child's DOWN arrives.
    ///
    /// Records a `ShutdownError` for an unexpected reason (OTP
    /// `?report_error(shutdown_error, ...)`, `supervisor.erl:1593`), clears the
    /// dead child's pid + monitor, then moves on to the next child in the
    /// sequence (or runs the completion).
    fn advance_termination(&mut self, substrate: &mut S, reason: Term) -> Result<(), SubErr<S>> {
        // Extract the awaiting child's identity, then drop the borrow.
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

        // OTP `shutdown/1` (`supervisor.erl:1609-1657`) reports `{error, Reason}`
        // when the child's DOWN reason is not in the clean-exit set, which is
        // shutdown-type *and* restart-type dependent (see `is_clean_shutdown`).
        let is_permanent = self.children[idx].spec.restart_type == RestartType::Permanent;
        let unexpected = !is_clean_shutdown(&reason, shutdown, is_permanent);
        if unexpected {
            self.events.push(SupervisorEvent::ShutdownError {
                id,
                pid: pid.clone(),
                reason,
            });
        }

        // The child is confirmed dead. Drop its monitor and clear the pid.
        self.monitor_map.remove(&mon_ref);
        self.children[idx].pid = None;

        // Clear the awaiting slot and advance to the next child (or completion).
        if let Some(pt) = self.pending_termination.as_mut() {
            pt.awaiting = None;
        }
        self.pump_next(substrate)
    }

    /// Drive the in-flight termination forward: send the exit to the next child
    /// to terminate and set it as the awaited child, or -- if none remain --
    /// take and run the deferred `Completion`.
    fn pump_next(&mut self, substrate: &mut S) -> Result<(), SubErr<S>> {
        loop {
            let next = match self.pending_termination.as_mut() {
                Some(pt) => pt.remaining.pop_front(),
                None => return Ok(()),
            };
            let Some(idx) = next else {
                // Sequence complete: run the deferred completion.
                let completion = self
                    .pending_termination
                    .take()
                    .expect("pending_termination present in pump_next")
                    .completion;
                return self.run_completion(substrate, completion);
            };
            // Skip a child that is already dead (defensive; only queued-alive
            // children reach here under the synchronous-DOWN blocking node).
            if self.children[idx].pid.is_none() {
                continue;
            }
            let Some(mon_ref) = self.monitor_ref_for(idx) else {
                // No monitor for a live child: cannot await its DOWN; clear it
                // and skip (set_monitor always records one for a Some pid, so
                // this is defensive).
                self.children[idx].pid = None;
                continue;
            };
            let pid = self.children[idx].pid.clone().expect("checked Some above");
            let shutdown = self.children[idx].spec.shutdown;
            let id = self.children[idx].spec.id.clone();
            // The initial exit signal: `kill` for brutal_kill, `shutdown`
            // otherwise (OTP `shutdown/1`, `supervisor.erl:1613-1624`).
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
            // If this child's DOWN was already buffered -- it crashed on its own
            // before the sequence reached it (e.g. two near-simultaneous failures
            // under `one_for_all`: the second child's `MonitorDown` arrives and is
            // buffered while we await the first) -- consume it now. The buffered
            // DOWN lives in `pending_redispatch`, NOT the substrate, so awaiting a
            // fresh one would block the blocking driver forever (the node will not
            // re-deliver a monitor DOWN). This advance recurses through the
            // remaining buffered DOWNs; depth is bounded by child count.
            if let Some(reason) = self.take_buffered_down(&mon_ref) {
                return self.advance_termination(substrate, reason);
            }
            return Ok(());
        }
    }

    /// Remove and return the exit reason of a buffered `MonitorDown` matching
    /// `mon_ref`, if one is queued in `pending_redispatch`.
    ///
    /// Only ref-matched `MonitorDown` events are drainable here. `pending_redispatch`
    /// may also hold `Exit` events, but those are not monitor-ref-correlated (the
    /// supervisor awaits a child strictly by its monitor ref), so they stay
    /// buffered for ordinary replay between sequences.
    fn take_buffered_down(&mut self, mon_ref: &Ref) -> Option<Term> {
        let pos = self.pending_redispatch.iter().position(
            |e| matches!(e, SubstrateEvent::MonitorDown { ref_, .. } if ref_ == mon_ref),
        )?;
        match self.pending_redispatch.remove(pos) {
            SubstrateEvent::MonitorDown { reason, .. } => Some(reason),
            _ => unreachable!("position matched a MonitorDown"),
        }
    }

    /// Run the deferred completion of a finished termination sequence.
    fn run_completion(
        &mut self,
        substrate: &mut S,
        completion: Completion,
    ) -> Result<(), SubErr<S>> {
        match completion {
            Completion::RemoveEntry { idx } => {
                self.remove_child_at(substrate, idx);
                Ok(())
            }
            Completion::GroupRestart { kind, failed_idx } => {
                // Drop temporary children in the affected range (reverse so
                // indices stay valid). OTP's `terminate_children/2` returns
                // `remove` for temporary children, so they are absent from the
                // subsequent `start_children` pass (`supervisor.erl:1571-1586`).
                // All children in this range were terminated above (their monitor
                // refs already removed), so a direct `Vec::remove` does not
                // corrupt the surviving children's monitor_map entries (which lie
                // outside the range for `rest_for_one`, and are empty for
                // `one_for_all`).
                let len = self.children.len();
                let range_from = match kind {
                    GroupKind::All => 0,
                    GroupKind::Rest => failed_idx,
                };
                for i in (range_from..len).rev() {
                    if self.children[i].spec.restart_type == RestartType::Temporary {
                        self.children.remove(i);
                    }
                }
                self.start_children_from(substrate, range_from)
            }
        }
    }

    /// React to a `MonitorDown` event for a child.
    fn on_monitor_down(
        &mut self,
        ref_: Ref,
        reason: Term,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>> {
        let idx = match self.monitor_map.remove(&ref_) {
            Some(i) => i,
            None => return Ok(()), // stale monitor; ignore
        };
        self.on_child_down(idx, reason, substrate)
    }

    /// React to a child at `idx` going down with the given reason.
    fn on_child_down(
        &mut self,
        idx: usize,
        reason: Term,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>> {
        // Capture id and pid before clearing the pid slot; both are needed for
        // the ChildTerminated event and for auto_shutdown trigger_id.
        let child_id = self.children[idx].spec.id.clone();
        let child_pid = self.children[idx].pid.clone();

        // Mark the child as not running and drop any lingering monitor ref. For
        // the `MonitorDown` path the ref was already removed in
        // `on_monitor_down`; for the `Exit` pid-scan path it is still present.
        self.children[idx].pid = None;
        if let Some(stale) = self.monitor_ref_for(idx) {
            self.monitor_map.remove(&stale);
        }

        let should_restart = self.should_restart(idx, &reason);

        if !should_restart {
            // OTP's `do_restart` evaluates `do_auto_shutdown` on the non-restart
            // paths (normal/shutdown exit, or temporary child;
            // `supervisor.erl:1429-1444`). Check BEFORE removing a temporary
            // child so `idx` still resolves and the "any significant alive"
            // scan sees the correct set.
            let shutdown = self.auto_shutdown_triggered(idx);
            // Temporary children's specs are removed when they exit.
            if self.children[idx].spec.restart_type == RestartType::Temporary {
                self.remove_child_at(substrate, idx);
            }
            if shutdown {
                // OTP does not emit a report_error for auto_shutdown; the
                // supervisor simply returns {shutdown, State} from gen_server.
                // Push the event before surfacing the error so the consumer
                // sees it even if they match only on Ok(()).
                self.events.push(SupervisorEvent::AutoShutdownTriggered {
                    trigger_id: child_id,
                });
                return Err(SupervisorHostError::AutoShutdownTriggered);
            }
            return Ok(());
        }

        // OTP `?report_error(child_terminated, Reason, Child, ...)` is emitted
        // in `do_restart` for permanent / transient children that will be
        // restarted (`supervisor.erl:1427,1439,1442`). OTP does NOT emit this
        // for normal/shutdown exits of transient or temporary children; those
        // take the `!should_restart` path above.
        if let Some(pid) = child_pid {
            self.events.push(SupervisorEvent::ChildTerminated {
                id: child_id.clone(),
                pid,
                reason: reason.clone(),
            });
        }

        // Record the restart against the intensity tracker.
        if self.intensity.record_restart() {
            // OTP `?report_error(shutdown, reached_max_restart_intensity, ...)`
            // (`supervisor.erl:1488`). Push before surfacing the error.
            self.events
                .push(SupervisorEvent::MaxRestartIntensityReached);
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }

        match self.strategy {
            RestartStrategy::OneForOne | RestartStrategy::SimpleOneForOne => {
                self.restart_one(substrate, idx)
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

    /// Restart a single child in-place (no termination wait -- the failed child
    /// is already dead).
    ///
    /// On a `start_fn` failure the child enters the `restarting` state and a
    /// deferred retry is scheduled, mirroring OTP `restart(one_for_one, ...)`
    /// (`supervisor.erl:1536-1539`): the child pid becomes `{restarting, _}`
    /// and `try_again_restart` is cast to self rather than tearing the
    /// supervisor down.
    fn restart_one(&mut self, substrate: &mut S, idx: usize) -> Result<(), SubErr<S>> {
        let id = self.children[idx].spec.id.clone();
        match self.do_start_at(substrate, idx) {
            Ok(pid) => {
                self.children[idx].pid = Some(pid.clone());
                self.children[idx].restarting = false;
                let ref_ = substrate
                    .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
                    .map_err(SupervisorHostError::Substrate)?;
                self.monitor_map.insert(ref_, idx);
                // OTP `report_progress` on the restart path (`supervisor.erl:1531-1534`).
                self.events
                    .push(SupervisorEvent::ChildRestarted { id, pid });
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
                Ok(())
            }
        }
    }

    /// Begin a group restart: terminate the affected alive children (in reverse
    /// start order), then -- once all are confirmed dead -- drop temporaries and
    /// restart survivors. The termination is a `PendingTermination` the driver
    /// pumps to completion; the failed child (already `pid = None`) is excluded.
    ///
    /// `one_for_all` terminates every alive child; `rest_for_one` terminates the
    /// children after the failed one (`supervisor.erl:1541-1544`, doc lines
    /// 82-85). Children started before the failed child keep running.
    fn begin_group_restart(
        &mut self,
        substrate: &mut S,
        kind: GroupKind,
        failed_idx: usize,
    ) -> Result<(), SubErr<S>> {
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

    /// Restart every child from `from` to the end that is not currently running,
    /// in forward order (OTP `start_children`). Each started child is
    /// re-monitored.
    ///
    /// A `start_fn` failure does NOT tear the supervisor down: the failed child
    /// enters the `restarting` state and a deferred retry is scheduled, mirroring
    /// OTP `restart_multiple_children` (`supervisor.erl:1550-1561`). The
    /// remaining children in the group are NOT started in this pass (OTP's
    /// `start_children` stops at the first failure); the retry picks them up.
    fn start_children_from(&mut self, substrate: &mut S, from: usize) -> Result<(), SubErr<S>> {
        for i in from..self.children.len() {
            if self.children[i].pid.is_some() {
                continue;
            }
            let id = self.children[i].spec.id.clone();
            match self.do_start_at(substrate, i) {
                Ok(pid) => {
                    self.children[i].pid = Some(pid.clone());
                    self.children[i].restarting = false;
                    let ref_ = substrate
                        .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
                        .map_err(SupervisorHostError::Substrate)?;
                    self.monitor_map.insert(ref_, i);
                    // OTP `report_progress` on the restart path.
                    self.events
                        .push(SupervisorEvent::ChildRestarted { id, pid });
                }
                Err(_) => {
                    // OTP `?report_error(start_error, ...)` + `{try_again, ...}`
                    // (`supervisor.erl:1550-1561`).
                    self.events
                        .push(SupervisorEvent::ChildStartError { id: id.clone() });
                    self.events
                        .push(SupervisorEvent::RestartRetryScheduled { id });
                    // Enter the restarting state and stop the start pass; the
                    // deferred retry (`drive_retries`) resumes from here.
                    self.children[i].restarting = true;
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Call `start_fn` for the child at `idx`.
    ///
    /// Clones the `Arc<dyn Fn>` before calling, so the borrow on
    /// `self.children` is released and there is no aliasing with `&mut substrate`.
    fn do_start_at(&mut self, substrate: &mut S, idx: usize) -> Result<Pid, SubErr<S>> {
        let id = self.children[idx].spec.id.clone();
        let start_fn = Arc::clone(&self.children[idx].spec.start_fn);
        start_fn(substrate).map_err(|e| SupervisorHostError::ChildStartFailed {
            id,
            source: Box::new(e),
        })
    }
}

// ---------------------------------------------------------------------------
// Concrete blocking driver (the `run_drive_loop` analogue, ADR 0034).
// ---------------------------------------------------------------------------

use erly_node_blocking::{MailboxError, MailboxEvent, Node, NodeError};
use std::time::{Duration, Instant};

/// How long the blocking driver blocks per `recv` slice while awaiting a DOWN
/// with no bounded deadline (brutal_kill / infinity, or after escalation).
const DRIVE_SLICE: Duration = Duration::from_millis(50);

impl SupervisorHost<Node> {
    /// Synchronously terminate a child by id, returning once the child is dead
    /// and its entry removed.
    ///
    /// The blocking convenience over [`request_terminate_child`][Self::request_terminate_child]:
    /// it requests the termination, then pumps the supervisor's own mailbox
    /// (owning the `Mailbox::recv` wait + the shutdown deadline) until the
    /// child's DOWN is consumed.
    pub fn terminate_child(
        &mut self,
        node: &mut Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError<NodeError>> {
        self.request_terminate_child(node, id)?;
        self.drive_pending(node)
    }

    /// Process a single concrete mailbox event, pumping any group-restart
    /// termination it triggers to completion.
    ///
    /// The blocking consumer calls this in their poll loop after draining the
    /// supervisor's mailbox. It converts the `MailboxEvent` to a
    /// [`SubstrateEvent`], dispatches it via [`handle_event`][Self::handle_event],
    /// then pumps any in-flight termination (and replays buffered events) so the
    /// call returns only once the supervisor is settled -- the synchronous
    /// behaviour blocking consumers expect.
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError<NodeError>> {
        self.handle_event(node, SubstrateEvent::from(event))?;
        self.drive_pending(node)
    }

    /// Pump the supervisor's own mailbox until no termination is in flight and
    /// no buffered events remain.
    ///
    /// This is the supervisor's analogue of `erly-genserver-blocking`'s
    /// `run_drive_loop`: it owns the wait (`Mailbox::recv`) and the shutdown
    /// deadline clock that the substrate-neutral state machine deliberately
    /// does not. While a child's DOWN is awaited it `recv`s from the mailbox and
    /// feeds each event back through [`handle_event`][Self::handle_event]; for a
    /// `Timeout` child it escalates to `kill` once the grace window elapses.
    /// Between sequences it replays the events buffered during the wait.
    fn drive_pending(&mut self, node: &mut Node) -> Result<(), SupervisorHostError<NodeError>> {
        // The monitor ref + start instant of the await currently being timed,
        // so the `Timeout` deadline is measured from when *that* child became
        // in-flight (reset each time the awaited child advances).
        let mut timing: Option<(Ref, Instant)> = None;
        loop {
            match self.pending_await() {
                Some(info) => {
                    let started = match &timing {
                        Some((r, t)) if *r == info.mon_ref => *t,
                        _ => {
                            let now = Instant::now();
                            timing = Some((info.mon_ref.clone(), now));
                            now
                        }
                    };
                    let recv_result = match info.shutdown {
                        Shutdown::Timeout(ms) if !info.escalated => {
                            let deadline = Duration::from_millis(ms);
                            let elapsed = started.elapsed();
                            if elapsed >= deadline {
                                // Grace period elapsed: escalate to an untrappable
                                // kill and keep waiting for the guaranteed DOWN.
                                self.escalate_in_flight(node)?;
                                continue;
                            }
                            self.mailbox.recv(deadline - elapsed)
                        }
                        _ => self.mailbox.recv(DRIVE_SLICE),
                    };
                    match recv_result {
                        Ok(Some(event)) => {
                            self.handle_event(node, SubstrateEvent::from(event))?;
                        }
                        Ok(None) => {
                            // Slice elapsed with no event; the loop re-checks the
                            // deadline (bounded waits escalate; unbounded waits
                            // keep slicing -- the kill path always yields a DOWN).
                        }
                        Err(MailboxError::Killed { .. }) => {
                            // The supervisor's own subscription was torn down; the
                            // child's DOWN can no longer arrive. Synthesise the
                            // awaited DOWN as `killed` so termination completes
                            // rather than spinning forever.
                            let down = SubstrateEvent::MonitorDown {
                                ref_: info.mon_ref.clone(),
                                target: Term::Pid(info.pid.clone()),
                                reason: killed_term(),
                            };
                            self.handle_event(node, down)?;
                        }
                    }
                }
                None => match self.next_buffered() {
                    Some(event) => {
                        self.handle_event(node, event)?;
                    }
                    None => break,
                },
            }
        }
        Ok(())
    }
}

/// The running state of a child in a [`WhichChild`] snapshot.
///
/// OTP's `which_children/1` reports the child-record pid slot, which is a
/// `pid()`, the atom `undefined`, or the atom `restarting` when a deferred
/// `try_again_restart` is pending (`supervisor.erl:1162-1180`, child-record pid
/// type `pid() | undefined | {restarting, _}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildStatus {
    /// The child is running with this pid (OTP reports the `pid()`).
    Running(Pid),
    /// A (re-)start failed and a deferred retry is pending (OTP's
    /// `{restarting, _}`, reported as the atom `restarting`). Driven by
    /// [`SupervisorHost::drive_retries`].
    Restarting,
    /// The child is not running and no retry is pending (OTP's `undefined`).
    NotRunning,
}

/// A snapshot entry from [`SupervisorHost::which_children`].
///
/// Matches OTP's `supervisor:which_children/1` 4-tuple
/// `{Id, Pid, Type, Modules}` (`supervisor.erl:1169-1180`). For
/// `simple_one_for_one` supervisors the `id` is always the atom `undefined`
/// (`supervisor.erl:1162-1167`).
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
    ///
    /// Convenience for callers that only care about the running pid and treat
    /// both `Restarting` and `NotRunning` as "no pid".
    pub fn pid(&self) -> Option<&Pid> {
        match &self.status {
            ChildStatus::Running(pid) => Some(pid),
            ChildStatus::Restarting | ChildStatus::NotRunning => None,
        }
    }
}

/// Counts returned by [`SupervisorHost::count_children`].
///
/// Mirrors OTP's `supervisor:count_children/1` proplist entries.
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

/// The `shutdown` atom term used as the exit reason when terminating children.
fn shutdown_term() -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(b"shutdown").expect("static atom"))
}

/// The `kill` atom term used as the exit reason for `brutal_kill` children.
fn kill_term() -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(b"kill").expect("static atom"))
}

/// The `killed` atom term -- the DOWN reason an untrappable `exit(Pid, kill)`
/// produces (`supervisor.erl:1613`), used as the synthetic reason when the
/// supervisor's own subscription is torn down mid-wait.
fn killed_term() -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(b"killed").expect("static atom"))
}

/// The `undefined` atom, used as the `which_children` id for
/// `simple_one_for_one` supervisors (`supervisor.erl:1162-1167`).
fn undefined_atom() -> Atom {
    erly_symbols::Atom::from_utf8(b"undefined").expect("static atom")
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

/// Return `true` when the exit reason is `killed` (the result of an
/// untrappable `exit(Pid, kill)`, `supervisor.erl:1613`).
fn is_killed(reason: &Term) -> bool {
    matches!(reason, Term::Atom(a) if a.as_str() == "killed")
}

/// Return `true` when the exit reason is the bare atom `shutdown` (not the
/// `{shutdown, _}` tuple).
fn is_bare_shutdown(reason: &Term) -> bool {
    matches!(reason, Term::Atom(a) if a.as_str() == "shutdown")
}

/// Whether a child's DOWN reason during synchronous shutdown is in OTP's
/// clean-exit set, i.e. should NOT raise `shutdown_error`.
///
/// Faithful to OTP `shutdown/1` (`supervisor.erl:1609-1657`), whose clean set is
/// both shutdown-type and restart-type dependent:
///
/// - `brutal_kill` (`exit(Pid, kill)`): `killed` is clean (the expected result);
///   `shutdown` / `{shutdown, _}` / `normal` are clean only for a non-permanent
///   child (`when not (?is_permanent(Child))`).
/// - `timeout()` / `infinity` (`exit(Pid, shutdown)`, then `kill` after the
///   grace window): the bare atom `shutdown` is clean unconditionally; `normal`
///   and `{shutdown, _}` are clean only for a non-permanent child; **`killed` is
///   NOT clean** -- a child that had to be force-killed after ignoring
///   `shutdown` within its timeout is a reportable `shutdown_error`.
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
    use super::*;

    fn atom(s: &str) -> Term {
        Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn shutdown_tuple() -> Term {
        Term::Tuple(vec![atom("shutdown"), atom("graceful")])
    }

    /// `brutal_kill` clean set (OTP `supervisor.erl:1609-1622`): `killed` always
    /// clean; `shutdown` / `{shutdown, _}` / `normal` clean only when not
    /// permanent; anything else reportable.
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
            assert!(
                is_clean_shutdown(&reason, Shutdown::BrutalKill, false),
                "{reason:?} clean for non-permanent"
            );
            assert!(
                !is_clean_shutdown(&reason, Shutdown::BrutalKill, true),
                "{reason:?} reportable for permanent"
            );
        }
        assert!(!is_clean_shutdown(
            &atom("bang"),
            Shutdown::BrutalKill,
            false
        ));
    }

    /// `timeout()` / `infinity` clean set (OTP `supervisor.erl:1627-1656`): bare
    /// `shutdown` clean unconditionally; `{shutdown, _}` / `normal` clean only
    /// when not permanent; `killed` (force-kill after the grace window) is
    /// reportable; anything else reportable.
    #[test]
    fn timeout_and_infinity_clean_set() {
        for shutdown in [Shutdown::Timeout(1_000), Shutdown::Infinity] {
            assert!(is_clean_shutdown(&atom("shutdown"), shutdown, true));
            assert!(is_clean_shutdown(&atom("shutdown"), shutdown, false));
            for reason in [shutdown_tuple(), atom("normal")] {
                assert!(
                    is_clean_shutdown(&reason, shutdown, false),
                    "{reason:?} clean for non-permanent under {shutdown:?}"
                );
                assert!(
                    !is_clean_shutdown(&reason, shutdown, true),
                    "{reason:?} reportable for permanent under {shutdown:?}"
                );
            }
            // A child force-killed after ignoring `shutdown` is a shutdown_error.
            assert!(!is_clean_shutdown(&atom("killed"), shutdown, false));
            assert!(!is_clean_shutdown(&atom("killed"), shutdown, true));
            assert!(!is_clean_shutdown(&atom("bang"), shutdown, false));
        }
    }
}
