//! Signal dispatch: link/monitor/exit signal handling.
//!
//! This module implements the BEAM-faithful exit signal and DOWN message
//! delivery semantics. At v0.2, signal dispatch is synchronous (applied
//! immediately at the call site). The full OTP signal queue (a separate
//! FIFO drained at receive boundaries with preemption semantics from
//! `erl_proc_sig_queue.c::handle_exit_signal`) is deferred to v0.3+
//! when the scheduler infrastructure can drive the drain loop.
//!
//! # BEAM-compat citation
//!
//! EXIT message shape: `{'EXIT', From, Reason}` -- `erl_proc_sig_queue.c:1762`:
//! ```c
//! s_message = TUPLE3(hp, am_EXIT, s_from, s_reason);
//! ```
//!
//! DOWN message shape: `{'DOWN', Ref, process, From, Reason}` -- line 1767:
//! ```c
//! s_message = TUPLE5(hp, am_DOWN, s_ref, from_type, s_from, s_reason);
//! ```
//!
//! trap_exit flag: `erl_process.h:1643`:
//! ```c
//! #define F_TRAP_EXIT (1 << 22) /* Trapping exit */
//! ```
//!
//! Normal exit propagation rule (from `handle_exit_signal`, line 4741):
//! - If reason == normal AND target is NOT trap_exit: signal is silently
//!   consumed (the linked process does NOT die and does NOT receive a message).
//! - If reason == normal AND target IS trap_exit: signal becomes
//!   `{'EXIT', From, normal}` in the mailbox.
//! - If reason != normal AND target is NOT trap_exit: target dies with same reason.
//! - If reason != normal AND target IS trap_exit: signal becomes
//!   `{'EXIT', From, Reason}` in the mailbox.
//!
//! `kill` reason is special: it bypasses trap_exit and cannot be caught.
//! The receiving process exits with reason `killed` (not `kill`). This is
//! implemented faithfully here.

use std::sync::OnceLock;

use dreamvm_atom_table::AtomTable;
use dreamvm_gc::ForceCloseResourceDropHook;
use dreamvm_mailbox::Mailbox;
use dreamvm_term::{AtomIndex, Pid, Ref, Repr, Term};
use erly_symbols::Ref as ErlRef;

use crate::process::{ExitStatusReason, Process, ProcessStatus};

// ---------------------------------------------------------------------------
// ExitReason
// ---------------------------------------------------------------------------

/// The reason a process exited or is being signalled to exit.
///
/// Wraps a `Term` but adds the sentinel cases needed for BEAM signal routing.
/// The `Kill` variant bypasses `trap_exit` and converts to `killed` in the
/// receiving process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitReason {
    /// Normal exit (`reason = normal`).
    ///
    /// A normal exit from a linked process only delivers an `{'EXIT', From,
    /// normal}` message if the receiving process has `trap_exit = true`.
    /// Otherwise it is silently consumed.
    Normal,

    /// Abnormal exit with an arbitrary reason term.
    ///
    /// Propagates to linked processes; bypassed by `trap_exit`.
    Abnormal(Term),

    /// The `kill` signal -- bypasses `trap_exit` entirely.
    ///
    /// The recipient dies with reason `killed` (not `kill`). BEAM semantics:
    /// a process cannot catch a `kill` exit signal even with `trap_exit = true`.
    Kill,
}

impl ExitReason {
    /// Returns `true` if this is a `Normal` exit.
    pub fn is_normal(&self) -> bool {
        matches!(self, ExitReason::Normal)
    }

    /// Returns `true` if this is a `Kill` signal.
    pub fn is_kill(&self) -> bool {
        matches!(self, ExitReason::Kill)
    }

    /// The term to put in the `{'EXIT', From, Reason}` or `{'DOWN', ...}`
    /// message. `Kill` delivers as the atom `killed`; `Normal` delivers as
    /// the atom `normal`.
    pub fn into_term(self, atom_table: &AtomTable) -> Term {
        match self {
            ExitReason::Normal => {
                let idx = atom_table
                    .intern("normal")
                    .expect("atom table cap exceeded");
                Term(Repr::Atom(idx))
            }
            ExitReason::Kill => {
                let idx = atom_table
                    .intern("killed")
                    .expect("atom table cap exceeded");
                Term(Repr::Atom(idx))
            }
            ExitReason::Abnormal(t) => t,
        }
    }

