//! `ProcessTable` -- the in-VM process registry and lifecycle coordinator.
//!
//! Owns all `Process` instances for the current node and coordinates multi-
//! process operations (spawn, exit propagation, link/monitor dispatch). At
//! v0.2, processes run on a single scheduler thread; the table uses a
//! `HashMap` with no concurrency protection. The concurrent multi-pool
//! variant (with `Arc<Mutex<...>>` or a sharded design) lands at v0.3+
//! alongside `dreamvm-distribution`.
//!
//! # Spawn coordination
//!
//! `spawn` allocates a PID, constructs a `Process`, inserts it into the table,
//! and returns the PID. The scheduler (B2) polls the table for `Runnable`
//! processes to run.
//!
//! # Exit propagation
//!
//! `exit_process` performs the full BEAM-faithful exit sequence:
//!
//! 1. Mark the process as `Exiting`.
//! 2. For each linked PID: deliver an exit signal (BEAM semantics per
//!    `SignalDispatch::deliver_exit_signal`).
//! 3. For each monitor-in entry: deliver `{'DOWN', Ref, process, Pid, Reason}`
//!    to the observer's mailbox.
//! 4. Mark the process as `Exited` and remove it from the table.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{Pid, Term};
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};

use crate::pid_gen::PidGenerator;
use crate::process::{Process, ProcessStatus, SpawnOpts};
use crate::signals::{ExitReason, MonitorRef, SignalDispatch};

/// The process registry for a single DREAM node.
///
/// Keyed by the canonical `erly_symbols::Pid` (the globally-unique identifier).
/// The `PidGenerator` issues new PIDs monotonically.
pub struct ProcessTable {
    /// All live processes, keyed by canonical PID.
    processes: HashMap<ErlPid, Process>,
    /// PID generator for this node.
    pid_gen: PidGenerator,
    /// Shared atom table (needed for EXIT/DOWN message construction).
    ///
    /// Held as `Arc<AtomTable>` so the `Scheduler` and `ProcessTable` share
    /// the same atom index space. `AtomTable` uses interior mutability
    /// (`intern(&self)` takes `&self`), so the `Arc` is sufficient without
    /// any additional lock wrapper.
    atom_table: Arc<AtomTable>,
    /// Pending wakeups accumulated by process BIF shims and monitor notifications.
    ///
    /// Both signal-triggered wakeups (exit/DOWN signals from BIF shims) and
    /// message-arrival wakeups share this buffer. The name `pending_signal_wakeups`
    /// was misleading after v0.3 C2 reused it for message wakeups; renamed to
    /// `pending_wakeups` (post-mortem #6).
    ///
    /// Process BIF shims (the `ProcessBifFn` function pointers in
    /// `dreamvm-bif-erlang`) cannot accept a `&mut Vec<ErlPid>` directly
    /// because the `ProcessBifFn` type only carries `(caller, args, table)`.
    /// Instead, shims that produce wakeups push into this buffer.
    /// The interpreter drains it into `ProcessBifCtx::signal_wakeups` after
    /// each process-BIF dispatch (see `dreamvm-interp`'s `CallExt` arm).
    ///
    /// OTP: `erts_proc_notify_new_sig` is called after enqueueing a signal to
    /// wake a Waiting process. We approximate this by stashing the PID here so
    /// the scheduler can call `pool.wake(pid)` at the end of the time-slot.
    pub pending_wakeups: Vec<ErlPid>,

    /// Process alias table.
    ///
    /// Maps an alias `ErlRef` to the owning `ErlPid`. Aliases are created by
    /// `erlang:monitor/3` with the `{alias, ...}` option (OTP 24+). When a
    /// message is sent to an alias ref (via `erlang:send` or `!`), it is
    /// delivered to the corresponding process's mailbox.
    ///
    /// OTP citation: `erts/emulator/beam/erl_proc_sig_queue.c` alias handling;
    /// `ERTS_ML_FLG_SPAWN_LINK` / `alias` flag in `ErtsMonLnkNode`.
    ///
    /// Entries are removed when the alias is explicitly unaliased
    /// (`erlang:unalias/1`) or when the monitor is demonitored with flush.
    pub alias_table: HashMap<ErlRef, ErlPid>,
}

