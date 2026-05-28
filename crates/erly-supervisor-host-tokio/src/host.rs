//! [`SupervisorHost`]: the main async supervisor tree type.

use std::collections::HashMap;
use std::sync::Arc;

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, MonitorTarget, Node,
};
use erly_symbols::{Atom, Pid, Ref};

use crate::error::SupervisorHostError;
use crate::restart::{IntensityTracker, RestartStrategy};
use crate::spec::{ChildEntry, ChildSpec, ChildType, RestartType};

/// A local supervisor tree hosted by a tokio [`Node`].
///
/// `SupervisorHost` tracks child processes and reacts to their failures by
/// applying the configured [`RestartStrategy`]. It uses `Node::monitor` to
/// detect child exits via `MailboxEvent::MonitorDown`.
///
/// # Drive loop integration
///
/// The supervisor does not own a task. The consumer drives it by calling
/// [`SupervisorHost::handle_mailbox_event`] in their async event loop:
///
/// ```ignore
/// loop {
///     let event = sup.mailbox().recv().await.expect("mailbox alive");
///     sup.handle_mailbox_event(event, &node).await?;
/// }
/// ```
pub struct SupervisorHost {
    /// The supervisor's own local pid.
    pub(crate) self_pid: Pid,
    /// The mailbox owned by the supervisor's self pid.
    pub(crate) mailbox: AsyncMailbox,
    /// The restart strategy.
    strategy: RestartStrategy,
    /// Intensity tracker.
    intensity: IntensityTracker,
    /// Ordered child entries.
    children: Vec<ChildEntry>,
    /// Monitor ref -> child index.
    monitor_map: HashMap<Ref, usize>,
}

