//! Signal dispatch: link/monitor/exit signal handling.
//!
//! This module implements the low-level state transitions and message shapes
//! used when DREAM drains typed process signals. Ordinary signals and messages
//! live together in [`crate::Inbox`] and are consumed in arrival order. The
//! helpers here operate synchronously once the owning scheduler has selected a
//! signal for delivery.
//!
//! # BEAM reference
//!
//! EXIT message shape: `{'EXIT', From, Reason}`:
//! ```c
//! s_message = TUPLE3(hp, am_EXIT, s_from, s_reason);
//! ```
//!
//! DOWN message shape: `{'DOWN', Ref, process, From, Reason}`:
//! ```c
//! s_message = TUPLE5(hp, am_DOWN, s_ref, from_type, s_from, s_reason);
//! ```
//!
//! trap_exit flag:
//! ```c
//! #define F_TRAP_EXIT (1 << 22) /* Trapping exit */
//! ```
//!
//! Normal exit propagation rule (OTP `handle_exit_signal`):
//! - If reason == normal AND target is NOT trap_exit AND the
//!   `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag is clear: signal is silently
//!   consumed (the linked process does NOT die and does NOT receive a message).
//! - If reason == normal AND target is NOT trap_exit AND NORMAL_KILLS is set
//!   (the `exit(self(), normal)` quirk): target dies with reason `normal`.
//! - If reason == normal AND target IS trap_exit: signal becomes
//!   `{'EXIT', From, normal}` in the mailbox.
//! - If reason != normal AND target is NOT trap_exit: target dies with same reason.
//! - If reason != normal AND target IS trap_exit: signal becomes
//!   `{'EXIT', From, Reason}` in the mailbox.
//!
//! `kill` reason is special only for a DIRECT `exit/2` (`op == EXIT`): it
//! bypasses trap_exit and cannot be caught, and the recipient exits with
//! reason `killed` (not `kill`). A `kill` arriving via LINK propagation
//! (`op == EXIT_LINKED`) is an ordinary trappable abnormal exit whose reason
//! stays `kill`; the trap-exit bypass and the kill-to-killed rewrite are both
//! guarded by `op == EXIT`. See `deliver_exit_signal` for the full table.

#[cfg(feature = "term-heap-kernel-migration")]
use crate::signal_queue::ResidentSignalRoot;

use dreamvm_term::{AtomIndex, Ref};

use crate::process::{ExitStatusReason, OutgoingMonitorTarget, Process};

// ---------------------------------------------------------------------------
// ExitReason
// ---------------------------------------------------------------------------

/// The reason a process exited or is being signalled to exit.
///
/// Adds sentinel cases to the arbitrary abnormal reason needed for BEAM signal
/// routing. An abnormal reason retains one opaque resident signal root. The
/// `Kill` variant bypasses `trap_exit` and
/// converts to `killed` in the receiving process.
#[derive(Debug, PartialEq, Eq)]
pub enum ExitReason {
    /// Normal exit (`reason = normal`).
    ///
    /// A normal exit from a linked process only delivers an `{'EXIT', From,
    /// normal}` message if the receiving process has `trap_exit = true`.
    /// Otherwise it is silently consumed.
    Normal,

    /// Runtime containment after a selected resident exhausts an exact bound.
    ///
    /// This scalar carries no resident root. The selected exit authority
    /// materializes the canonical `system_limit` atom only when a receiving
    /// process needs the reason as a BEAM term.
    #[cfg(feature = "term-heap-kernel-migration")]
    SystemLimit,

    /// Abnormal exit with an arbitrary reason term.
    ///
    /// Propagates to linked processes; bypassed by `trap_exit`.
    Abnormal(#[cfg(feature = "term-heap-kernel-migration")] ResidentSignalRoot),

    /// The `kill` signal.
    ///
    /// For a DIRECT `exit/2` kill (`op == EXIT`) this bypasses `trap_exit`
    /// entirely and the recipient dies with reason `killed` (not `kill`): a
    /// process cannot catch such a signal even with `trap_exit = true`. The
    /// `term_clone` / `as_exit_status` helpers encode this default mapping.
    ///
    /// A `kill` arriving via LINK propagation (`op == EXIT_LINKED`) is instead
    /// a trappable abnormal exit whose reason stays `kill`;
    /// `deliver_exit_signal` and the interpreter drain handle that override at
    /// the call site (gated on `link_exit`), not in these helpers.
    Kill,

    /// The fatal terminal for a nontrapping linked `kill` exit. Its reason
    /// remains `kill`; only a direct `exit/2` kill becomes `killed`.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    LinkedKill,

    /// The scalar `killed` reason propagated after a direct `kill` terminal.
    /// It is an ordinary, trappable linked exit on the receiving process.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    Killed,
}

impl ExitReason {
    /// Seal one unpublished process-heap build as an abnormal exit reason.
    ///
    /// The opaque build and its owner scope are produced by the same stopped
    /// child transaction. Only the resulting reason can escape this method;
    /// the resident word remains private to the process signal authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn from_selected_process_build(
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Self {
        let mut word = scope.non_value();
        built.publish_into(&mut word);
        Self::Abnormal(ResidentSignalRoot::unpublished(word))
    }

    /// Visit the resident root retained by one arbitrary selected reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_root_mut(&mut self) -> Option<&mut dreamvm_term::ExecutionWord> {
        match self {
            Self::Abnormal(reason) => Some(reason.word_mut()),
            Self::Normal | Self::SystemLimit | Self::Kill | Self::LinkedKill | Self::Killed => None,
        }
    }

