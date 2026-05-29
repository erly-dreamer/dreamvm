//! [`SupervisorHost`]: the main supervisor tree type.

use std::collections::HashMap;
use std::sync::Arc;

use erly_etf::Term;
use erly_node_blocking::{
    Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeEvent,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::error::SupervisorHostError;
use crate::restart::{IntensityTracker, RestartStrategy};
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
/// [`SupervisorHost::handle_mailbox_events`] from within their poll loop:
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
        }
    }

    /// Return a reference to the supervisor's own mailbox.
    ///
    /// The consumer drives the supervisor by calling `mailbox.try_recv()` or
    /// `mailbox.recv(timeout)` and passing events to
    /// [`SupervisorHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut Mailbox {
        &mut self.mailbox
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
        let pid = Self::do_start(&spec, node)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
        });
        self.set_monitor(node, idx)?;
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
        let pid = Self::do_start(&spec, node)?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
        });
        self.set_monitor(node, idx)?;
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
                pid: e.pid.clone(),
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

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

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

    /// Terminate a single child (send exit, do NOT remove from children vec).
    ///
    /// The exit reason is chosen from the child's [`Shutdown`]:
    /// `BrutalKill` sends `kill`, every other variant sends `shutdown`,
    /// mirroring OTP's `shutdown/1` first signal (`supervisor.erl:1609-1657`).
    ///
    /// This send is currently fire-and-forget; the synchronous monitor + wait
    /// for `{'DOWN', ...}` and the timeout/infinity escalation are tracked as
    /// the synchronous-shutdown buildout item in the scope doc.
    fn do_terminate_one(&mut self, node: &mut Node, idx: usize) -> Result<(), SupervisorHostError> {
        if let Some(pid) = self.children[idx].pid.clone() {
            let reason = match self.children[idx].spec.shutdown {
                Shutdown::BrutalKill => kill_term(),
                Shutdown::Timeout(_) | Shutdown::Infinity => shutdown_term(),
            };
            let _ = node.exit(pid, reason);
            self.children[idx].pid = None;
        }
        Ok(())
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
        // Mark the child as not running.
        self.children[idx].pid = None;

        let should_restart = self.should_restart(idx, &reason);

        if !should_restart {
            // Temporary or transient-normal: remove the spec if temporary.
            if self.children[idx].spec.restart_type == RestartType::Temporary {
                self.remove_child_at(node, idx);
            }
            return Ok(());
        }

        // Record the restart against the intensity tracker.
        if self.intensity.record_restart() {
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
    fn restart_one(&mut self, node: &mut Node, idx: usize) -> Result<(), SupervisorHostError> {
        let pid = self.do_start_at(node, idx)?;
        self.children[idx].pid = Some(pid.clone());
        let ref_ = node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))?;
        self.monitor_map.insert(ref_, idx);
        Ok(())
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
        // Stop all alive children (reverse order, excluding already-dead failed).
        for i in (0..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i)?;
            }
        }
        // Clear all monitors; the surviving children re-monitor below.
        self.monitor_map.clear();
        // Drop temporary children (reverse order so indices stay valid). They
        // were terminated above and OTP does not restart them.
        for i in (0..len).rev() {
            if self.children[i].spec.restart_type == RestartType::Temporary {
                self.children.remove(i);
            }
        }
        // Restart the surviving children in forward order.
        for i in 0..self.children.len() {
            let pid = self.do_start_at(node, i)?;
            self.children[i].pid = Some(pid.clone());
            let ref_ = node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))?;
            self.monitor_map.insert(ref_, i);
        }
        Ok(())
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
        // Stop children after the failed one (reverse).
        for i in (failed_idx + 1..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i)?;
            }
            // Drop the after-children's monitors; they re-monitor below if
            // they survive (the failed child's own monitor was already
            // removed in `on_monitor_down`).
            let demonitor_ref = self
                .monitor_map
                .iter()
                .find(|&(_, &j)| j == i)
                .map(|(r, _)| r.clone());
            if let Some(ref_) = demonitor_ref {
                self.monitor_map.remove(&ref_);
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
        for i in failed_idx..self.children.len() {
            let pid = self.do_start_at(node, i)?;
            self.children[i].pid = Some(pid.clone());
            let ref_ = node.monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))?;
            self.monitor_map.insert(ref_, i);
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
    /// The current pid, if the child is running.
    pub pid: Option<Pid>,
    /// Whether this is a worker or nested supervisor.
    pub child_type: ChildType,
    /// The modules the child uses (OTP's fourth tuple element).
    pub modules: Modules,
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
