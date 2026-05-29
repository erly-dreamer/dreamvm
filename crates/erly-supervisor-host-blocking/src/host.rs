//! [`SupervisorHost`]: the main supervisor tree type.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_node_blocking::{
    Mailbox, MailboxError, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeEvent,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::SupervisorHostError;
use crate::event::SupervisorEvent;
use crate::restart::{AutoShutdown, IntensityTracker, RestartStrategy};
use crate::spec::{ChildEntry, ChildSpec, ChildType, Modules, RestartType, Shutdown};

/// A local supervisor tree hosted by a [`Node`].
///
/// `SupervisorHost` tracks child processes and reacts to their failures by
/// applying the configured [`RestartStrategy`]. It uses `Node::monitor` to
/// detect child exits (the supervisor's own pid is the monitor `from`).
///
/// # Drive loop integration
///
/// The supervisor does not own a thread. The consumer drives it by calling
/// [`SupervisorHost::handle_mailbox_event`] from within their poll loop:
///
/// ```ignore
/// loop {
///     let _node_events = node.poll(Duration::from_millis(10));
///     while let Ok(Some(event)) = sup_mailbox.try_recv() {
///         sup.handle_mailbox_event(event, &mut node)?;
///     }
/// }
/// ```
///
/// Or equivalently, pull events via the exposed `Mailbox` and dispatch them.
///
/// # `SimpleOneForOne` children
///
/// Use [`SupervisorHost::start_dynamic_child`] to add children under a
/// `SimpleOneForOne` supervisor. The dynamic children share the template spec
/// stored at construction time; each call produces a fresh pid.
pub struct SupervisorHost {
    /// The supervisor's own local pid (used as the `from` in monitor calls).
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the supervisor's self pid.
    pub(crate) mailbox: Mailbox,
    /// The restart strategy.
    strategy: RestartStrategy,
    /// Intensity tracker for restart flooding.
    intensity: IntensityTracker,
    /// Ordered child entries (insertion order is the restart order for
    /// `rest_for_one` and `one_for_all`).
    children: Vec<ChildEntry>,
    /// Monitor ref -> child index, for fast dispatch of `MonitorDown` events.
    monitor_map: HashMap<Ref, usize>,
    /// Events buffered during a synchronous shutdown wait (a different child's
    /// DOWN, an `Exit`, a stray message), re-dispatched once the top-level
    /// event is fully handled. Deferring keeps `children` indices stable across
    /// the in-progress group-restart loop while preserving OTP's
    /// process-one-signal-to-completion ordering.
    pending_redispatch: Vec<MailboxEvent>,
    /// The automatic-shutdown policy (OTP 24+'s `auto_shutdown` flag). Defaults
    /// to [`AutoShutdown::Never`] (OTP's default), set via
    /// [`SupervisorHost::set_auto_shutdown`].
    auto_shutdown: AutoShutdown,
    /// Observability event accumulator. Drained by [`SupervisorHost::take_events`].
    events: Vec<SupervisorEvent>,
}