impl SupervisorHost {
    /// Create a new `SupervisorHost` using `node` as its substrate.
    ///
    /// Allocates a local pid for the supervisor and subscribes a mailbox with
    /// `trap_exit = true` so that both `Exit` and `MonitorDown` events are
    /// delivered.
    ///
    /// # Parameters
    ///
    /// - `node`: the node to host the supervisor in.
    /// - `strategy`: the restart strategy.
    /// - `max_restarts`: the maximum number of restarts before the supervisor
    ///   exceeds its intensity limit.
    /// - `max_seconds`: the sliding window width (seconds) for `max_restarts`.
    pub async fn with_node(
        node: &Node,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
    ) -> Self {
        let (self_pid, mailbox) = node
            .spawn_local(MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: true,
            })
            .await;
        Self {
            self_pid,
            mailbox,
            strategy,
            intensity: IntensityTracker::new(max_restarts, max_seconds),
            children: Vec::new(),
            monitor_map: HashMap::new(),
        }
    }

    /// Return a mutable reference to the supervisor's mailbox.
    ///
    /// The consumer drives the supervisor by calling `mailbox().recv().await`
    /// and passing events to [`SupervisorHost::handle_mailbox_event`].
    pub fn mailbox(&mut self) -> &mut AsyncMailbox {
        &mut self.mailbox
    }

    /// The supervisor's own pid.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Add a child to the supervisor and start it immediately.
    ///
    /// Fails with [`SupervisorHostError::SimpleOneForOneRequiresDynamic`] when
    /// the strategy is `SimpleOneForOne` (use
    /// [`SupervisorHost::start_dynamic_child`] instead).
    ///
    /// Fails with [`SupervisorHostError::ChildAlreadyRegistered`] if a child
    /// with the same `id` is already registered.
    pub async fn start_child(
        &mut self,
        node: &Node,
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
        let pid = Self::do_start(&spec, node).await?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
        });
        self.set_monitor(node, idx).await?;
        Ok(pid)
    }

    /// Add a dynamic child to a `SimpleOneForOne` supervisor.
    ///
    /// The `start_fn` is called immediately; the resulting pid is tracked for
    /// restart.
    pub async fn start_dynamic_child(
        &mut self,
        node: &Node,
        spec: ChildSpec,
    ) -> Result<Pid, SupervisorHostError> {
        if self.strategy != RestartStrategy::SimpleOneForOne {
            return Err(SupervisorHostError::SimpleOneForOneRequiresDynamic);
        }
        let pid = Self::do_start(&spec, node).await?;
        let idx = self.children.len();
        self.children.push(ChildEntry {
            spec,
            pid: Some(pid.clone()),
        });
        self.set_monitor(node, idx).await?;
        Ok(pid)
    }

    /// Terminate a child by id.
    ///
    /// Sends an exit signal to the child and clears its monitor. Mirrors OTP's
    /// `del_child/2` (supervisor.erl): a `temporary` child's spec is fully
    /// removed, while `permanent` / `transient` children keep their spec with
    /// `pid = None` so they remain in [`SupervisorHost::which_children`] and can
    /// be restarted later. The child's monitor is dropped first to suppress a
    /// spurious `MonitorDown`.
    pub async fn terminate_child(
        &mut self,
        node: &Node,
        id: &Atom,
    ) -> Result<(), SupervisorHostError> {
        let idx = self
            .children
            .iter()
            .position(|e| &e.spec.id == id)
            .ok_or_else(|| SupervisorHostError::ChildNotFound { id: id.clone() })?;

        self.do_terminate_one(node, idx).await?;
        if self.children[idx].spec.restart_type == RestartType::Temporary {
            self.remove_child_at(node, idx).await;
        } else {
            self.drop_monitor_at(node, idx).await;
        }
        Ok(())
    }

    /// Return a snapshot of `which_children` information.
    ///
    /// Each entry surfaces `(id, pid_or_none, child_type, restart_type)`. This
    /// is the crate's own shape and does NOT match OTP's
    /// `supervisor:which_children/1` tuple, whose 4th element is the child's
    /// modules list (`{Id, Child, Type, Modules}`, supervisor.erl), not the
    /// restart type.
    pub fn which_children(&self) -> Vec<WhichChild> {
        self.children
            .iter()
            .map(|e| WhichChild {
                id: e.spec.id.clone(),
                pid: e.pid.clone(),
                child_type: e.spec.child_type,
                restart_type: e.spec.restart_type,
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
    /// Returns `Err(SupervisorHostError::MaxRestartIntensityExceeded)` if the
    /// supervisor should stop (intensity exceeded).
    pub async fn handle_mailbox_event(
        &mut self,
        event: MailboxEvent,
        node: &Node,
    ) -> Result<(), SupervisorHostError> {
        match event {
            MailboxEvent::MonitorDown {
                ref_,
                target: _,
                reason,
            } => {
                self.on_monitor_down(ref_, reason, node).await?;
            }
            MailboxEvent::Exit { from, reason } => {
                // An EXIT signal from a linked child. Scan children for the pid.
                if let Some(idx) = self
                    .children
                    .iter()
                    .position(|e| e.pid.as_ref() == Some(&from))
                {
                    self.on_child_down(idx, reason, node).await?;
                }
            }
            // All other events are silently ignored by the supervisor host.
            _ => {}
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn do_start(spec: &ChildSpec, node: &Node) -> Result<Pid, SupervisorHostError> {
        let id = spec.id.clone();
        let start_fn = Arc::clone(&spec.start_fn);
        start_fn(node)
            .await
            .map_err(|e| SupervisorHostError::ChildStartFailed {
                id,
                source: Box::new(e),
            })
    }

    async fn set_monitor(&mut self, node: &Node, idx: usize) -> Result<(), SupervisorHostError> {
        if let Some(pid) = self.children[idx].pid.clone() {
            let ref_ = node
                .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))
                .await?;
            self.monitor_map.insert(ref_, idx);
        }
        Ok(())
    }

    /// Demonitor the child at `idx` and drop its `monitor_map` entry, leaving
    /// the child entry in place. Used when a non-temporary child is terminated
    /// but its spec is retained for a later restart.
    async fn drop_monitor_at(&mut self, node: &Node, idx: usize) {
        let demonitor_ref = self
            .monitor_map
            .iter()
            .find(|&(_, &i)| i == idx)
            .map(|(r, _)| r.clone());
        if let Some(ref_) = demonitor_ref {
            self.monitor_map.remove(&ref_);
            let _ = node.demonitor(self.self_pid.clone(), ref_).await;
        }
    }

    async fn remove_child_at(&mut self, node: &Node, idx: usize) {
        // Demonitor first.
        self.drop_monitor_at(node, idx).await;
        self.children.remove(idx);
        // Shift monitor_map indices for entries after `idx`.
        for v in self.monitor_map.values_mut() {
            if *v > idx {
                *v -= 1;
            }
        }
    }

    async fn do_terminate_one(
        &mut self,
        node: &Node,
        idx: usize,
    ) -> Result<(), SupervisorHostError> {
        if let Some(pid) = self.children[idx].pid.clone() {
            let _ = node.exit(pid, shutdown_term()).await;
            self.children[idx].pid = None;
        }
        Ok(())
    }

    async fn on_monitor_down(
        &mut self,
        ref_: Ref,
        reason: Term,
        node: &Node,
    ) -> Result<(), SupervisorHostError> {
        let idx = match self.monitor_map.remove(&ref_) {
            Some(i) => i,
            None => return Ok(()), // stale monitor
        };
        self.on_child_down(idx, reason, node).await
    }

    async fn on_child_down(
        &mut self,
        idx: usize,
        reason: Term,
        node: &Node,
    ) -> Result<(), SupervisorHostError> {
        self.children[idx].pid = None;

        let should_restart = self.should_restart(idx, &reason);

        if !should_restart {
            if self.children[idx].spec.restart_type == RestartType::Temporary {
                self.remove_child_at(node, idx).await;
            }
            return Ok(());
        }

        if self.intensity.record_restart() {
            return Err(SupervisorHostError::MaxRestartIntensityExceeded {
                max_restarts: self.intensity.max_restarts(),
                max_seconds: self.intensity.max_seconds(),
            });
        }

        match self.strategy {
            RestartStrategy::OneForOne | RestartStrategy::SimpleOneForOne => {
                self.restart_one(node, idx).await?;
            }
            RestartStrategy::OneForAll => {
                self.restart_all(node, idx).await?;
            }
            RestartStrategy::RestForOne => {
                self.restart_rest_for_one(node, idx).await?;
            }
        }

        Ok(())
    }

    fn should_restart(&self, idx: usize, reason: &Term) -> bool {
        match self.children[idx].spec.restart_type {
            RestartType::Permanent => true,
            RestartType::Temporary => false,
            RestartType::Transient => !is_normal_or_shutdown(reason),
        }
    }

    async fn restart_one(&mut self, node: &Node, idx: usize) -> Result<(), SupervisorHostError> {
        let pid = self.do_start_at(node, idx).await?;
        self.children[idx].pid = Some(pid.clone());
        let ref_ = node
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))
            .await?;
        self.monitor_map.insert(ref_, idx);
        Ok(())
    }

    async fn restart_all(
        &mut self,
        node: &Node,
        _failed_idx: usize,
    ) -> Result<(), SupervisorHostError> {
        // Mirror OTP's terminate_children (supervisor.erl): every child is
        // terminated; temporary children are then dropped from the list (they
        // are NOT restarted), and only non-temporary children survive to the
        // start pass.
        let len = self.children.len();
        for i in (0..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i).await?;
            }
        }
        self.monitor_map.clear();
        self.children
            .retain(|e| e.spec.restart_type != RestartType::Temporary);
        for i in 0..self.children.len() {
            let pid = self.do_start_at(node, i).await?;
            self.children[i].pid = Some(pid.clone());
            let ref_ = node
                .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))
                .await?;
            self.monitor_map.insert(ref_, i);
        }
        Ok(())
    }

    async fn restart_rest_for_one(
        &mut self,
        node: &Node,
        failed_idx: usize,
    ) -> Result<(), SupervisorHostError> {
        // Mirror OTP's terminate_children over the affected suffix: terminate
        // the failed child and every child after it, drop temporary children
        // from the list (terminated but NOT restarted), and restart the
        // non-temporary survivors from `failed_idx` onward. Children before
        // `failed_idx` are untouched, so their monitor_map entries stay valid.
        let len = self.children.len();
        for i in (failed_idx + 1..len).rev() {
            if self.children[i].pid.is_some() {
                self.do_terminate_one(node, i).await?;
            }
            self.drop_monitor_at(node, i).await;
        }

        // Remove temporary children in the affected suffix. Iterate high-to-low
        // so earlier indices are unaffected by each removal; drop the stale
        // monitor_map entry (the child is already terminated above) and shift
        // higher-index map entries down to track the removal.
        for i in (failed_idx..self.children.len()).rev() {
            if self.children[i].spec.restart_type == RestartType::Temporary {
                self.drop_monitor_at(node, i).await;
                self.children.remove(i);
                for v in self.monitor_map.values_mut() {
                    if *v > i {
                        *v -= 1;
                    }
                }
            }
        }

        for i in failed_idx..self.children.len() {
            let pid = self.do_start_at(node, i).await?;
            self.children[i].pid = Some(pid.clone());
            let ref_ = node
                .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid))
                .await?;
            self.monitor_map.insert(ref_, i);
        }
        Ok(())
    }

    async fn do_start_at(&mut self, node: &Node, idx: usize) -> Result<Pid, SupervisorHostError> {
        let id = self.children[idx].spec.id.clone();
        let start_fn = Arc::clone(&self.children[idx].spec.start_fn);
        start_fn(node)
            .await
            .map_err(|e| SupervisorHostError::ChildStartFailed {
                id,
                source: Box::new(e),
            })
    }
}

// ---------------------------------------------------------------------------
// Public snapshot types
// ---------------------------------------------------------------------------

/// A snapshot entry from [`SupervisorHost::which_children`].
#[derive(Debug, Clone)]
pub struct WhichChild {
    /// The child id.
    pub id: Atom,
    /// The current pid, if the child is running.
    pub pid: Option<Pid>,
    /// Whether this is a worker or nested supervisor.
    pub child_type: ChildType,
    /// The restart type.
    pub restart_type: RestartType,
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

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn shutdown_term() -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(b"shutdown").expect("static atom"))
}

fn is_normal_or_shutdown(reason: &Term) -> bool {
    match reason {
        Term::Atom(a) => a.as_str() == "normal" || a.as_str() == "shutdown",
        Term::Tuple(els) if els.len() == 2 => {
            matches!(&els[0], Term::Atom(a) if a.as_str() == "shutdown")
        }
        _ => false,
    }
}