impl ProcessTable {
    /// Create an empty process table with a local PID generator.
    ///
    /// `atom_table` is an `Arc<AtomTable>` shared with the `Scheduler` so
    /// atom indices interned by either party refer to the same underlying
    /// table and compare correctly.
    pub fn new(atom_table: Arc<AtomTable>) -> Self {
        Self {
            processes: HashMap::new(),
            pid_gen: PidGenerator::local(),
            atom_table,
            pending_wakeups: Vec::new(),
            alias_table: HashMap::new(),
        }
    }

    /// Create a table with a custom `PidGenerator` (e.g., for a named node).
    pub fn with_pid_gen(pid_gen: PidGenerator, atom_table: Arc<AtomTable>) -> Self {
        Self {
            processes: HashMap::new(),
            pid_gen,
            atom_table,
            pending_wakeups: Vec::new(),
            alias_table: HashMap::new(),
        }
    }

    /// Drain pending signal wakeups accumulated by BIF shims.
    ///
    /// Called by `dreamvm-interp` after each process-BIF dispatch to merge
    /// shim-produced wakeups into `ProcessBifCtx::signal_wakeups`.
    pub fn take_pending_wakeups(&mut self) -> Vec<ErlPid> {
        std::mem::take(&mut self.pending_wakeups)
    }

    // -----------------------------------------------------------------------
    // Spawn
    // -----------------------------------------------------------------------

    /// Spawn a new process with default options.
    ///
    /// Returns the new process's canonical PID. The process starts in
    /// `Runnable` state (ready for the scheduler to pick up).
    ///
    /// # Spawn steps (BEAM-faithful)
    ///
    /// 1. Issue a new PID from the generator.
    /// 2. Allocate the `Process` struct with empty heap, mailbox, links,
    ///    and monitors.
    /// 3. Insert into the process table.
    /// 4. Set status to `Runnable`.
    ///
    /// OTP citation: `erl_process.c::create_process` -- the PID counter is
    /// incremented, a new PCB is allocated, and the process is enqueued on
    /// the run queue.
    pub fn spawn(&mut self, opts: SpawnOpts) -> ErlPid {
        self.spawn_impl(None, opts, false)
    }

    /// Spawn a new process and atomically link it to `parent`.
    ///
    /// The link is established before either process runs, closing the
    /// spawn-link race that bare `spawn` + `link` has.
    ///
    /// OTP citation: `erlang:spawn_link/1,3` -- internally calls
    /// `erts_internal:create_process` with the `link` flag set so the link
    /// is established atomically at PCB creation time.
    pub fn spawn_link(&mut self, parent_pid: &ErlPid, opts: SpawnOpts) -> Option<ErlPid> {
        if !self.processes.contains_key(parent_pid) {
            return None;
        }
        let child_pid = self.spawn_impl(Some(parent_pid.clone()), opts, true);
        Some(child_pid)
    }

    /// Internal spawn: issues PID, creates process, optionally links to parent.
    fn spawn_impl(
        &mut self,
        parent: Option<ErlPid>,
        opts: SpawnOpts,
        link_to_parent: bool,
    ) -> ErlPid {
        let erl_pid = self.pid_gen.next();
        let pid = Pid::new(erl_pid.clone());
        let mut process = Process::new(pid, opts);
        process.parent = parent.clone();
        process.status = ProcessStatus::Runnable;

        if link_to_parent && let Some(ref p_pid) = parent {
            // Add the link from child to parent before inserting.
            process.links.insert(p_pid.clone());
        }

        self.processes.insert(erl_pid.clone(), process);

        // Link the parent to the child (back-link).
        // v0.2 invariant: ProcessTable mutation is single-threaded; the
        // two-step link establishment (child.links first, then parent.links)
        // is atomic from the caller's perspective. v0.3 multi-thread access
        // must wrap both steps in a single critical section.
        if link_to_parent
            && let Some(ref p_pid) = parent
            && let Some(parent_proc) = self.processes.get_mut(p_pid)
        {
            parent_proc.links.insert(erl_pid.clone());
        }

        erl_pid
    }

    // -----------------------------------------------------------------------
    // Process table access
    // -----------------------------------------------------------------------

    /// Look up a process by PID.
    pub fn get(&self, pid: &ErlPid) -> Option<&Process> {
        self.processes.get(pid)
    }

    /// Mutable lookup.
    pub fn get_mut(&mut self, pid: &ErlPid) -> Option<&mut Process> {
        self.processes.get_mut(pid)
    }

    /// Whether a PID is registered in the table.
    pub fn contains(&self, pid: &ErlPid) -> bool {
        self.processes.contains_key(pid)
    }