impl SupervisorHost {
    /// Create a new `SupervisorHost` that uses `node` as its substrate.
    ///
    /// Allocates a local pid for the supervisor and subscribes a mailbox so
    /// that `MonitorDown` and `Exit` signals are delivered. The mailbox is
    /// accessible via [`SupervisorHost::mailbox`].
    ///
    /// # Parameters
    ///
    /// - `node`: the node to host the supervisor in.
    /// - `strategy`: the restart strategy.
    /// - `max_restarts`: the maximum number of restarts before the supervisor
    ///   exceeds its intensity limit.
    /// - `max_seconds`: the sliding window width (seconds) for `max_restarts`.
    pub fn with_node(
        node: &mut Node,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Self {
        let self_pid = node.local_pid();
        let options = MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        };
        // subscribe_with_options returns Some(mailbox) for a fresh unsubscribed pid.
        let mailbox = node
            .subscribe_with_options(self_pid.clone(), options)
            .expect("fresh pid should not already have a mailbox");
        Self {
            self_pid,
            mailbox,
            strategy,
            intensity: IntensityTracker::new(max_restarts, max_seconds),
            children: Vec::new(),
            monitor_map: HashMap::new(),
            pending_redispatch: Vec::new(),
            auto_shutdown: AutoShutdown::Never,
            events: Vec::new(),
        }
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
    pub fn set_auto_shutdown(&mut self, policy: AutoShutdown) -> Result<(), SupervisorHostError> {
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
    /// The consumer drives the supervisor by calling `mailbox.try_recv()` or
    /// `mailbox.recv(timeout)` and passing events to
    /// [`SupervisorHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut Mailbox {
        &mut self.mailbox
    }

    /// Drain and return all [`SupervisorEvent`]s accumulated since the last
    /// call (or since construction).
    ///
    /// Call this after each [`handle_mailbox_event`][Self::handle_mailbox_event]
    /// or [`drive_retries`][Self::drive_retries] invocation to observe what
    /// happened. Events are in causal order within a single drive step.
    ///
    /// The accumulator is cleared; a subsequent call returns an empty `Vec`
    /// until the next drive step produces new events.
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
    pub fn start_child(
        &mut self,
        node: &mut Node,
        spec: ChildSpec,
    ) -> Result<Pid, SupervisorHostError> {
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
        let pid = Self::do_start(&spec, node)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
            restarting: false,
        });
        self.set_monitor(node, idx)?;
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
        node: &mut Node,
        spec: ChildSpec,
    ) -> Result<Pid, SupervisorHostError> {
        if self.strategy != RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        self.validate_significant(&spec)?;
        let id = spec.id.clone();
        let pid = Self::do_start(&spec, node)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
            restarting: false,
        });
        self.set_monitor(node, idx)?;
        // OTP `report_progress` (`supervisor.erl:1024`).
        self.events.push(SupervisorEvent::ChildStarted {
            id,
            pid: pid.clone(),
        });
        Ok(pid)
    }

    /// Terminate a child by id.
    ///
    /// Sends an exit signal to the child and removes its entry. The child's
    /// monitor is demonitored before removal to suppress spurious `MonitorDown`
    /// events.
    pub fn terminate_child(
        &mut self,
        node: &mut Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError> {
        // OTP rejects terminate_child by id on a simple_one_for_one supervisor
        // (`supervisor.erl:1098-1101`); dynamic children are terminated by pid.
        if self.strategy == RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneTerminateByPid);
        }
        let idx = self
            .children
            .iter()
            .position(|e| &e.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })?;

        self.do_terminate_one(node, idx)?;
        // Remove monitor from map then remove the entry.
        self.remove_child_at(node, idx);
        // A DOWN for another child may have arrived while we waited; re-dispatch
        // it so the explicit terminate does not swallow an unrelated crash.
        while let Some(buffered) = self.next_pending_redispatch() {
            self.dispatch_one(buffered, node)?;
        }
        Ok(())
    }

    /// Return a snapshot of `which_children` information.
    ///
    /// Each entry is `(id, pid_or_none, child_type, modules)` matching OTP's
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

    /// Process a single mailbox event from the supervisor's own mailbox.
    ///
    /// The consumer calls this in their poll loop after draining the mailbox.
    /// Returns `Err(SupervisorHostError::MaxRestartIntensityExceeded)` if the
    /// supervisor should stop (intensity exceeded).
    pub fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError> {
        self.dispatch_one(event, node)?;
        // Re-dispatch any events buffered during a synchronous shutdown wait.
        // Draining at the top level (rather than inline inside
        // `do_terminate_one`) keeps `children` indices stable across an
        // in-progress group restart. A re-dispatched DOWN may buffer more
        // events; loop until the queue is drained.
        while let Some(buffered) = self.next_pending_redispatch() {
            self.dispatch_one(buffered, node)?;
        }
        Ok(())
    }

    /// Pop the next buffered re-dispatch event (FIFO, preserving arrival order).
    fn next_pending_redispatch(&mut self) -> Option<MailboxEvent> {
        if self.pending_redispatch.is_empty() {
            None
        } else {
            Some(self.pending_redispatch.remove(0))
        }
    }

    /// Dispatch a single mailbox event (no pending-queue draining).
    fn dispatch_one(
        &mut self,
        event: MailboxEvent,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError> {
        match event {
            MailboxEvent::MonitorDown {
                ref_,
                target: _,
                reason,
            } => {
                self.on_monitor_down(ref_, reason, node)?;
            }
            MailboxEvent::Exit { from, reason } => {
                // An EXIT signal reaching the supervisor's own mailbox means a
                // linked child exited. This path is less common since we use
                // monitors; surface it as a MonitorDown-equivalent by scanning
                // children for the exiting pid.
                if let Some(idx) = self
                    .children
                    .iter()
                    .position(|e| e.pid.as_ref() == Some(&from))
                {
                    self.on_child_down(idx, reason, node)?;
                }
            }
            // All other events are silently ignored by the supervisor host.
            _ => {}
        }
        Ok(())
    }

    /// Process `NodeEvent`s produced by `Node::poll`.
    ///
    /// Convenience wrapper for consumers who prefer to pass the full
    /// `Vec<NodeEvent>` rather than iterating themselves. Most supervisor
    /// behaviour comes through the mailbox path; this method is a no-op for
    /// event types the supervisor does not handle.
    ///
    /// Returns `Err(SupervisorHostError::MaxRestartIntensityExceeded)` if
    /// intensity is exceeded.
    pub fn handle_node_events(
        &mut self,
        events: &[NodeEvent],
        node: &mut Node,
    ) -> Result<(), SupervisorHostError> {
        // NodeEvent does not carry per-pid signals (those go through mailboxes);
        // this method exists so the consumer can pass node events without
        // checking whether the supervisor cares. Currently no NodeEvent variant
        // is actioned by the supervisor.
        let _ = events;
        let _ = node;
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
    /// 1483`); the blocking host has no self-mailbox, so the consumer drives
    /// the retry by calling this on each loop tick while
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
    /// first non-running child: for a group strategy this re-starts the failed
    /// child AND the not-yet-started tail of the group (OTP re-runs the whole
    /// `restart(Strategy, Child, State)` on the `try_again_restart` cast,
    /// `supervisor.erl:1263-1264`); for `one_for_one` only the single child is
    /// non-running.
    pub fn drive_retries(&mut self, node: &mut Node) -> Result<(), SupervisorHostError> {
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
        self.start_children_from(node, from)
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Validate a child spec's `significant` flag against OTP's rules
    /// (`supervisor.erl:2207-2210`): a significant child is rejected under
    /// `AutoShutdown::Never` and with a `Permanent` restart type.
    fn validate_significant(&self, spec: &ChildSpec) -> Result<(), SupervisorHostError> {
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
    fn do_start(spec: &ChildSpec, node: &mut Node) -> Result<Pid, SupervisorHostError> {
        let id = spec.id.clone();
        let start_fn: Arc<_> = Arc::clone(&spec.start_fn);
        start_fn(node).map_err(|e| SupervisorHostError::ChildStartFailed {
            id,
            source: Box::new(e),
        })
    }

    /// Establish a monitor from `self_pid` to the child at `idx`.
    fn set_monitor(&mut self, node: &mut Node, idx: usize) -> Result<(), SupervisorHostError> {
        if let Some(pid) = self.children[idx].pid.clone() {
            let ref_ = node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))?;
            self.monitor_map.insert(ref_, idx);
        }
        Ok(())
    }

    /// Remove a child entry at `idx`, updating the monitor map for all entries
    /// after it (their indices shift).
    fn remove_child_at(&mut self, node: &mut Node, idx: usize) {
        // Demonitor first.
        let demonitor_ref = self
            .monitor_map
            .iter()
            .find(|&(_, &i)| i == idx)
            .map(|(r, _)| r.clone());
        if let Some(ref_) = demonitor_ref {
            self.monitor_map.remove(&ref_);
            let _ = node.demonitor(self.self_pid.clone(), ref_);
        }
        self.children.remove(idx);
        // Shift monitor_map indices for all entries after `idx`.
        for v in self.monitor_map.values_mut() {
            if *v > idx {
                *v -= 1;
            }
        }
    }

    /// Synchronously terminate a single child, OTP `shutdown/1`
    /// (`supervisor.erl:1609-1657`).
    ///
    /// The child's monitor is the supervisor's existing per-child monitor (set
    /// at start); its ref is looked up in `monitor_map`. The signal and the
    /// escalation follow the child's [`Shutdown`]:
    ///
    /// - [`Shutdown::BrutalKill`] -> `exit(child, kill)`, then wait for the
    ///   child's `MonitorDown` with no deadline. `kill` is untrappable, so the
    ///   DOWN is already queued by the time `Node::exit` returns.
    /// - [`Shutdown::Timeout`] -> `exit(child, shutdown)`, wait up to `ms` for
    ///   the DOWN; on deadline escalate to `exit(child, kill)` and wait for the
    ///   now-guaranteed DOWN.
    /// - [`Shutdown::Infinity`] -> `exit(child, shutdown)`, wait with no
    ///   deadline.
    ///
    /// `pid` is cleared and the monitor ref removed ONLY after the child's DOWN
    /// is consumed -- never before the child is confirmed dead (OTP sets
    /// `pid=undefined` only after `do_terminate` returns,
    /// `supervisor.erl:1583`). This closes the zombie/leak window.
    ///
    /// While waiting, any non-target mailbox event (another child's DOWN, an
    /// `Exit`, a stray message) is buffered onto `self.pending_redispatch` and
    /// re-dispatched once the top-level event is fully handled (see
    /// [`SupervisorHost::handle_mailbox_event`]), mirroring OTP's selective
    /// receive on the child's monitor ref. Deferring rather than re-dispatching
    /// inline keeps `children` indices stable across an in-progress
    /// group-restart loop.
    fn do_terminate_one(&mut self, node: &mut Node, idx: usize) -> Result<(), SupervisorHostError> {
        let Some(pid) = self.children[idx].pid.clone() else {
            return Ok(());
        };
        let Some(mon_ref) = self.monitor_ref_for(idx) else {
            // No monitor for a live child should be impossible (set_monitor
            // always records one for a Some pid). Defensively clear and return.
            self.children[idx].pid = None;
            return Ok(());
        };

        let child_id = self.children[idx].spec.id.clone();

        // The exit reason received from the child's DOWN. Collected so we can
        // check for an unexpected reason and emit ShutdownError (OTP
        // `?report_error(shutdown_error, OtherReason, ...)`,
        // `supervisor.erl:1593`).
        let down_reason: Term = match self.children[idx].spec.shutdown {
            Shutdown::BrutalKill => {
                let _ = node.exit(pid.clone(), kill_term());
                // `kill` is untrappable; reason is always `killed`. The
                // wait_for_target_down returns Some(reason) for BrutalKill.
                self.wait_for_target_down(&mon_ref, None)?
                    .unwrap_or_else(kill_term)
            }
            Shutdown::Infinity => {
                let _ = node.exit(pid.clone(), shutdown_term());
                self.wait_for_target_down(&mon_ref, None)?
                    .unwrap_or_else(shutdown_term)
            }
            Shutdown::Timeout(ms) => {
                let _ = node.exit(pid.clone(), shutdown_term());
                let deadline = Duration::from_millis(ms);
                match self.wait_for_target_down(&mon_ref, Some(deadline))? {
                    Some(r) => r,
                    None => {
                        // Grace period elapsed: escalate to an untrappable kill
                        // and wait for the guaranteed DOWN.
                        let _ = node.exit(pid.clone(), kill_term());
                        self.wait_for_target_down(&mon_ref, None)?
                            .unwrap_or_else(kill_term)
                    }
                }
            }
        };

        // OTP `shutdown/1` (`supervisor.erl:1625-1656`) returns `{error, Reason}`
        // when the child's DOWN reason is not in the clean-exit set. The full
        // OTP set varies by shutdown type and restart type; in the blocking host
        // we accept `killed` (always clean: the kill path), `shutdown`,
        // `{shutdown, _}`, and `normal` (OTP's standard clean reasons). Any
        // other reason (e.g. the child crashed with `bang` during the wait) is
        // unexpected and triggers `report_error(shutdown_error, ...)`.
        let unexpected = !(is_killed(&down_reason) || is_normal_or_shutdown(&down_reason));
        if unexpected {
            self.events.push(SupervisorEvent::ShutdownError {
                id: child_id,
                pid: pid.clone(),
                reason: down_reason,
            });
        }

        // The child is confirmed dead. Drop its monitor and clear the pid.
        self.monitor_map.remove(&mon_ref);
        self.children[idx].pid = None;
        Ok(())
    }

    /// The monitor ref currently registered for the child at `idx`, if any.
    fn monitor_ref_for(&self, idx: usize) -> Option<Ref> {
        self.monitor_map
            .iter()
            .find(|&(_, &i)| i == idx)
            .map(|(r, _)| r.clone())
    }

    /// Drain the supervisor mailbox until the `MonitorDown` matching
    /// `target_ref` arrives, or `deadline` (relative duration) elapses.
    ///
    /// Returns `Ok(Some(reason))` when the target DOWN was consumed (carrying
    /// the exit reason for `ShutdownError` detection), `Ok(None)` when the
    /// deadline elapsed first (caller escalates). With `deadline = None` the
    /// wait is unbounded -- the kill path always produces a DOWN, so this
    /// terminates.
    ///
    /// Every event that is NOT the target DOWN is pushed onto
    /// `self.pending_redispatch` for later re-dispatch by
    /// [`SupervisorHost::handle_mailbox_event`]. The target's own `MonitorDown`
    /// is consumed here and not buffered (the caller clears the pid / removes
    /// the ref).
    fn wait_for_target_down(
        &mut self,
        target_ref: &Ref,
        deadline: Option<Duration>,
    ) -> Result<Option<Term>, SupervisorHostError> {
        let started = Instant::now();
        loop {
            let event = match deadline {
                None => self.mailbox.recv(Duration::from_millis(50)),
                Some(d) => {
                    let elapsed = started.elapsed();
                    if elapsed >= d {
                        return Ok(None);
                    }
                    self.mailbox.recv(d - elapsed)
                }
            };
            match event {
                Ok(Some(MailboxEvent::MonitorDown { ref_, reason, .. })) if &ref_ == target_ref => {
                    return Ok(Some(reason));
                }
                Ok(Some(other)) => self.pending_redispatch.push(other),
                Ok(None) => {
                    // Timed out on this poll slice. For an unbounded wait, keep
                    // looping (the DOWN is coming); for a bounded wait the
                    // deadline check at the top closes it.
                    if deadline.is_none() {
                        continue;
                    }
                }
                Err(MailboxError::Killed { .. }) => {
                    // The supervisor's own subscription was torn down; the
                    // child's DOWN can no longer arrive. Treat as confirmed
                    // dead so termination does not spin forever.
                    // Use a sentinel reason that is a valid clean exit.
                    return Ok(Some(Term::Atom(
                        erly_symbols::Atom::from_utf8(b"killed").expect("static atom"),
                    )));
                }
            }
        }
    }

    /// React to a `MonitorDown` event for a child.
    fn on_monitor_down(
        &mut self,
        ref_: Ref,
        reason: Term,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError> {
        let idx = match self.monitor_map.remove(&ref_) {
            Some(i) => i,
            None => return Ok(()), // stale monitor; ignore
        };
        self.on_child_down(idx, reason, node)
    }

    /// React to a child at `idx` going down with the given reason.
    fn on_child_down(
        &mut self,
        idx: usize,
        reason: Term,
        node: &mut Node,
    ) -> Result<(), SupervisorHostError> {
        // Capture id and pid before clearing the pid slot; both are needed for
        // the ChildTerminated event and for auto_shutdown trigger_id.
        let child_id = self.children[idx].spec.id.clone();
        let child_pid = self.children[idx].pid.clone();

        // Mark the child as not running and drop any lingering monitor ref. For
        // the `MonitorDown` path the ref was already removed in
        // `on_monitor_down`; for the `Exit` pid-scan path it is still present,
        // and a group restart would otherwise leave a stale ref pointing at the
        // (about to be restarted) index. Removal here keeps `monitor_map` in
        // one-ref-per-live-child shape.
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
                self.remove_child_at(node, idx);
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
                self.restart_one(node, idx)?;
            }
            RestartStrategy::OneForAll => {
                self.restart_all(node, idx)?;
            }
            RestartStrategy::RestForOne => {
                self.restart_rest_for_one(node, idx)?;
            }
        }

        Ok(())
    }

    /// Decide whether to restart the child at `idx` given the exit `reason`.
    fn should_restart(&self, idx: usize, reason: &Term) -> bool {
        match self.children[idx].spec.restart_type {
            RestartType::Permanent => true,
            RestartType::Temporary => false,
            RestartType::Transient => !is_normal_or_shutdown(reason),
        }
    }

    /// Restart a single child in-place.
    ///
    /// On a `start_fn` failure the child enters the `restarting` state and a
    /// deferred retry is scheduled, mirroring OTP `restart(one_for_one, ...)`
    /// (`supervisor.erl:1536-1539`): the child pid becomes `{restarting, _}`
    /// and `try_again_restart` is cast to self rather than tearing the
    /// supervisor down. `simple_one_for_one` (`supervisor.erl:1519-1525`) and
    /// `one_for_one` share this path.
    fn restart_one(&mut self, node: &mut Node, idx: usize) -> Result<(), SupervisorHostError> {
        let id = self.children[idx].spec.id.clone();
        match self.do_start_at(node, idx) {
            Ok(pid) => {
                self.children[idx].pid = Some(pid.clone());
                self.children[idx].restarting = false;
                let ref_ = node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))?;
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

    /// Stop all children (in reverse order), then restart the non-temporary
    /// ones (in forward order).
    ///
    /// OTP's `terminate_children/2` (`supervisor.erl:1571-1586`) returns
    /// `remove` for temporary children, so they are absent from the subsequent
    /// `start_children` pass: a temporary child caught in a `one_for_all`
    /// restart is terminated and dropped, never restarted.
    fn restart_all(
        &mut self,
        node: &mut Node,
        _failed_idx: usize,
    ) -> Result<(), SupervisorHostError> {
        let len = self.children.len();
        // Stop all alive children (reverse order, excluding the already-dead
        // failed child). Each `do_terminate_one` waits for the child's DOWN and
        // removes its monitor ref before returning, so by the end of this loop
        // every terminated child is confirmed dead (OTP `terminate_children`,
        // `supervisor.erl:1571-1586`).
        for i in (0..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i)?;
            }
        }
        // Drop temporary children (reverse order so indices stay valid). They
        // were terminated above and OTP does not restart them.
        for i in (0..len).rev() {
            if self.children[i].spec.restart_type == RestartType::Temporary {
                self.children.remove(i);
            }
        }
        // Restart the surviving children in forward order (OTP `start_children`).
        self.start_children_from(node, 0)
    }

    /// Stop the failed child and every child started after it (in reverse),
    /// then restart the non-temporary survivors from `failed_idx` forward.
    ///
    /// Children started before the failed child keep running, matching OTP's
    /// `rest_for_one` (`supervisor.erl:1541-1544`, doc `supervisor.erl:82-85`:
    /// "the child processes after the terminated child process in the start
    /// order are terminated. Then the terminated child process and all child
    /// processes after it are restarted."). Temporary children in this set are
    /// removed rather than restarted (`supervisor.erl:1571-1586`).
    fn restart_rest_for_one(
        &mut self,
        node: &mut Node,
        failed_idx: usize,
    ) -> Result<(), SupervisorHostError> {
        let len = self.children.len();
        // Stop children after the failed one (reverse). The synchronous
        // `do_terminate_one` waits for each child's DOWN and removes its monitor
        // ref before returning -- no manual demonitor needed. The failed child's
        // own monitor was already removed in `on_monitor_down`.
        for i in (failed_idx + 1..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i)?;
            }
        }
        // Drop temporary children in the affected range [failed_idx, len)
        // (reverse order so indices stay valid). The failed child at
        // `failed_idx` is included: a temporary child that triggered the
        // restart is removed, not restarted.
        for i in (failed_idx..len).rev() {
            if self.children[i].spec.restart_type == RestartType::Temporary {
                self.children.remove(i);
            }
        }
        // Restart the surviving children from `failed_idx` forward.
        self.start_children_from(node, failed_idx)
    }

    /// Restart every child from `from` to the end of the children vector that
    /// is not currently running, in forward order (OTP `start_children`).
    ///
    /// Used by the group-restart strategies after the terminate-and-confirm
    /// pass. Each started child is re-monitored.
    ///
    /// A `start_fn` failure does NOT tear the supervisor down: the failed child
    /// enters the `restarting` state and a deferred retry is scheduled, mirroring
    /// OTP `restart_multiple_children` (`supervisor.erl:1550-1561`), which sets
    /// the child pid to `{restarting, _}` and `try_again_restart`-casts to self
    /// rather than propagating the error. The remaining children in the group
    /// are NOT started in this pass (OTP's `start_children` stops at the first
    /// failure); they stay un-started and are picked up by the retry.
    fn start_children_from(
        &mut self,
        node: &mut Node,
        from: usize,
    ) -> Result<(), SupervisorHostError> {
        for i in from..self.children.len() {
            if self.children[i].pid.is_some() {
                continue;
            }
            let id = self.children[i].spec.id.clone();
            match self.do_start_at(node, i) {
                Ok(pid) => {
                    self.children[i].pid = Some(pid.clone());
                    self.children[i].restarting = false;
                    let ref_ =
                        node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))?;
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
    /// `self.children` is released and there is no aliasing with `&mut node`.
    fn do_start_at(&mut self, node: &mut Node, idx: usize) -> Result<Pid, SupervisorHostError> {
        let id = self.children[idx].spec.id.clone();
        let start_fn = Arc::clone(&self.children[idx].spec.start_fn);
        start_fn(node).map_err(|e| SupervisorHostError::ChildStartFailed {
            id,
            source: Box::new(e),
        })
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