    /// Clone the reason term without consuming `self`.
    pub fn term_clone(&self, atom_table: &AtomTable) -> Term {
        match self {
            ExitReason::Normal => {
                let idx = atom_table
                    .intern("normal")
                    .expect("atom table cap exceeded");
                Term(Repr::Atom(idx))
            }
            ExitReason::Kill => {
                let idx = atom_table
                    .intern("killed")
                    .expect("atom table cap exceeded");
                Term(Repr::Atom(idx))
            }
            ExitReason::Abnormal(t) => t.clone(),
        }
    }

    /// The reason as it should be recorded on the dying process's status.
    ///
    /// `Kill` becomes `killed` for the purposes of the status record (so
    /// monitors observe `killed`, not `kill`).
    pub fn as_exit_status(&self) -> ExitStatusReason {
        ExitStatusReason {
            is_normal: self.is_normal(),
        }
    }
}

// ---------------------------------------------------------------------------
// MonitorRef
// ---------------------------------------------------------------------------

/// A handle representing an active monitor.
///
/// Returned by `SignalDispatch::monitor`; used by `SignalDispatch::demonitor`.
/// Wraps the `erly_symbols::Ref` that identifies the monitor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MonitorRef(pub ErlRef);

impl MonitorRef {
    /// The inner `erly_symbols::Ref`.
    pub fn inner(&self) -> &ErlRef {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// Signal construction helpers
// ---------------------------------------------------------------------------

/// Build an `{'EXIT', From, Reason}` term for the mailbox.
///
/// OTP: `erl_proc_sig_queue.c:1762`:
/// `s_message = TUPLE3(hp, am_EXIT, s_from, s_reason);`
fn exit_message(from_pid: &Pid, reason: Term, atom_table: &AtomTable) -> Term {
    let exit_atom_idx = atom_table.intern("EXIT").expect("atom table cap exceeded");
    Term(Repr::Tuple(vec![
        Term(Repr::Atom(exit_atom_idx)),
        Term(Repr::Pid(from_pid.clone())),
        reason,
    ]))
}

// ---------------------------------------------------------------------------
// SignalDispatch
// ---------------------------------------------------------------------------

/// Synchronous signal dispatch operations.
///
/// At v0.2, signal dispatch is synchronous: operations apply immediately
/// to the affected `Process` structs rather than queuing signals for later
/// delivery. The `ProcessTable` in `table.rs` drives the multi-process
/// operations (spawn, link, exit propagation) by holding all process structs
/// together.
///
/// The methods here are free functions that operate on `Process` references
/// directly, making them testable without a full process table.
pub struct SignalDispatch;

impl SignalDispatch {
    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    /// Establish a bidirectional link between two processes.
    ///
    /// BEAM semantics:
    /// - Self-link is a no-op (a process cannot link to itself).
    /// - Double-link is idempotent (linking the same two processes twice
    ///   produces one entry, not two).
    ///
    /// OTP citation: `erl_process.c::erts_link_create` -- the link is recorded
    /// on both sides atomically. At v0.2 (no concurrency between processes)
    /// we insert into both link sets directly.
    pub fn link(a: &mut Process, b: &mut Process) {
        let a_pid = a.canonical_pid().clone();
        let b_pid = b.canonical_pid().clone();
        // Self-link: no-op.
        if a_pid == b_pid {
            return;
        }
        // Idempotent insertion.
        a.links.insert(b_pid.clone());
        b.links.insert(a_pid);
    }

    /// Remove the link between two processes.
    ///
    /// Idempotent: calling `unlink` on processes that are not linked is safe.
    ///
    /// OTP citation: `erl_process.c::erts_link_tree_delete` -- both sides'
    /// link trees are updated atomically.
    pub fn unlink(a: &mut Process, b: &mut Process) {
        let a_pid = a.canonical_pid().clone();
        let b_pid = b.canonical_pid().clone();
        a.links.remove(&b_pid);
        b.links.remove(&a_pid);
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    /// Place a monitor from `observer` onto `target`.
    ///
    /// Returns a `MonitorRef` that the caller uses with `demonitor`.
    /// `monitor_ref` is the `erly_symbols::Ref` the caller has already
    /// generated (the BIF layer generates the ref and passes it here).
    ///
    /// BEAM semantics:
    /// - Monitors are unidirectional: only the observer receives a DOWN.
    ///   The target records that it is being monitored (so it can deliver
    ///   DOWN on exit) but is not affected by the observer's death.
    ///
    /// OTP citation: `erl_process.c::erts_monitor_create` -- the monitor ref
    /// is added to both the observer's and the target's monitor tables.
    pub fn monitor(
        observer: &mut Process,
        target: &mut Process,
        monitor_ref: ErlRef,
    ) -> MonitorRef {
        let target_pid = target.canonical_pid().clone();
        let observer_pid = observer.canonical_pid().clone();
        // Observer records: ref -> target pid.
        observer
            .monitors_out
            .insert(monitor_ref.clone(), target_pid);
        // Target records: ref -> observer pid (keyed by ref so the same
        // observer may hold multiple monitors on this process simultaneously).
        target.monitors_in.insert(monitor_ref.clone(), observer_pid);
        MonitorRef(monitor_ref)
    }

    /// Cancel a monitor from `observer` using the given `MonitorRef`.
    ///
    /// Idempotent: cancelling a ref that is not in the table is a no-op.
    /// The target process's `monitors_in` entry is removed.
    ///
    /// If `flush = true`, removes any pending `{'DOWN', Ref, ...}` message
    /// from the observer's mailbox matching the cancelled ref.
    ///
    /// OTP citation: `demonitor/1,2` BIF -- removes the monitor from both
    /// sides' tables. With `flush`, scans the mailbox for any already-queued
    /// DOWN and removes it.
    pub fn demonitor(observer: &mut Process, target: &mut Process, mref: &MonitorRef, flush: bool) {
        let monitor_ref = &mref.0;
        // Remove from observer's out-table.
        if observer.monitors_out.remove(monitor_ref).is_some() {
            // Remove the corresponding monitors_in entry from target (keyed by ref).
            target.monitors_in.remove(monitor_ref);
        }

        if flush {
            // Remove any pending DOWN message for this ref from the observer's
            // mailbox. The mailbox scan iterates until it finds (and removes)
            // the first matching DOWN tuple.
            //
            // OTP: demonitor(Ref, [flush]) scans the message queue and
            // discards any `{'DOWN', Ref, process, _, _}` messages already
            // delivered. Since we are synchronous at v0.2, a DOWN can only
            // be in the mailbox if this demonitor raced with an already-
            // delivered signal -- which cannot happen at v0.2. The flush
            // scan is included for API completeness and future v0.3 compat.
            flush_down_message(&mut observer.mailbox, monitor_ref);
        }
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Enqueue a message into `target`'s mailbox.
    ///
    /// The message is deep-cloned if necessary; at v0.2 `Term` is an owned
    /// tree so the clone is implicit (the caller moves or clones the `Term`).
    /// Cross-process memory isolation is maintained by the Rust ownership model.
    pub fn send(target: &mut Process, msg: Term) {
        target.mailbox.push(msg);
    }

    // -----------------------------------------------------------------------
    // Exit signal delivery to a single process
    // -----------------------------------------------------------------------

    /// Deliver an exit signal to `target` from `from_pid`.
    ///
    /// Applies BEAM-faithful signal routing:
    ///
    /// | reason   | trap_exit | outcome                                  |
    /// |----------|-----------|------------------------------------------|
    /// | normal   | false     | silently consumed (no effect)            |
    /// | normal   | true      | `{'EXIT', From, normal}` into mailbox    |
    /// | kill     | any       | process dies with reason `killed`        |
    /// | abnormal | false     | process transitions to `Exiting(reason)` |
    /// | abnormal | true      | `{'EXIT', From, Reason}` into mailbox    |
    ///
    /// OTP citation: `erl_proc_sig_queue.c::handle_exit_signal` (line 4633);
    /// specifically the `trap_exit` check at line 4741.
    ///
    /// Returns `true` if the process is now dying (status set to `Exiting`);
    /// `false` if the signal was absorbed (normal/silenced or mailbox delivery).
    pub fn deliver_exit_signal(
        target: &mut Process,
        from_pid: &Pid,
        reason: ExitReason,
        atom_table: &AtomTable,
    ) -> bool {
        // kill bypasses trap_exit entirely.
        if reason.is_kill() {
            target.status = ProcessStatus::Exiting(ExitStatusReason { is_normal: false });
            return true;
        }

        // Normal exit: silently consumed unless trap_exit is set.
        if reason.is_normal() {
            if target.flags.trap_exit {
                let reason_term = reason.term_clone(atom_table);
                let msg = exit_message(from_pid, reason_term, atom_table);
                target.mailbox.push(msg);
                // Waiting process wakes up to receive the message.
                if target.status == ProcessStatus::Waiting {
                    target.status = ProcessStatus::Runnable;
                }
            }
            // trap_exit = false: silently consumed; process continues.
            return false;
        }

        // Abnormal exit.
        if target.flags.trap_exit {
            // Convert to a message.
            let reason_term = reason.term_clone(atom_table);
            let msg = exit_message(from_pid, reason_term, atom_table);
            target.mailbox.push(msg);
            if target.status == ProcessStatus::Waiting {
                target.status = ProcessStatus::Runnable;
            }
            false
        } else {
            // Non-trapping process dies.
            target.status = ProcessStatus::Exiting(reason.as_exit_status());
            true
        }
    }

    // -----------------------------------------------------------------------
    // process_flag
    // -----------------------------------------------------------------------

    /// Toggle the `trap_exit` flag.
    ///
    /// Returns the previous value of the flag.
    pub fn process_flag_trap_exit(process: &mut Process, value: bool) -> bool {
        let prev = process.flags.trap_exit;
        process.flags.trap_exit = value;
        prev
    }

    /// Set `min_heap_size`.
    ///
    /// Returns the previous value.
    pub fn process_flag_min_heap_size(process: &mut Process, size: usize) -> usize {
        let prev = process.flags.min_heap_size;
        process.flags.min_heap_size = size;
        prev
    }

    /// Set `priority`.
    ///
    /// Returns the previous priority. At v0.2 this has no scheduling effect.
    pub fn process_flag_priority(
        process: &mut Process,
        prio: crate::process::ProcessPriority,
    ) -> crate::process::ProcessPriority {
        let prev = process.flags.priority;
        process.flags.priority = prio;
        prev
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    /// Hibernate the process.
    ///
    /// Runs a full GC on the heap (to minimum footprint) and sets status to
    /// `Hibernated`. The process will be woken (status -> `Runnable`) when
    /// a message arrives. The MFA to resume at is a scheduler concern (B2).
    ///
    /// ## GC roots: resume args must be passed in
    ///
    /// OTP `garbage_collect_hibernate` (`erl_gc.c:1019`) calls
    /// `full_sweep_heaps(p, ..., p->arg_reg, p->arity)`: the resume MFA's
    /// argument registers are live roots during the hibernate GC. Omitting
    /// them causes the GC to collect the resume args, corrupting the resume
    /// context.
    ///
    /// The caller (the BIF dispatch path, or the scheduler at B2) must
    /// extract the three argument terms from the interpreter's X-registers
    /// (`arg_reg[0]` = Module, `arg_reg[1]` = Function, `arg_reg[2]` =
    /// Args) and pass them here as `resume_args`. Callsites without a real
    /// resume context (e.g. unit tests exercising the GC-shrink behaviour)
    /// may pass `&[]`.
    ///
    /// OTP citation: `erlang:hibernate/3` -- `erts_hibernate` in
    /// `erl_process.c` routes through `garbage_collect_hibernate` which runs
    /// a full sweep (`erl_gc.c:1019`), then deschedules the process.
    ///
    /// DREAM: we run `ProcessHeap::hibernate` (which is the full-GC +
    /// shrink path) and set status to `Hibernated`.
    pub fn hibernate(process: &mut Process, resume_args: &[Term]) {
        // Pass resume_args as GC roots so the three argument terms
        // (Module, Function, Args) allocated on the heap survive the
        // full-sweep GC.  Without this, any heap-allocated arg terms
        // (atoms, lists, tuples) would be collected and the resume context
        // would be corrupted -- the latent bug identified in the B2 review.
        //
        // Hook: ForceCloseResourceDropHook -- wired at B2 (dreamvm-rust-process).
        // Calls `ResourceRef::close()` on any `Repr::Resource` term NOT
        // reachable from resume_args (i.e. resources not needed for the
        // resume call) during hibernate's full-sweep GC. Replaces
        // NoopResourceDropHook (P1 post-mortem #5 / #9).
        let hook = ForceCloseResourceDropHook;
        process.heap.hibernate(resume_args, Some(&hook));
        process.status = ProcessStatus::Hibernated;
    }
}

// ---------------------------------------------------------------------------
// Mailbox flush helper
// ---------------------------------------------------------------------------

/// Remove the first `{'DOWN', Ref, process, _, _}` message from a mailbox
/// where the ref matches `target_ref`.
///
/// Used by `demonitor(Ref, [flush])`.
fn flush_down_message(mailbox: &mut Mailbox, target_ref: &ErlRef) {
    // Scan the entire mailbox (save-pointer bypass via a full scan).
    // `Mailbox::drain` takes ownership; swap with a fresh mailbox, drain,
    // filter, and re-push into the original.
    let target_down = Ref::new(target_ref.clone());
    let mut found = false;
    // Take the mailbox contents by swapping with an empty one.
    let old_mailbox = std::mem::replace(mailbox, Mailbox::new());
    for msg in old_mailbox.drain() {
        if !found && is_down_for_ref(&msg, &target_down) {
            // Drop the first matching DOWN message.
            found = true;
            continue;
        }
        mailbox.push(msg);
    }
}

/// Cached `AtomIndex` for the atom `"DOWN"`.
///
/// # v0.2 design note (option b)
///
/// `is_down_for_ref` has no `&AtomTable` parameter, and adding one to the
/// public `SignalDispatch::demonitor` signature would be an API-invasive
/// change (option a). Instead we cache the `AtomIndex` on first use by
/// interning `"DOWN"` in a throw-away table.
///
/// This is safe because `AtomIndex` equality is defined on the canonical
/// `erly_symbols::Atom`, not on the packed bits (table index, generation).
/// Any two `AtomTable` instances that intern `"DOWN"` produce `AtomIndex`
/// values that compare equal, so the cached index correctly identifies
/// `"DOWN"` atoms in messages built by any live table in the process.
///
/// Migration path: when the v0.3 signal queue lands and `flush_down_message`
/// gains a `&AtomTable` parameter as part of option (a), this static can be
/// removed and replaced with a direct `atom_table.intern("DOWN")` call.
static DOWN_ATOM_IDX: OnceLock<AtomIndex> = OnceLock::new();

/// Return the cached `AtomIndex` for `"DOWN"`, initializing it on first call.
fn down_atom_index() -> &'static AtomIndex {
    DOWN_ATOM_IDX.get_or_init(|| {
        let tmp = AtomTable::default();
        tmp.intern("DOWN").expect("'DOWN' atom intern must succeed")
    })
}

/// Check if `term` is a `{'DOWN', Ref, process, _, _}` tuple with the
/// given ref and with `'DOWN'` as the first element atom.
///
/// Previously matched any atom-tagged 5-tuple; now verifies the first
/// element is specifically the atom `'DOWN'`. Without this check, any
/// 5-tuple whose second element is the target ref would be flushed --
/// a latent bug once v0.3+ introduces other 5-tuple signal shapes.
fn is_down_for_ref(term: &Term, target_ref: &Ref) -> bool {
    if let Repr::Tuple(elems) = &term.0
        && elems.len() == 5
    {
        // Check the first element is the atom 'DOWN'.
        if let Repr::Atom(a) = &elems[0].0
            && a == down_atom_index()
        {
            // Check the ref matches.
            if let Repr::Ref(r) = &elems[1].0
                && r == target_ref
            {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pid_gen::PidGenerator;
    use crate::process::{Process, ProcessPriority, SpawnOpts};
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{Repr, Term};
    use erly_symbols::Atom;

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    fn make_process() -> Process {
        // Use a shared static generator so successive calls produce distinct PIDs.
        use std::sync::{Mutex, OnceLock};
        static GEN: OnceLock<Mutex<PidGenerator>> = OnceLock::new();
        let mutex = GEN.get_or_init(|| Mutex::new(PidGenerator::local()));
        let pid_raw = mutex.lock().unwrap().next();
        let pid = Pid::new(pid_raw);
        Process::new(pid, SpawnOpts::default())
    }

    fn make_ref(n: u32) -> ErlRef {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static atom is valid");
        ErlRef::new(node, 0, &[n]).expect("valid ref")
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    #[test]
    fn link_is_bidirectional() {
        let mut a = make_process();
        let mut b = make_process();
        let a_pid = a.canonical_pid().clone();
        let b_pid = b.canonical_pid().clone();

        SignalDispatch::link(&mut a, &mut b);

        assert!(a.links.contains(&b_pid), "a must link to b");
        assert!(b.links.contains(&a_pid), "b must link to a");
    }

    #[test]
    fn link_self_is_noop() {
        // Two handles to the "same" process cannot be obtained at runtime
        // (borrow checker), but we can verify the condition by linking two
        // processes with the same pid.
        let pid_gen = PidGenerator::local();
        let pid_raw = pid_gen.next();
        let pid = Pid::new(pid_raw.clone());
        let mut a = Process::new(pid.clone(), SpawnOpts::default());
        let mut b = Process::new(pid, SpawnOpts::default()); // same pid
        SignalDispatch::link(&mut a, &mut b);
        assert!(a.links.is_empty(), "self-link must be no-op");
        assert!(b.links.is_empty(), "self-link must be no-op");
    }

    #[test]
    fn double_link_is_idempotent() {
        let mut a = make_process();
        let mut b = make_process();
        let b_pid = b.canonical_pid().clone();

        SignalDispatch::link(&mut a, &mut b);
        SignalDispatch::link(&mut a, &mut b);

        assert_eq!(a.links.len(), 1, "double-link must produce one entry");
        assert_eq!(b.links.len(), 1, "double-link must produce one entry");
        assert!(a.links.contains(&b_pid));
    }

    #[test]
    fn unlink_removes_both_sides() {
        let mut a = make_process();
        let mut b = make_process();
        SignalDispatch::link(&mut a, &mut b);
        SignalDispatch::unlink(&mut a, &mut b);
        assert!(
            a.links.is_empty(),
            "a's link set must be empty after unlink"
        );
        assert!(
            b.links.is_empty(),
            "b's link set must be empty after unlink"
        );
    }

    #[test]
    fn unlink_is_idempotent() {
        let mut a = make_process();
        let mut b = make_process();
        // Unlink without prior link: no-op.
        SignalDispatch::unlink(&mut a, &mut b);
        SignalDispatch::unlink(&mut a, &mut b);
        assert!(a.links.is_empty());
        assert!(b.links.is_empty());
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_records_in_observer_out_table() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(1);

        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone());

        assert!(observer.monitors_out.contains_key(&r));
        assert_eq!(mref.inner(), &r);
    }

    #[test]
    fn monitor_records_in_target_in_table() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(2);
        let observer_pid = observer.canonical_pid().clone();

        SignalDispatch::monitor(&mut observer, &mut target, r.clone());

        // monitors_in is keyed by ref; the value is the observer PID.
        assert!(target.monitors_in.contains_key(&r));
        assert_eq!(target.monitors_in[&r], observer_pid);
    }

    #[test]
    fn monitor_target_records_nothing_extra() {
        // The target's monitors_out should be untouched.
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(3);
        SignalDispatch::monitor(&mut observer, &mut target, r);
        assert!(
            target.monitors_out.is_empty(),
            "target monitors_out must stay empty (monitor is unidirectional)"
        );
    }

    #[test]
    fn demonitor_removes_from_observer() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(4);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r);
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        assert!(observer.monitors_out.is_empty());
    }

    #[test]
    fn demonitor_removes_from_target() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(5);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone());
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        // monitors_in is keyed by ref; verify the entry was removed.
        assert!(!target.monitors_in.contains_key(&r));
    }

    #[test]
    fn demonitor_is_idempotent() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(6);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r);
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        // Second demonitor: no panic.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        assert!(observer.monitors_out.is_empty());
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    #[test]
    fn send_enqueues_into_target_mailbox() {
        let mut target = make_process();
        SignalDispatch::send(&mut target, Term::from(42i64));
        assert_eq!(target.mailbox.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Exit signal delivery
    // -----------------------------------------------------------------------

    #[test]
    fn normal_exit_silently_consumed_when_trap_exit_false() {
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, ExitReason::Normal, &at);

        assert!(
            !died,
            "normal exit must not kill process with trap_exit=false"
        );
        assert!(b.mailbox.is_empty(), "no EXIT message must be queued");
        assert_ne!(
            b.status,
            ProcessStatus::Exiting(crate::process::ExitStatusReason { is_normal: true })
        );
    }

    #[test]
    fn normal_exit_to_non_trap_does_not_mark_exiting_even_when_waiting() {
        // A.14: exit(P, normal) from another process to a non-trap_exit P is a
        // no-op -- P must NOT be marked Exiting. G1f widened the scheduler's
        // wakeup set to include the Exiting state; this test guards that a
        // normal exit signal does not (mistakenly) push P into Exiting, which
        // would break supervisor shutdown cascades that rely on exit(P,normal)
        // being inert against non-trapping children.
        //
        // OTP: `erl_proc_sig_queue.c:4758` -- when reason == am_normal and the
        // process is not trapping, the signal is ignored/destroyed (no exit).
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);

        // Park b in a receive (Waiting) before the normal exit arrives.
        b.status = ProcessStatus::Waiting;

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, ExitReason::Normal, &at);

        assert!(!died, "normal exit must not kill a non-trapping process");
        assert_eq!(
            b.status,
            ProcessStatus::Waiting,
            "normal exit to a non-trapping process must NOT mark it Exiting; \
             it must stay parked"
        );
        assert!(b.mailbox.is_empty(), "no EXIT message for non-trapping P");
    }