    /// Number of live processes.
    pub fn len(&self) -> usize {
        self.processes.len()
    }

    /// Iterate the PIDs currently registered in the table.
    ///
    /// Used by the scheduler's spawn-intent polling: after each slot the
    /// scheduler walks the table for PIDs that carry a `spawn_intent` and
    /// don't yet have a Task in the pool, and creates a Task for each.
    pub fn iter_pids(&self) -> impl Iterator<Item = ErlPid> + '_ {
        self.processes.keys().cloned()
    }

    /// Returns `true` if the table is empty.
    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Enqueue a message into the target process's mailbox.
    ///
    /// Returns `false` if the target PID is not in the table (process has
    /// already exited; the message is silently dropped per BEAM semantics --
    /// `!` on a dead pid is not an error).
    ///
    /// Does NOT change the process status. Wakeup (re-enqueueing into the
    /// scheduler run queue) is the scheduler's responsibility: the scheduler
    /// inspects `ctx.wakeups` after each slot and calls `pool.wake` for any
    /// `Waiting` process that has a pending message. This keeps `ProcessTable`
    /// free of scheduler coupling.
    pub fn send(&mut self, target: &ErlPid, msg: Term) -> bool {
        if let Some(proc) = self.processes.get_mut(target) {
            proc.mailbox.push(msg);
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    /// Establish a bidirectional link between two processes.
    ///
    /// Returns `false` if either PID is not in the table.
    pub fn link(&mut self, a: &ErlPid, b: &ErlPid) -> bool {
        // Both must exist.
        if !self.processes.contains_key(a) || !self.processes.contains_key(b) {
            return false;
        }
        let a_pid = a.clone();
        let b_pid = b.clone();
        // Self-link: no-op.
        if a_pid == b_pid {
            return true;
        }
        // SAFETY: two distinct keys in the same HashMap -- use the separate
        // remove + reinsert pattern to avoid double-borrow. At v0.2 this is
        // correct; v0.3 sharding may revisit this approach.
        if let Some(mut proc_a) = self.processes.remove(&a_pid) {
            if let Some(proc_b) = self.processes.get_mut(&b_pid) {
                proc_a.links.insert(b_pid.clone());
                proc_b.links.insert(a_pid.clone());
            }
            self.processes.insert(a_pid, proc_a);
        }
        true
    }

    /// Remove the bidirectional link between two processes.
    ///
    /// Idempotent: if the processes are not linked, this is a no-op.
    pub fn unlink(&mut self, a: &ErlPid, b: &ErlPid) -> bool {
        if !self.processes.contains_key(a) || !self.processes.contains_key(b) {
            return false;
        }
        let a_pid = a.clone();
        let b_pid = b.clone();
        if let Some(mut proc_a) = self.processes.remove(&a_pid) {
            if let Some(proc_b) = self.processes.get_mut(&b_pid) {
                proc_a.links.remove(&b_pid);
                proc_b.links.remove(&a_pid);
            }
            self.processes.insert(a_pid, proc_a);
        }
        true
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    /// Place a monitor from `observer_pid` onto `target_pid`.
    ///
    /// Returns `None` if either PID is not in the table.
    pub fn monitor(
        &mut self,
        observer_pid: &ErlPid,
        target_pid: &ErlPid,
        monitor_ref: ErlRef,
    ) -> Option<MonitorRef> {
        if !self.processes.contains_key(observer_pid) || !self.processes.contains_key(target_pid) {
            return None;
        }
        let obs_pid = observer_pid.clone();
        let tgt_pid = target_pid.clone();
        let mref = monitor_ref.clone();

        if let Some(mut observer) = self.processes.remove(&obs_pid) {
            if let Some(target) = self.processes.get_mut(&tgt_pid) {
                let result = SignalDispatch::monitor(&mut observer, target, mref);
                self.processes.insert(obs_pid, observer);
                return Some(result);
            }
            self.processes.insert(obs_pid, observer);
        }
        None
    }

    /// Cancel a monitor from `observer_pid`.
    ///
    /// Returns `false` if either PID is not in the table. `flush` removes any
    /// pending DOWN from the observer's mailbox.
    pub fn demonitor(
        &mut self,
        observer_pid: &ErlPid,
        target_pid: &ErlPid,
        mref: &MonitorRef,
        flush: bool,
    ) -> bool {
        if !self.processes.contains_key(observer_pid) || !self.processes.contains_key(target_pid) {
            return false;
        }
        let obs_pid = observer_pid.clone();
        let tgt_pid = target_pid.clone();

        if let Some(mut observer) = self.processes.remove(&obs_pid) {
            if let Some(target) = self.processes.get_mut(&tgt_pid) {
                SignalDispatch::demonitor(&mut observer, target, mref, flush);
                self.processes.insert(obs_pid, observer);
                return true;
            }
            self.processes.insert(obs_pid, observer);
        }
        false
    }

    // -----------------------------------------------------------------------
    // Exit
    // -----------------------------------------------------------------------

    /// Exit a process: send the exit signal to `pid`, propagate to links,
    /// deliver DOWN to monitors, and remove from the table.
    ///
    /// This implements the BEAM-faithful exit sequence:
    ///
    /// 1. Mark the process `Exiting`.
    /// 2. Propagate exit signal along all links (BEAM semantics via
    ///    `deliver_exit_signal`).
    /// 3. Deliver `{'DOWN', Ref, process, Pid, Reason}` to each monitor-in
    ///    observer.
    /// 4. Remove the process from the table (set to `Exited`, then drop).
    ///
    /// OTP citation: `erl_process.c::erts_continue_exit_process` -- the exit
    /// sequence walks the link set and monitor table in order.
    pub fn exit_process(&mut self, pid: &ErlPid, reason: ExitReason) {
        // Collect links and monitors before mutating other processes.
        let (links, monitors_in, exit_pid_term, is_normal) = {
            let proc = match self.processes.get_mut(pid) {
                Some(p) => p,
                None => return, // already gone
            };
            proc.status = ProcessStatus::Exiting(reason.as_exit_status());
            let links: Vec<ErlPid> = proc.links.iter().cloned().collect();
            // monitors_in is keyed by ref (value = observer PID).
            let monitors_in: Vec<(ErlRef, ErlPid)> = proc
                .monitors_in
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let exit_pid_term = proc.pid.clone();
            let is_normal = reason.is_normal();
            (links, monitors_in, exit_pid_term, is_normal)
        };

        // Propagate exit signal to each linked process.
        //
        // Linked processes that were Waiting (parked on receive) are flipped
        // to Runnable by `deliver_exit_signal`, but the scheduler still needs
        // a `pool.wake(pid)` to re-enqueue them on the run queue. Push their
        // PIDs into `pending_signal_wakeups` -- the scheduler drains it at the
        // top of the next `run_one` slot via `drain_table_signal_wakeups`.
        //
        // OTP citation: `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`
        // wakes a Waiting process when a new signal lands in its outer queue.
        // Without this wakeup, a trap_exit supervisor parked in its
        // gen_server receive loop never observes the EXIT signal from a
        // crashing linked worker. (G1f bug: `exit_process` woke monitor
        // observers but not link recipients.)
        for link_pid in &links {
            if let Some(linked_proc) = self.processes.get_mut(link_pid) {
                let signal_reason = if is_normal {
                    ExitReason::Normal
                } else {
                    reason.term_clone(&self.atom_table).into()
                };
                let was_waiting = linked_proc.status == ProcessStatus::Waiting;
                let died = SignalDispatch::deliver_exit_signal(
                    linked_proc,
                    &exit_pid_term,
                    signal_reason,
                    &self.atom_table,
                );
                // Wake the linked process if it transitioned Waiting -> Runnable
                // (either because trap_exit converted the signal to a mailbox
                // message, or because the linked proc is now itself Exiting and
                // needs to drain). `deliver_exit_signal` already flipped the
                // status; we just have to enqueue the PID for `pool.wake`.
                if was_waiting && !died {
                    // Trap_exit converted the signal to a message; wake to receive.
                    self.pending_signal_wakeups.push(link_pid.clone());
                } else if died {
                    // Linked proc is now Exiting. It needs to be re-scheduled
                    // so the scheduler can observe the exit and drive its own
                    // exit_process pass (cascading link/monitor propagation).
                    self.pending_signal_wakeups.push(link_pid.clone());
                }
            }
        }

        // Deliver DOWN messages to monitors-in (observers of this process).
        // Observers that were Waiting must be re-enqueued; push them into
        // pending_wakeups so the scheduler can call pool.wake after
        // this call returns.
        let reason_term = reason.term_clone(&self.atom_table);
        for (monitor_ref, observer_pid) in &monitors_in {
            if let Some(observer_proc) = self.processes.get_mut(observer_pid) {
                let down = crate::signal_queue::down_message(
                    monitor_ref,
                    &exit_pid_term,
                    reason_term.clone(),
                    &self.atom_table,
                );
                observer_proc.mailbox.push(down);
                if observer_proc.status == ProcessStatus::Waiting {
                    observer_proc.status = ProcessStatus::Runnable;
                    self.pending_wakeups.push(observer_pid.clone());
                }
            }
        }

        // Remove the process from the table.
        if let Some(proc) = self.processes.get_mut(pid) {
            proc.status = ProcessStatus::Exited;
        }
        self.processes.remove(pid);
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    /// Hibernate a process: GC the heap to minimum, set status to Hibernated.
    ///
    /// Returns `false` if the PID is not in the table.
    pub fn hibernate(&mut self, pid: &ErlPid) -> bool {
        if let Some(proc) = self.processes.get_mut(pid) {
            SignalDispatch::hibernate(proc);
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// ExitReason From<Term> helper for the signal propagation path
// ---------------------------------------------------------------------------

impl From<Term> for ExitReason {
    /// Wrap an arbitrary term as an abnormal exit reason.
    fn from(t: Term) -> Self {
        ExitReason::Abnormal(t)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_mailbox::RecvResult;
    use dreamvm_term::{Repr, Term};
    use erly_symbols::Atom;

    fn table() -> ProcessTable {
        ProcessTable::new(Arc::new(AtomTable::default()))
    }

    fn make_ref(n: u32) -> ErlRef {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static atom is valid");
        ErlRef::new(node, 0, &[n]).expect("valid ref")
    }

    // -----------------------------------------------------------------------
    // Spawn
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_creates_runnable_process() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).expect("process must be in table");
        assert_eq!(proc.status, ProcessStatus::Runnable);
    }

    #[test]
    fn spawn_assigns_unique_pids() {
        let mut t = table();
        let p1 = t.spawn(SpawnOpts::default());
        let p2 = t.spawn(SpawnOpts::default());
        assert_ne!(p1, p2, "two spawns must produce distinct PIDs");
    }

    #[test]
    fn spawned_process_has_empty_mailbox() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).unwrap();
        assert!(proc.mailbox.is_empty());
    }

    #[test]
    fn spawned_process_has_empty_link_set() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let proc = t.get(&pid).unwrap();
        assert!(proc.links.is_empty());
    }

    #[test]
    fn spawn_link_creates_bidirectional_link() {
        let mut t = table();
        let parent = t.spawn(SpawnOpts::default());
        let child = t.spawn_link(&parent, SpawnOpts::default()).unwrap();

        let parent_proc = t.get(&parent).unwrap();
        let child_proc = t.get(&child).unwrap();

        assert!(
            parent_proc.links.contains(&child),
            "parent must link to child"
        );
        assert!(
            child_proc.links.contains(&parent),
            "child must link to parent"
        );
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    #[test]
    fn send_enqueues_message() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        let ok = t.send(&pid, Term::from(42i64));
        assert!(ok);
        let proc = t.get(&pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1);
    }

    #[test]
    fn send_to_dead_pid_returns_false() {
        let mut t = table();
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let ghost = ErlPid::new(node, 9999, 9999, 0);
        let ok = t.send(&ghost, Term::from(1i64));
        assert!(!ok, "send to dead PID must return false");
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    #[test]
    fn table_link_is_bidirectional() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        assert!(t.get(&a).unwrap().links.contains(&b));
        assert!(t.get(&b).unwrap().links.contains(&a));
    }

    #[test]
    fn table_unlink_removes_both_sides() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.unlink(&a, &b);
        assert!(t.get(&a).unwrap().links.is_empty());
        assert!(t.get(&b).unwrap().links.is_empty());
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    #[test]
    fn table_monitor_records_in_both_tables() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = make_ref(1);
        let mref = t.monitor(&observer, &target, r.clone()).unwrap();

        assert!(
            t.get(&observer)
                .unwrap()
                .monitors_out
                .contains_key(mref.inner())
        );
        // monitors_in is keyed by ref; verify the ref is recorded.
        assert!(t.get(&target).unwrap().monitors_in.contains_key(&r));
    }

    #[test]
    fn table_demonitor_clears_tables() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = make_ref(2);
        let mref = t.monitor(&observer, &target, r.clone()).unwrap();
        t.demonitor(&observer, &target, &mref, false);

        assert!(t.get(&observer).unwrap().monitors_out.is_empty());
        // monitors_in is keyed by ref; verify the ref was removed.
        assert!(!t.get(&target).unwrap().monitors_in.contains_key(&r));
    }

    // -----------------------------------------------------------------------
    // Exit propagation
    // -----------------------------------------------------------------------

    #[test]
    fn exit_removes_process_from_table() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.exit_process(&pid, ExitReason::Normal);
        assert!(
            !t.contains(&pid),
            "exited process must be removed from table"
        );
    }

    #[test]
    fn normal_exit_does_not_kill_linked_non_trapping_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.exit_process(&a, ExitReason::Normal);

        // b must still be alive (normal exit is silently consumed when trap_exit=false)
        assert!(
            t.contains(&b),
            "normal exit must not kill linked non-trapping process"
        );
        let b_proc = t.get(&b).unwrap();
        assert_eq!(b_proc.status, ProcessStatus::Runnable);
    }

    #[test]
    fn abnormal_exit_kills_linked_non_trapping_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        t.exit_process(&a, ExitReason::Abnormal(Term::from(42i64)));

        // b was linked and is not trapping exits -> b dies too.
        // Since exit_process removes the exited process and delivers signals
        // synchronously: b's status should be Exiting.
        let b_proc = t.get(&b).unwrap();
        assert!(
            matches!(b_proc.status, ProcessStatus::Exiting(_)),
            "abnormal exit must kill linked non-trapping process"
        );
    }

    #[test]
    fn abnormal_exit_delivers_exit_message_to_trapping_linked_process() {
        let mut t = table();
        let a = t.spawn(SpawnOpts::default());
        let b = t.spawn(SpawnOpts::default());
        t.link(&a, &b);
        // Enable trap_exit on b.
        t.get_mut(&b).unwrap().flags.trap_exit = true;

        t.exit_process(&a, ExitReason::Abnormal(Term::from(99i64)));

        let b_proc = t.get(&b).unwrap();
        assert_eq!(
            b_proc.mailbox.len(),
            1,
            "trap_exit process must receive EXIT message"
        );
        assert_eq!(
            b_proc.status,
            ProcessStatus::Runnable,
            "trap_exit process must stay alive"
        );
    }

    #[test]
    fn exit_delivers_down_to_monitor_observer() {
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = make_ref(20);
        t.monitor(&observer, &target, r);

        t.exit_process(&target, ExitReason::Normal);

        {
            let obs_proc = t.get(&observer).unwrap();
            assert_eq!(
                obs_proc.mailbox.len(),
                1,
                "observer must receive DOWN message"
            );
        }

        // Verify the DOWN message shape by scanning the mailbox directly.
        let obs_proc = t.get_mut(&observer).unwrap();
        let result = obs_proc
            .mailbox
            .try_receive(|term| matches!(&term.0, Repr::Tuple(elems) if elems.len() == 5));
        assert!(
            matches!(result, RecvResult::Consumed(_)),
            "DOWN must be a 5-tuple"
        );
    }

    #[test]
    fn exit_does_not_kill_monitor_target_when_observer_exits() {
        // Monitors are unidirectional: the target is NOT affected when the
        // observer exits (only the observer receives DOWN on the target's exit).
        let mut t = table();
        let observer = t.spawn(SpawnOpts::default());
        let target = t.spawn(SpawnOpts::default());
        let r = make_ref(30);
        t.monitor(&observer, &target, r);

        // Observer exits: target should be unaffected.
        t.exit_process(&observer, ExitReason::Abnormal(Term::from(1i64)));

        assert!(t.contains(&target), "target must survive observer's exit");
        let tgt = t.get(&target).unwrap();
        assert_eq!(tgt.mailbox.len(), 0, "target must receive no messages");
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    #[test]
    fn table_hibernate_sets_status_hibernated() {
        let mut t = table();
        let pid = t.spawn(SpawnOpts::default());
        t.hibernate(&pid);
        assert_eq!(t.get(&pid).unwrap().status, ProcessStatus::Hibernated);
    }

    #[test]
    fn hibernate_on_dead_pid_returns_false() {
        let mut t = table();
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let ghost = ErlPid::new(node, 9999, 9999, 0);
        assert!(!t.hibernate(&ghost));
    }
}