    /// Return the exact canonical atom for a rootless selected exit reason.
    ///
    /// The owner exit walk carries this identity until a recipient needs a
    /// BEAM term. Arbitrary abnormal reasons remain resident roots and return
    /// `None`.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_scalar_atom(&self) -> Option<erly_symbols::Atom> {
        match self {
            Self::Normal => Some(erly_symbols::Atom::known("normal")),
            Self::SystemLimit => Some(erly_symbols::Atom::known("system_limit")),
            Self::Kill | Self::Killed => Some(erly_symbols::Atom::known("killed")),
            Self::LinkedKill => Some(erly_symbols::Atom::known("kill")),
            Self::Abnormal(_) => None,
        }
    }

    /// Compile-time ownership contract for an exit reason retained in a
    /// process inbox. Legacy ingress detaches `Abnormal`; migration ingress
    /// installs it in the receiver heap before publication.
    pub(crate) fn assert_gc_field_contract(&self) {
        match self {
            Self::Normal | Self::Kill => {}
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SystemLimit | Self::LinkedKill | Self::Killed => {}
            Self::Abnormal(reason) => {
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentSignalRoot = reason;
            }
        }
    }

    /// Returns `true` if this is a `Normal` exit.
    pub fn is_normal(&self) -> bool {
        matches!(self, ExitReason::Normal)
    }

    /// Returns `true` if this is a `Kill` signal.
    pub fn is_kill(&self) -> bool {
        matches!(self, ExitReason::Kill)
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
pub struct MonitorRef(pub Ref);

impl MonitorRef {
    /// The inner `erly_symbols::Ref`.
    pub fn inner(&self) -> &Ref {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// Signal construction helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ExitEnvelope + ExitDelivery
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SignalDispatch
// ---------------------------------------------------------------------------

/// Low-level signal state transitions and message construction.
///
/// These functions apply an already-routed operation to process records. Normal
/// delivery first queues a typed signal in the receiver's [`crate::Inbox`]; the
/// owning scheduler later calls these helpers while draining it. Operations
/// that already hold both local records, such as table-local link setup, may use
/// the two-process helpers directly.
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
    /// OTP citation: `erl_process.c::erts_link_create` records the link on both
    /// sides atomically. The caller must hold mutable access to both local
    /// records before using this helper.
    pub fn link(a: &mut Process, b: &mut Process) {
        let a_pid = a.pid.clone();
        let b_pid = b.pid.clone();
        // Self-link: no-op.
        if a_pid == b_pid {
            return;
        }
        // Idempotent insertion.
        a.rare_mut().links.insert(b_pid.clone());
        b.rare_mut().links.insert(a_pid);
    }

    /// Remove the link between two processes.
    ///
    /// Idempotent: calling `unlink` on processes that are not linked is safe.
    ///
    /// OTP: `erts_link_tree_delete`. Both sides' link trees are updated
    /// atomically.
    pub fn unlink(a: &mut Process, b: &mut Process) {
        let a_pid = a.pid.clone();
        let b_pid = b.pid.clone();
        a.rare_mut().links.remove(&b_pid);
        b.rare_mut().links.remove(&a_pid);
        // Clear any EEP-76 priority-link marks alongside the link itself, on
        // both halves. OTP `unlink_1` runs `unlink_clear_prio` on the caller's
        // link flags (`bif.c:1231`); dropping the mark here keeps
        // `priority_links` a strict subset of the live `links` set, so a stale
        // mark can never survive a torn-down link.
        a.rare_mut().priority_links.remove(&b_pid);
        b.rare_mut().priority_links.remove(&a_pid);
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
    /// OTP: `erts_monitor_create`. The monitor ref is added to both the
    /// observer's and the target's monitor tables.
    pub fn monitor(
        observer: &mut Process,
        target: &mut Process,
        monitor_ref: Ref,
        registered_identity: Option<(AtomIndex, AtomIndex)>,
    ) -> MonitorRef {
        let target_pid = target.pid.clone();
        let observer_pid = observer.pid.clone();
        let incoming_name = registered_identity
            .as_ref()
            .map(|(name, _node)| name.clone());
        let outgoing_target = match registered_identity {
            Some((name, node)) => OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: Some(target_pid.clone()),
            },
            None => OutgoingMonitorTarget::Pid(target_pid),
        };
        // Observer records the creation-time semantic target and its exact
        // resolved local pid, when this was a registered-name monitor.
        observer
            .rare_mut()
            .monitors_out
            .insert(monitor_ref.clone(), outgoing_target);
        // Target records: ref -> observer pid (keyed by ref so the same
        // observer may hold multiple monitors on this process simultaneously).
        target.record_incoming_monitor(monitor_ref.clone(), observer_pid, incoming_name);
        MonitorRef(monitor_ref)
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Exit signal delivery to a single process
    // -----------------------------------------------------------------------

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
    /// Returns the previous priority. The new priority takes effect at the
    /// process's next re-enqueue, when `RunLease::finish_queued` selects the
    /// lane from the resident's current `flags.priority`.
    pub fn process_flag_priority(
        process: &mut Process,
        prio: crate::process::ProcessPriority,
    ) -> crate::process::ProcessPriority {
        let prev = process.flags.priority;
        process.flags.priority = prio;
        prev
    }
}

// ---------------------------------------------------------------------------
// Mailbox flush helper
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