    #[test]
    fn kill_signal_always_kills_non_trap_process() {
        // A.14 counterpart: exit(P, kill) always kills, even a non-trapping P.
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        // b does NOT trap exits.
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, ExitReason::Kill, &at);

        assert!(died, "kill must always kill the target");
        assert!(
            matches!(b.status, ProcessStatus::Exiting(_)),
            "killed process must be Exiting"
        );
    }

    #[test]
    fn normal_exit_delivers_message_when_trap_exit_true() {
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true;
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, ExitReason::Normal, &at);

        assert!(!died, "trap_exit=true must absorb the signal as a message");
        assert_eq!(b.mailbox.len(), 1, "one EXIT message must be in mailbox");
    }

    #[test]
    fn abnormal_exit_kills_non_trapping_process() {
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);
        let reason = ExitReason::Abnormal(Term::from(99i64));

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, reason, &at);

        assert!(died, "abnormal exit must kill non-trapping process");
        assert!(
            matches!(b.status, ProcessStatus::Exiting(_)),
            "process must be in Exiting state"
        );
    }

    #[test]
    fn abnormal_exit_delivers_message_when_trap_exit_true() {
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true;
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);
        let reason = ExitReason::Abnormal(Term::from(42i64));

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, reason, &at);

        assert!(!died, "trap_exit=true converts abnormal exit to a message");
        assert_eq!(b.mailbox.len(), 1);
    }

    #[test]
    fn kill_signal_bypasses_trap_exit() {
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true; // even with trap_exit on, kill is lethal
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, ExitReason::Kill, &at);

        assert!(died, "kill must bypass trap_exit and kill the process");
        assert!(
            b.mailbox.is_empty(),
            "kill must NOT deliver an EXIT message"
        );
    }

    // -----------------------------------------------------------------------
    // process_flag
    // -----------------------------------------------------------------------

    #[test]
    fn process_flag_trap_exit_toggles_and_returns_previous() {
        let mut p = make_process();
        assert!(!p.flags.trap_exit);
        let prev = SignalDispatch::process_flag_trap_exit(&mut p, true);
        assert!(!prev, "previous value must be false");
        assert!(p.flags.trap_exit, "new value must be true");
        let prev2 = SignalDispatch::process_flag_trap_exit(&mut p, false);
        assert!(prev2, "previous value must be true");
        assert!(!p.flags.trap_exit, "new value must be false");
    }

    #[test]
    fn process_flag_priority_accepted_without_effect() {
        let mut p = make_process();
        let prev = SignalDispatch::process_flag_priority(&mut p, ProcessPriority::High);
        assert_eq!(prev, ProcessPriority::Normal);
        assert_eq!(p.flags.priority, ProcessPriority::High);
    }

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    #[test]
    fn hibernate_sets_status_to_hibernated() {
        let mut p = make_process();
        p.heap.alloc(Term::from(1i64));
        p.heap.alloc(Term::from(2i64));
        SignalDispatch::hibernate(&mut p, &[]);
        assert_eq!(p.status, ProcessStatus::Hibernated);
    }

    #[test]
    fn hibernate_shrinks_heap() {
        let mut p = make_process();
        // Allocate many terms to grow the heap.
        for i in 0..100 {
            p.heap.alloc(Term::from(i as i64));
        }
        SignalDispatch::hibernate(&mut p, &[]);
        // After hibernate with empty roots, young and old must both be empty.
        assert_eq!(
            p.heap.young_len(),
            0,
            "young gen must be empty after hibernate"
        );
        assert_eq!(p.heap.old_len(), 0, "old gen must be empty after hibernate");
    }

    // OTP erl_gc.c:1019 -- garbage_collect_hibernate passes p->arg_reg[0..arity]
    // as live roots to full_sweep_heaps.  Verify DREAM matches: resume args
    // passed as roots must not be collected by the hibernate GC.
    //
    // Strategy: allocate 50 "dead" terms + 3 resume-arg terms on the heap,
    // then call hibernate with only the 3 resume args as roots.  After the
    // GC the total heap size (young_len + old_len) must be exactly 3.
    // Hibernate always clears young and compacts old, so young_len == 0
    // and old_len == 3.
    #[test]
    fn hibernate_resume_args_survive_gc() {
        let mut p = make_process();
        // Allocate 50 "dead" terms that must be collected.
        for i in 0..50 {
            p.heap.alloc(Term::from(i as i64));
        }
        // Allocate the three resume-arg terms (distinct values to avoid
        // accidental equality matches with the dead range 0..50).
        p.heap.alloc(Term::from(100i64)); // arg0 = Module
        p.heap.alloc(Term::from(200i64)); // arg1 = Function
        p.heap.alloc(Term::from(300i64)); // arg2 = Args
        let resume_args = [Term::from(100i64), Term::from(200i64), Term::from(300i64)];
        SignalDispatch::hibernate(&mut p, &resume_args);
        // Status must be Hibernated.
        assert_eq!(
            p.status,
            ProcessStatus::Hibernated,
            "process must be Hibernated after hibernate call"
        );
        // Hibernate full-sweeps then shrinks.  Young must be empty; old
        // must hold exactly the 3 resume-arg terms (the 50 dead terms
        // were collected).
        assert_eq!(
            p.heap.young_len(),
            0,
            "young gen must be empty after hibernate GC"
        );
        assert_eq!(
            p.heap.old_len(),
            3,
            "old gen must hold exactly the 3 resume args after hibernate GC \
             (old_len was {})",
            p.heap.old_len()
        );
    }

    // Counterpart: when no roots are passed, every heap term is collected.
    // Passing empty roots and verifying old_len == 0 pins that the root
    // slot is actually threaded through (not silently overridden with all
    // live terms).
    #[test]
    fn hibernate_non_root_terms_are_collected() {
        let mut p = make_process();
        // Allocate two terms that are NOT in the resume-args root set.
        p.heap.alloc(Term::from(999i64));
        p.heap.alloc(Term::from(42i64));
        // Hibernate with empty roots -- both terms must be collected.
        SignalDispatch::hibernate(&mut p, &[]);
        assert_eq!(p.status, ProcessStatus::Hibernated);
        assert_eq!(
            p.heap.young_len(),
            0,
            "young gen must be empty after hibernate with no roots"
        );
        assert_eq!(
            p.heap.old_len(),
            0,
            "old gen must be empty after hibernate with no roots (both terms \
             were dead)"
        );
    }

    // -----------------------------------------------------------------------
    // Demonitor flush
    // -----------------------------------------------------------------------

    #[test]
    fn demonitor_flush_rejects_non_down_5tuple_with_matching_ref() {
        // A 5-tuple whose second element is the target ref but whose first
        // element is NOT 'DOWN' must NOT be removed by the flush scan.
        // This is the correctness guard that is_down_for_ref now enforces:
        // v0.3+ will introduce other 5-tuple signal shapes, and flushing
        // them would be a silent data-loss bug.
        let mut observer = make_process();
        let mut target = make_process();
        let at = atom_table();
        let r = make_ref(11);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone());

        // Inject a 5-tuple with the matching ref but a non-'DOWN' tag atom.
        let down_ref = dreamvm_term::Ref::new(r.clone());
        let not_down = Term(Repr::Tuple(vec![
            Term(Repr::Atom(at.intern("DEFINITELY_NOT_DOWN").unwrap())),
            Term(Repr::Ref(down_ref)),
            Term(Repr::Atom(at.intern("process").unwrap())),
            Term(Repr::Pid(target.pid.clone())),
            Term(Repr::Atom(at.intern("normal").unwrap())),
        ]));
        observer.mailbox.push(not_down);
        assert_eq!(observer.mailbox.len(), 1);

        // demonitor with flush must NOT remove the non-DOWN tuple.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, true);
        assert_eq!(
            observer.mailbox.len(),
            1,
            "flush must not remove a non-'DOWN' 5-tuple even if the ref matches"
        );
    }

    #[test]
    fn demonitor_flush_removes_down_message_from_mailbox() {
        let mut observer = make_process();
        let mut target = make_process();
        let at = atom_table();
        let r = make_ref(10);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone());

        // Manually inject a DOWN message into the observer's mailbox
        // (simulating what exit_process would do).
        let down_ref = dreamvm_term::Ref::new(r.clone());
        let down = Term(Repr::Tuple(vec![
            Term(Repr::Atom(at.intern("DOWN").unwrap())),
            Term(Repr::Ref(down_ref)),
            Term(Repr::Atom(at.intern("process").unwrap())),
            Term(Repr::Pid(target.pid.clone())),
            Term(Repr::Atom(at.intern("normal").unwrap())),
        ]));
        observer.mailbox.push(down);
        assert_eq!(observer.mailbox.len(), 1);

        // demonitor with flush should remove the DOWN message.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, true);
        assert_eq!(
            observer.mailbox.len(),
            0,
            "flush must remove DOWN from mailbox"
        );
    }
}
