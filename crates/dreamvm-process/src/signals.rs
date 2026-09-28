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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_gc::{ForceCloseResourceDropHook, GcAccounting};
use dreamvm_term::{AtomIndex, Ref};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Pid, ReprView, Term};

use crate::process::{ExitStatusReason, OutgoingMonitorTarget, Process};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::process::{MsgToken, ProcessStatus, SeqTraceToken};

// ---------------------------------------------------------------------------
// ExitReason
// ---------------------------------------------------------------------------

/// The reason a process exited or is being signalled to exit.
///
/// Adds sentinel cases to the arbitrary abnormal reason needed for BEAM signal
/// routing. The legacy build owns a `Term`; the migration build retains one
/// opaque resident signal root. The `Kill` variant bypasses `trap_exit` and
/// converts to `killed` in the receiving process.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(Clone))]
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
    Abnormal(
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] ResidentSignalRoot,
    ),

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
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Term = reason;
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

    /// Reconstruct an [`ExitReason`] from a raw exit-reason `Term`, mapping the
    /// two sentinel atoms (`kill` -> [`ExitReason::Kill`], `normal` ->
    /// [`ExitReason::Normal`]) and wrapping everything else as
    /// [`ExitReason::Abnormal`].
    ///
    /// This is the inverse of [`Self::term_clone`] for signal routing, and the
    /// canonical Term->ExitReason conversion for any boundary that carries an
    /// exit reason as a bare `Term` and must re-derive the sentinel semantics --
    /// notably a cross-scheduler `Exit` signal, whose reason crosses the thread
    /// hop as a `Term` and must become a real [`ExitReason`] before it is pushed
    /// as a `Signal::Exit` (a `kill` that decayed to `Abnormal(kill)` would be
    /// trappable, breaking the unconditional-kill contract). The scheduler-layer
    /// `term_to_exit_reason_sched` delegates here so the mapping lives in one
    /// place, on the type that owns the sentinels.
    ///
    /// NB the LINK-propagation override (a `kill` arriving via `EXIT_LINKED`
    /// stays a trappable abnormal `kill`) is applied at the drain call site,
    /// gated on `link_exit` -- not here -- exactly as [`Self::term_clone`]
    /// documents.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn from_exit_term(reason: Term) -> Self {
        match reason.view() {
            ReprView::Atom(idx) => match idx.atom().as_str() {
                "kill" => ExitReason::Kill,
                "normal" => ExitReason::Normal,
                _ => ExitReason::Abnormal(reason),
            },
            _ => ExitReason::Abnormal(reason),
        }
    }

    /// The term to put in the `{'EXIT', From, Reason}` or `{'DOWN', ...}`
    /// message. `Kill` delivers as the atom `killed`; `Normal` delivers as
    /// the atom `normal`.
    ///
    /// # Panics
    ///
    /// Panics if interning `normal` or `killed` returns
    /// [`AtomTableError::CapExceeded`](dreamvm_atom_table::AtomTableError::CapExceeded).
    /// Both are fixed short literals, so this can only happen if
    /// `atom_table`'s per-VM cap is already exhausted by unrelated
    /// dynamic-atom creation -- a real, if rare, exhaustion condition rather
    /// than a caller-controlled contract violation. `AtomTableError::CapExceeded`'s
    /// own doc says DREAM is meant to report this bound to the runtime
    /// caller as `system_limit` rather than abort; this call site does not
    /// yet do that (see the inline comment at the `intern` calls).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn into_term(self, atom_table: &AtomTable) -> Term {
        match self {
            ExitReason::Normal => {
                // NOTE(doc-sweep): turns a legitimate, documented
                // `AtomTableError::CapExceeded` into a panic instead of the
                // `system_limit` the error type's own doc comment says
                // DREAM should surface. Flagged, not fixed, per the
                // doc-sweep's stay-in-scope rule.
                let idx = atom_table
                    .intern("normal")
                    .expect("atom table cap exceeded");
                Term::atom_indexed(idx)
            }
            ExitReason::Kill => {
                let idx = atom_table
                    .intern("killed")
                    .expect("atom table cap exceeded");
                Term::atom_indexed(idx)
            }
            ExitReason::Abnormal(t) => t,
        }
    }

    /// Clone the reason term without consuming `self`.
    ///
    /// # Panics
    ///
    /// Panics under the same atom-table-exhaustion condition documented on
    /// [`Self::into_term`] (see that method's `# Panics` for the full
    /// explanation, which applies here unchanged).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn term_clone(&self, atom_table: &AtomTable) -> Term {
        match self {
            ExitReason::Normal => {
                let idx = atom_table
                    .intern("normal")
                    .expect("atom table cap exceeded");
                Term::atom_indexed(idx)
            }
            ExitReason::Kill => {
                let idx = atom_table
                    .intern("killed")
                    .expect("atom table cap exceeded");
                Term::atom_indexed(idx)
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

/// Build an `{'EXIT', From, Reason}` term for the mailbox.
///
/// OTP builds the EXIT message as
/// `s_message = TUPLE3(hp, am_EXIT, s_from, s_reason);`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn exit_message(from_pid: &Pid, reason: Term, atom_table: &AtomTable) -> Term {
    let exit_atom_idx = atom_table.intern("EXIT").expect("atom table cap exceeded");
    Term::tuple(vec![
        Term::atom_indexed(exit_atom_idx),
        Term::pid(from_pid.clone()),
        reason,
    ])
}

// ---------------------------------------------------------------------------
// ExitEnvelope + ExitDelivery
// ---------------------------------------------------------------------------

/// How a trapped `{'EXIT', From, Reason}` message is delivered, once the
/// classification has decided there is one.
///
/// Both fields are the caller's to decide, because neither can be read off the
/// target alone:
///
/// - `trace_token` arrives on the wire with a `DOP_EXIT_TT` / `DOP_EXIT2_TT`
///   exit and is attached to the message envelope, matching OTP's
///   `ERL_MESSAGE_TOKEN` mechanism.
/// - `priority` is the EEP-76 flag, and its two sources live in different
///   places: an `exit(PrioAlias, R, [priority])` carries it on the signal,
///   while a `link(Peer, [priority])` is recorded in the RECEIVER's own
///   `priority_links` and has to be read (and removed) there alongside the
///   link itself. OTP reads the same two in the alias-exit and link-exit
///   branches of `erts_proc_sig_handle_exit` (`erl_proc_sig_queue.c`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Default, Clone)]
pub struct ExitEnvelope {
    /// Seq-trace token to attach to the converted message, if any.
    pub trace_token: Option<SeqTraceToken>,
    /// Insert into the priority prefix rather than at the mailbox tail.
    pub priority: bool,
}

/// The outcome of classifying an inbound exit signal against a target, with
/// the trap-exit message (when any) decoupled from WHERE it is enqueued.
///
/// [`SignalDispatch::deliver_exit_signal_with_token`] enqueues a `Trapped`
/// message at the target's mailbox tail -- correct for the parked-case and
/// distribution delivery paths, where the exit is the newest arrival. The
/// receive-time signal drain instead folds the converted message in at the
/// signal's ARRIVAL slot ([`crate::Process::convert_signal_in_place_with_token`]),
/// preserving causal order against a later-arriving message. Both share the
/// identical trap_exit / kill / normal-exit decision via
/// [`SignalDispatch::classify_exit_signal`]; only the placement differs. A
/// priority [`ExitEnvelope`] changes the placement to the priority prefix on
/// either path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub enum ExitDelivery {
    /// The target is now terminating: its status has been set to `Exiting` and
    /// any pending trap future dropped. No mailbox message.
    Died,
    /// The target traps exits: the signal converts to this `{'EXIT', From,
    /// Reason}` message (with its optional seq_trace token). The target's
    /// `Waiting -> Runnable` wake has already been applied.
    Trapped {
        /// The `{'EXIT', From, Reason}` message envelope.
        msg: Term,
        /// The three-state seq_trace token to ride the message. An exit signal
        /// never carries `am_undefined`: a live sender token INSTALLS
        /// ([`MsgToken::Token`], e.g. a `DOP_EXIT_TT` / `DOP_EXIT2_TT` cross-node
        /// exit, or a token-carrying linked child), and a tokenless exit RESETS
        /// ([`MsgToken::Nil`], e.g. a tokenless `exit/2` or a port exit). See
        /// [`MsgToken::from_exit_token`].
        token: MsgToken,
    },
    /// The signal was silently consumed (a `normal` exit reaching a non-trapping
    /// target without `normal_kills`): the target stays alive, no message.
    Absorbed,
}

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

    /// Cancel a monitor from `observer` using the given `MonitorRef`.
    ///
    /// Idempotent: cancelling a ref that is not in the table is a no-op.
    /// The target process's `monitors_in` entry is removed.
    ///
    /// If `flush = true`, removes any pending five-element monitor message
    /// whose second element matches the cancelled ref, including a custom
    /// `{tag, Tag}` first element.
    ///
    /// OTP: the `demonitor/1,2` BIF, which removes the monitor from both
    /// sides' tables. With `flush`, scans the mailbox for any already-queued
    /// monitor message and removes it.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor(observer: &mut Process, target: &mut Process, mref: &MonitorRef, flush: bool) {
        let monitor_ref = &mref.0;
        // Remove from observer's out-table.
        if observer
            .rare_mut()
            .monitors_out
            .remove(monitor_ref)
            .is_some()
        {
            // Remove the corresponding monitors_in entry from target (keyed by ref).
            target.remove_incoming_monitor(monitor_ref);
        }
        // Drop any EEP-76 priority-monitor mark for this ref (OTP `demonitor_2`
        // runs `erts_proc_sig_prio_item_deleted` when clearing a PRIO monitor,
        // `bif.c:1178`). Keeps `priority_monitors_out` a strict subset of the
        // live `monitors_out` keys.
        observer
            .rare_mut()
            .priority_monitors_out
            .remove(monitor_ref);
        // Drop any demonitor-class alias mark alongside the monitor. The alias
        // itself is removed from the node-global table by the demonitor BIF's
        // `remove_alias`; this keeps `alias_monitors_out` a strict subset of the
        // live `monitors_out` keys so a later DOWN cannot re-trigger deactivation.
        observer.rare_mut().alias_monitors_out.remove(monitor_ref);

        if flush {
            // Scrub any pending DOWN from both the mailbox (already converted
            // to a term by a previous drain) and the signal queue (a
            // `Signal::Down` enqueued by `exit_process` but not yet drained).
            //
            // OTP: `demonitor(Ref, [flush])` scans both the inner message
            // queue and the outer signal queue for matching DOWN signals.
            // DREAM mirrors this by scrubbing both storage locations.
            flush_down_message(observer, monitor_ref);
            observer.inbox.flush_down_signal(monitor_ref);
        }
    }

    /// Retire only the observer half of a monitor whose target is absent or is
    /// not represented by a local process record.
    ///
    /// This has the same mailbox and signal flush behavior as [`Self::demonitor`]
    /// and exposes no registry or resident storage authority.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn demonitor_observer(observer: &mut Process, mref: &MonitorRef, flush: bool) {
        let monitor_ref = &mref.0;
        let rare = observer.rare_mut();
        rare.monitors_out.remove(monitor_ref);
        rare.priority_monitors_out.remove(monitor_ref);
        rare.alias_monitors_out.remove(monitor_ref);
        if flush {
            flush_down_message(observer, monitor_ref);
            observer.inbox.flush_down_signal(monitor_ref);
        }
    }

    /// Remove pending DOWN message and signal forms without changing monitor
    /// relationship ownership.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn flush_down(observer: &mut Process, monitor_ref: &Ref) {
        flush_down_message(observer, monitor_ref);
        observer.inbox.flush_down_signal(monitor_ref);
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Enqueue a message into `target`'s mailbox (no seq_trace token).
    ///
    /// Used for system-generated messages (EXIT, DOWN, nodeup, io replies, etc.)
    /// that do not participate in seq_trace propagation. The inbox entry carries
    /// the preserve-token classification beside the message.
    ///
    /// User-facing `!` sends go through `ProcessTable::deliver_send` which uses
    /// `send_with_token` and propagates the sender's seq_trace token.
    ///
    /// The caller transfers an owned term. Routing paths that cross process-heap
    /// or scheduler ownership must detach it before calling the resident helper.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(target: &mut Process, msg: Term) {
        target.push_with_token(msg, None);
    }

    // -----------------------------------------------------------------------
    // Exit signal delivery to a single process
    // -----------------------------------------------------------------------

    /// Deliver an exit signal to `target` from `from_pid`.
    ///
    /// Applies BEAM signal routing. `link_exit` is `true` when the
    /// signal originated from link propagation (`ERTS_SIG_Q_OP_EXIT_LINKED`)
    /// and `false` for a direct `exit/2` BIF call (`ERTS_SIG_Q_OP_EXIT`).
    /// `normal_kills` is the `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag: it is set
    /// only by the `exit/2` self-exit quirk (a process sending an exit signal
    /// with reason `normal` to itself while not trapping exits).
    ///
    /// | reason   | link_exit | trap_exit | outcome                                            |
    /// |----------|-----------|-----------|----------------------------------------------------|
    /// | normal   | n/a       | false     | silently consumed unless `normal_kills` is set     |
    /// | normal   | n/a       | true      | `{'EXIT', From, normal}` into mailbox              |
    /// | kill     | false     | any       | process dies with reason `killed` (untrappable)    |
    /// | kill     | true      | false     | process dies with reason `kill` (NOT `killed`)     |
    /// | kill     | true      | true      | `{'EXIT', From, kill}` into mailbox (trappable)    |
    /// | abnormal | n/a       | false     | process transitions to `Exiting(reason)`           |
    /// | abnormal | n/a       | true      | `{'EXIT', From, Reason}` into mailbox              |
    ///
    /// The kill rows encode OTP `handle_exit_signal`:
    ///
    /// - The trap-exit conversion guard is
    ///   `(op != ERTS_SIG_Q_OP_EXIT || reason != am_kill) && trap_exit`.
    ///   A `kill` only bypasses `trap_exit` when `op == EXIT` (a direct
    ///   `exit/2`); a `kill` arriving via link propagation
    ///   (`op == EXIT_LINKED`) is a trappable abnormal exit.
    /// - The `kill` to `killed` reason rewrite is guarded by
    ///   `if (op == ERTS_SIG_Q_OP_EXIT && reason == am_kill)`, so a
    ///   link-propagated `kill` keeps the reason `kill`.
    /// - The normal-exit silent-consume guard is
    ///   `reason == am_normal && !(flags & ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS)`:
    ///   a normal exit terminates a non-trapping target only when `normal_kills`
    ///   is set (the `exit(self(), normal)` quirk).
    ///
    /// Returns `true` if the process is now dying (status set to `Exiting`);
    /// `false` if the signal was absorbed (normal/silenced or mailbox delivery).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_exit_signal(
        target: &mut Process,
        from_pid: &Pid,
        reason: ExitReason,
        link_exit: bool,
        normal_kills: bool,
        atom_table: &AtomTable,
    ) -> bool {
        Self::deliver_exit_signal_with_token(
            target,
            from_pid,
            reason,
            link_exit,
            normal_kills,
            atom_table,
            ExitEnvelope::default(),
        )
    }

    /// Envelope-carrying variant of [`Self::deliver_exit_signal`], for
    /// cross-node exit signals arriving via `DOP_EXIT_TT` (op 13) or
    /// `DOP_EXIT2_TT` (op 18) and for the task-less process drain.
    ///
    /// See [`ExitEnvelope`] for what the envelope decides and why the caller
    /// owns that decision.
    ///
    /// OTP op 13 wire shape: `{13, FromPid, ToPid, TraceToken, Reason}`
    /// (5-tuple); `token = tuple[4]`, `reason = tuple[5]` (op 13 =
    /// `DOP_EXIT_TT`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn deliver_exit_signal_with_token(
        target: &mut Process,
        from_pid: &Pid,
        reason: ExitReason,
        link_exit: bool,
        normal_kills: bool,
        atom_table: &AtomTable,
        envelope: ExitEnvelope,
    ) -> bool {
        // Tail-enqueue delivery: classify the exit, and on a trap_exit message
        // append it to the target's mailbox tail. This is the parked-case /
        // distribution path -- the target is parked (Waiting) or the exit is the
        // newest arrival, so the tail IS its arrival position. The receive-time
        // drain uses `classify_exit_signal` directly to fold the message in at
        // the signal's arrival slot instead (see `ExitDelivery`). A `priority`
        // delivery goes to the priority prefix on either path.
        let ExitEnvelope {
            trace_token,
            priority,
        } = envelope;
        match Self::classify_exit_signal(
            target,
            from_pid,
            reason,
            link_exit,
            normal_kills,
            atom_table,
            trace_token,
        ) {
            ExitDelivery::Died => true,
            ExitDelivery::Trapped { msg, token } => {
                if priority {
                    target.push_priority_msg_token(msg, token);
                } else {
                    target.push_msg_token(msg, token);
                }
                false
            }
            ExitDelivery::Absorbed => false,
        }
    }

    /// Classify an inbound exit signal against `target`, applying the status
    /// side-effects (terminate, or `Waiting -> Runnable` wake) but NOT enqueuing
    /// any trap message -- the converted message is returned in
    /// [`ExitDelivery::Trapped`] so the caller chooses where it lands (mailbox
    /// tail vs the signal's arrival slot). This is the shared decision core of
    /// [`Self::deliver_exit_signal_with_token`] and the receive-time signal
    /// drain.
    ///
    /// The trap_exit / kill / normal-exit rules are OTP's
    /// `handle_exit_signal` (`erl_proc_sig_queue.c`):
    ///
    /// - A direct `exit/2` kill (`op == EXIT`) bypasses trap_exit and
    ///   terminates with reason `killed`. A link-propagated kill
    ///   (`op == EXIT_LINKED`) is a trappable abnormal exit whose reason stays
    ///   `kill`; it falls through to the abnormal arm.
    /// - A `normal` exit is silently consumed unless trap_exit is set, or the
    ///   `normal_kills` flag (the `exit(self(), normal)` self-exit quirk)
    ///   demands termination with reason `normal`.
    /// - A link-propagated `Kill` reason converts to the atom `kill`, NOT
    ///   `killed`: the kill-to-killed rewrite is guarded by `op == EXIT`.
    ///
    /// Returns the [`ExitDelivery`] the caller acts on.
    ///
    /// # Panics
    ///
    /// Panics if interning the `kill` atom (for the link-propagated-kill
    /// reason term) returns
    /// [`AtomTableError::CapExceeded`](dreamvm_atom_table::AtomTableError::CapExceeded),
    /// under the same atom-table-exhaustion condition documented on
    /// [`ExitReason::into_term`] (see that method's `# Panics` for the full
    /// explanation, which applies here unchanged).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn classify_exit_signal(
        target: &mut Process,
        from_pid: &Pid,
        reason: ExitReason,
        link_exit: bool,
        normal_kills: bool,
        atom_table: &AtomTable,
        trace_token: Option<SeqTraceToken>,
    ) -> ExitDelivery {
        // A direct `exit/2` kill (op == EXIT) bypasses trap_exit and converts
        // to reason `killed`. A link-propagated kill (op == EXIT_LINKED) is a
        // trappable abnormal exit whose reason stays `kill`; it falls through
        // to the abnormal arm below.
        if reason.is_kill() && !link_exit {
            target.transition_to_exiting(ExitStatusReason { is_normal: false });
            // A kill while parked on a trap (status was TrapWaiting) must drop
            // the pending future so the spawned tokio task's JoinHandle gets
            // dropped immediately (which cancels the task). Otherwise the
            // future stays installed until the process record is removed from
            // the table -- a small but real window where the I/O work keeps
            // running on a process the rest of the system thinks is dying.
            target.pending_trap = None;
            return ExitDelivery::Died;
        }

        // Normal exit: silently consumed unless trap_exit is set or the
        // `normal_kills` flag (the exit/2 self-exit quirk) demands termination.
        if reason.is_normal() {
            if target.flags.trap_exit {
                let reason_term = reason.term_clone(atom_table);
                let msg = exit_message(from_pid, reason_term, atom_table);
                // Waiting process wakes up to receive the message.
                if target.wake_eligible() {
                    target.status = ProcessStatus::Runnable;
                }
                return ExitDelivery::Trapped {
                    msg,
                    token: MsgToken::from_exit_token(trace_token),
                };
            }
            if normal_kills {
                // exit(self(), normal) on a non-trapping process terminates it
                // with reason `normal` (OTP `erl_proc_sig_queue.c:4758-4763`;
                // flag set in `bif.c` `send_exit_signal_bif`'s `exit2_suicide`).
                target.transition_to_exiting(ExitStatusReason { is_normal: true });
                // Same trap-drop discipline as the kill arm above: dying
                // process should not retain a pending trap future.
                target.pending_trap = None;
                return ExitDelivery::Died;
            }
            // trap_exit = false and no normal_kills: silently consumed.
            return ExitDelivery::Absorbed;
        }

        // Abnormal exit (including a link-propagated kill, which reaches here
        // because the kill early-return above is gated on `!link_exit`).
        if target.flags.trap_exit {
            // Convert to a message. A link-propagated `Kill` reason delivers as
            // the atom `kill`, NOT `killed`: the kill->killed rewrite is guarded
            // by `op == EXIT` (`erl_proc_sig_queue.c:4767`), and a link
            // propagation is `op == EXIT_LINKED`.
            let reason_term = if reason.is_kill() {
                // NOTE(doc-sweep): same `system_limit`-vs-panic gap as
                // `ExitReason::into_term`'s interns; see that function's
                // comment.
                let idx = atom_table.intern("kill").expect("atom table cap exceeded");
                Term::atom_indexed(idx)
            } else {
                reason.term_clone(atom_table)
            };
            let msg = exit_message(from_pid, reason_term, atom_table);
            if target.wake_eligible() {
                target.status = ProcessStatus::Runnable;
            }
            ExitDelivery::Trapped {
                msg,
                token: MsgToken::from_exit_token(trace_token),
            }
        } else {
            // Non-trapping process dies. A link-propagated kill records an
            // abnormal (non-normal) status to match its `kill` reason term.
            let status = if reason.is_kill() {
                ExitStatusReason { is_normal: false }
            } else {
                reason.as_exit_status()
            };
            target.transition_to_exiting(status);
            // Same trap-drop discipline as the kill / normal-kills arms:
            // any pending trap future on a dying process drops now so its
            // tokio JoinHandle cancels the spawned task immediately.
            target.pending_trap = None;
            ExitDelivery::Died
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

    // -----------------------------------------------------------------------
    // Hibernate
    // -----------------------------------------------------------------------

    /// Hibernate the process.
    ///
    /// Runs a full GC on the heap (to minimum footprint) and sets status to
    /// `Hibernated`. The process will be woken (status -> `Runnable`) when
    /// a message arrives. The MFA to resume at is a scheduler concern.
    ///
    /// ## GC roots: resume args must be passed in
    ///
    /// OTP `garbage_collect_hibernate` calls
    /// `full_sweep_heaps(p, ..., p->arg_reg, p->arity)`: the resume MFA's
    /// argument registers are live roots during the hibernate GC. Omitting
    /// them causes the GC to collect the resume args, corrupting the resume
    /// context.
    ///
    /// The caller must
    /// extract the three argument terms from the interpreter's X-registers
    /// (`arg_reg[0]` = Module, `arg_reg[1]` = Function, `arg_reg[2]` =
    /// Args) and pass them here as `resume_args`. Callsites without a real
    /// resume context (e.g. unit tests exercising the GC-shrink behaviour)
    /// may pass `&[]`.
    ///
    /// OTP: `erlang:hibernate/3` (`erts_hibernate`) routes through
    /// `garbage_collect_hibernate`, which runs a full sweep, then deschedules
    /// the process.
    ///
    /// DREAM: we run `ProcessHeap::hibernate` (which is the full-GC +
    /// shrink path) and set status to `Hibernated`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn hibernate(process: &mut Process, resume_args: &[Term], accounting: &GcAccounting) {
        // Pass resume_args as GC roots so the three argument terms
        // (Module, Function, Args) allocated on the heap survive the
        // full-sweep GC.  Without this, any heap-allocated arg terms
        // (atoms, lists, tuples) would be collected and the resume context
        // would be corrupted.
        //
        // ForceCloseResourceDropHook closes resources that are not retained by
        // the resume roots.
        // Calls `ResourceRef::close()` on any `Repr::Resource` term NOT
        // reachable from resume_args (i.e. resources not needed for the
        // resume call) during hibernate's full-sweep GC.
        let hook = ForceCloseResourceDropHook;
        // K3 residual: hibernate full-sweep charges reductions.
        // OTP `erts_garbage_collect_hibernate` (`erl_gc.c:1098-1102`) calls
        // `BUMP_REDS(p, gc_cost(final_size, final_size))`.
        // `hibernate_reduction_cost` reproduces that formula over `total_kept`.
        let stats = process.heap.hibernate(resume_args, Some(&hook));
        accounting.record(&stats);
        let hib_reds = stats.hibernate_reduction_cost();
        process.reductions = process.reductions.saturating_add(hib_reds as u64);
        process.status = ProcessStatus::Hibernated;
    }
}

// ---------------------------------------------------------------------------
// Mailbox flush helper
// ---------------------------------------------------------------------------

/// Remove the first five-element monitor message whose second element matches
/// `target_ref`.
///
/// Used by `demonitor(Ref, [flush])` on both the live-target and dead-target
/// paths. OTP matches `{_, Ref, _, _, _}` because `monitor/3` may replace the
/// ordinary `'DOWN'` first element with a custom `{tag, Tag}` value.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn flush_down_message(proc: &mut Process, target_ref: &Ref) {
    // Remove the first matching monitor message in arrival order. The token
    // rides the message entry, so it is excised with the message -- no parallel
    // queue to keep in sync. The save pointer is reset (full-queue scan),
    // matching the prior drain-and-rebuild.
    proc.inbox
        .flush_first_matching_message(|msg| is_monitor_message_for_ref(msg, target_ref));
}

/// Check OTP's `erts_internal:flush_monitor_messages/3` receive pattern:
/// `{_, Ref, _, _, _}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn is_monitor_message_for_ref(term: &Term, target_ref: &Ref) -> bool {
    if let ReprView::Tuple(elems) = term.view()
        && elems.len() == 5
        && let ReprView::Ref(r) = elems[1].view()
    {
        return r == target_ref;
    }
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::pid_gen::PidGenerator;
    use crate::process::{Process, ProcessPriority, SpawnOpts};
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprOwned, ReprView, Term};
    use erly_symbols::Atom;

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn from_exit_term_maps_the_two_sentinels_and_wraps_the_rest() {
        let at = atom_table();
        let kill = Term::atom_indexed(at.intern("kill").expect("atom"));
        let normal = Term::atom_indexed(at.intern("normal").expect("atom"));
        let shutdown = Term::atom_indexed(at.intern("shutdown").expect("atom"));
        assert_eq!(ExitReason::from_exit_term(kill), ExitReason::Kill);
        assert_eq!(ExitReason::from_exit_term(normal), ExitReason::Normal);
        // A non-sentinel atom is abnormal, not a sentinel.
        assert!(matches!(
            ExitReason::from_exit_term(shutdown),
            ExitReason::Abnormal(_)
        ));
        // A non-atom reason is always abnormal.
        assert!(matches!(
            ExitReason::from_exit_term(Term::int(42)),
            ExitReason::Abnormal(_)
        ));
        // Round-trips term_clone for the sentinels: killed/normal atoms are the
        // delivered form, but the *reason-term* fed to from_exit_term is the
        // pre-delivery `kill`/`normal`, so the sentinel is recovered.
        assert_eq!(
            ExitReason::from_exit_term(Term::atom_indexed(at.intern("kill").expect("atom"))),
            ExitReason::Kill
        );
    }

    fn make_process() -> Process {
        // Use a shared static generator so successive calls produce distinct PIDs.
        use std::sync::{Mutex, OnceLock};
        static GEN: OnceLock<Mutex<PidGenerator>> = OnceLock::new();
        let mutex = GEN.get_or_init(|| Mutex::new(PidGenerator::new()));
        let pid_raw = mutex.lock().unwrap().next();
        let pid = test_identity_domain()
            .mint_pid(pid_raw.id, pid_raw.serial)
            .expect("generated local pid is valid");
        Process::new(test_identity_domain().clone(), pid, SpawnOpts::default())
    }

    fn test_identity_domain() -> &'static dreamvm_term::VmIdentityDomain {
        use std::sync::OnceLock;
        static DOMAIN: OnceLock<dreamvm_term::VmIdentityDomain> = OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    fn make_ref(n: u32) -> Ref {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static atom is valid");
        test_identity_domain()
            .classify_ref(
                erly_symbols::Ref::new(node, 0, &[n]).expect("valid ref"),
                None,
            )
            .expect("generated local ref is valid")
    }

    // -----------------------------------------------------------------------
    // Link / Unlink
    // -----------------------------------------------------------------------

    #[test]
    fn link_is_bidirectional() {
        let mut a = make_process();
        let mut b = make_process();
        let a_pid = a.pid.clone();
        let b_pid = b.pid.clone();

        SignalDispatch::link(&mut a, &mut b);

        assert!(
            a.rare_opt().is_some_and(|r| r.links.contains(&b_pid)),
            "a must link to b"
        );
        assert!(
            b.rare_opt().is_some_and(|r| r.links.contains(&a_pid)),
            "b must link to a"
        );
    }

    #[test]
    fn link_self_is_noop() {
        // Two handles to the "same" process cannot be obtained at runtime
        // (borrow checker), but we can verify the condition by linking two
        // processes with the same pid.
        let pid_gen = PidGenerator::new();
        let pid_raw = pid_gen.next();
        let pid = test_identity_domain()
            .mint_pid(pid_raw.id, pid_raw.serial)
            .expect("generated local pid is valid");
        let mut a = Process::new(
            test_identity_domain().clone(),
            pid.clone(),
            SpawnOpts::default(),
        );
        let mut b = Process::new(test_identity_domain().clone(), pid, SpawnOpts::default()); // same pid
        SignalDispatch::link(&mut a, &mut b);
        assert!(
            a.rare_opt().is_none_or(|r| r.links.is_empty()),
            "self-link must be no-op"
        );
        assert!(
            b.rare_opt().is_none_or(|r| r.links.is_empty()),
            "self-link must be no-op"
        );
    }

    #[test]
    fn double_link_is_idempotent() {
        let mut a = make_process();
        let mut b = make_process();
        let b_pid = b.pid.clone();

        SignalDispatch::link(&mut a, &mut b);
        SignalDispatch::link(&mut a, &mut b);

        assert_eq!(
            a.rare_opt().map_or(0, |r| r.links.len()),
            1,
            "double-link must produce one entry"
        );
        assert_eq!(
            b.rare_opt().map_or(0, |r| r.links.len()),
            1,
            "double-link must produce one entry"
        );
        assert!(a.rare_opt().is_some_and(|r| r.links.contains(&b_pid)));
    }

    #[test]
    fn unlink_removes_both_sides() {
        let mut a = make_process();
        let mut b = make_process();
        SignalDispatch::link(&mut a, &mut b);
        SignalDispatch::unlink(&mut a, &mut b);
        assert!(
            a.rare_opt().is_none_or(|r| r.links.is_empty()),
            "a's link set must be empty after unlink"
        );
        assert!(
            b.rare_opt().is_none_or(|r| r.links.is_empty()),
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
        assert!(a.rare_opt().is_none_or(|r| r.links.is_empty()));
        assert!(b.rare_opt().is_none_or(|r| r.links.is_empty()));
    }

    // -----------------------------------------------------------------------
    // Monitor / Demonitor
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_records_in_observer_out_table() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(1);

        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);

        assert!(
            observer
                .rare_opt()
                .is_some_and(|rs| rs.monitors_out.contains_key(&r))
        );
        assert_eq!(mref.0, r);
    }

    #[test]
    fn monitor_records_in_target_in_table() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(2);
        let observer_pid = observer.pid.clone();

        SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);

        // monitors_in is keyed by ref; the value is the observer PID.
        assert!(
            target
                .rare_opt()
                .is_some_and(|r2| r2.monitors_in.contains_key(&r))
        );
        assert_eq!(target.rare_opt().unwrap().monitors_in[&r], observer_pid);
    }

    #[test]
    fn monitor_target_records_nothing_extra() {
        // The target's monitors_out should be untouched.
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(3);
        SignalDispatch::monitor(&mut observer, &mut target, r, None);
        assert!(
            target
                .rare_opt()
                .is_none_or(|rt| rt.monitors_out.is_empty()),
            "target monitors_out must stay empty (monitor is unidirectional)"
        );
    }

    #[test]
    fn demonitor_removes_from_observer() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(4);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r, None);
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        assert!(
            observer
                .rare_opt()
                .is_none_or(|ro| ro.monitors_out.is_empty())
        );
    }

    #[test]
    fn demonitor_removes_from_target() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(5);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        // monitors_in is keyed by ref; verify the entry was removed.
        assert!(
            !target
                .rare_opt()
                .is_some_and(|rt| rt.monitors_in.contains_key(&r))
        );
    }

    #[test]
    fn demonitor_clears_priority_monitor_mark() {
        // EEP-76: a `[priority]` monitor's mark is cleared alongside the
        // monitor, keeping `priority_monitors_out` a strict subset of the live
        // `monitors_out` keys.
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(7);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);
        observer.rare_mut().priority_monitors_out.insert(r.clone());

        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);

        assert!(
            !observer
                .rare_opt()
                .is_some_and(|ro| ro.priority_monitors_out.contains(&r)),
            "priority-monitor mark must clear with the monitor"
        );
    }

    #[test]
    fn unlink_clears_priority_link_mark() {
        // EEP-76: a `[priority]` link's mark is cleared alongside the link on
        // both halves.
        let mut a = make_process();
        let mut b = make_process();
        let a_pid = a.pid.clone();
        let b_pid = b.pid.clone();
        SignalDispatch::link(&mut a, &mut b);
        a.rare_mut().priority_links.insert(b_pid.clone());
        b.rare_mut().priority_links.insert(a_pid.clone());

        SignalDispatch::unlink(&mut a, &mut b);

        assert!(
            a.rare_opt().is_none_or(|ra| ra.priority_links.is_empty())
                && b.rare_opt().is_none_or(|rb| rb.priority_links.is_empty()),
            "priority-link marks must clear with the unlink"
        );
    }

    #[test]
    fn demonitor_is_idempotent() {
        let mut observer = make_process();
        let mut target = make_process();
        let r = make_ref(6);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r, None);
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        // Second demonitor: no panic.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, false);
        assert!(
            observer
                .rare_opt()
                .is_none_or(|ro| ro.monitors_out.is_empty())
        );
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    #[test]
    fn send_enqueues_into_target_mailbox() {
        let mut target = make_process();
        SignalDispatch::send(&mut target, Term::from(42i64));
        assert_eq!(target.inbox.message_len(), 1);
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

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Normal,
            true,
            false,
            &at,
        );

        assert!(
            !died,
            "normal exit must not kill process with trap_exit=false"
        );
        assert!(b.inbox.message_is_empty(), "no EXIT message must be queued");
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

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Normal,
            true,
            false,
            &at,
        );

        assert!(!died, "normal exit must not kill a non-trapping process");
        assert_eq!(
            b.status,
            ProcessStatus::Waiting,
            "normal exit to a non-trapping process must NOT mark it Exiting; \
             it must stay parked"
        );
        assert!(
            b.inbox.message_is_empty(),
            "no EXIT message for non-trapping P"
        );
    }

    #[test]
    fn kill_signal_always_kills_non_trap_process() {
        // A.14 counterpart: exit(P, kill) always kills, even a non-trapping P.
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        // b does NOT trap exits.
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Kill,
            false,
            false,
            &at,
        );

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

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Normal,
            true,
            false,
            &at,
        );

        assert!(!died, "trap_exit=true must absorb the signal as a message");
        assert_eq!(
            b.inbox.message_len(),
            1,
            "one EXIT message must be in mailbox"
        );
    }

    #[test]
    fn abnormal_exit_kills_non_trapping_process() {
        let mut a = make_process();
        let mut b = make_process();
        let at = atom_table();
        let a_pid = a.pid.clone();
        SignalDispatch::link(&mut a, &mut b);
        let reason = ExitReason::Abnormal(Term::from(99i64));

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, reason, true, false, &at);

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

        let died = SignalDispatch::deliver_exit_signal(&mut b, &a_pid, reason, true, false, &at);

        assert!(!died, "trap_exit=true converts abnormal exit to a message");
        assert_eq!(b.inbox.message_len(), 1);
    }

    #[test]
    fn kill_signal_bypasses_trap_exit() {
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true; // even with trap_exit on, kill is lethal
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Kill,
            false,
            false,
            &at,
        );

        assert!(died, "kill must bypass trap_exit and kill the process");
        assert!(
            b.inbox.message_is_empty(),
            "kill must NOT deliver an EXIT message"
        );
    }

    #[test]
    fn fatal_exit_drops_the_installed_pending_trap() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll};

        struct PendingTrapDropProbe(Arc<AtomicBool>);

        impl Future for PendingTrapDropProbe {
            type Output = Result<Term, dreamvm_error::Exception>;

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
                Poll::Pending
            }
        }

        impl Drop for PendingTrapDropProbe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        let dropped = Arc::new(AtomicBool::new(false));
        b.status = ProcessStatus::TrapWaiting;
        b.pending_trap = Some(Box::pin(PendingTrapDropProbe(Arc::clone(&dropped))));

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a.pid,
            ExitReason::Kill,
            false,
            false,
            &at,
        );

        assert!(died, "a direct kill must terminate the trap owner");
        assert!(
            b.pending_trap.is_none(),
            "fatal exit must clear the process-owned completion"
        );
        assert!(
            dropped.load(Ordering::Acquire),
            "clearing pending_trap must drop its future immediately"
        );
    }

    #[test]
    fn link_propagated_kill_is_trappable_not_converted_to_killed() {
        // F-0001: a `kill` reason arriving via LINK propagation
        // (ERTS_SIG_Q_OP_EXIT_LINKED) is NOT the untrappable exit/2 kill.
        // OTP `erl_proc_sig_queue.c:4738` guards the trap-exit bypass with
        // `op != ERTS_SIG_Q_OP_EXIT || reason != am_kill`, so a kill from
        // EXIT_LINKED is converted to an `{'EXIT', From, kill}` message for a
        // trapping process. The kill->killed rewrite at line 4767 is gated on
        // `op == EXIT`, so the reason term stays `kill`.
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true;
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Kill,
            true, // link_exit
            false,
            &at,
        );

        assert!(
            !died,
            "a link-propagated kill must be trappable: trap_exit converts it to a message"
        );
        assert_eq!(
            b.inbox.message_len(),
            1,
            "link-propagated kill to a trapping process must queue one EXIT message"
        );
        // The EXIT message must carry reason `kill`, not `killed`.
        let kill_idx = at.intern("kill").expect("intern kill");
        let msg = b.inbox.drain_messages().next().expect("one message");
        let ReprOwned::Tuple(elems) = msg.into_repr_owned() else {
            panic!("EXIT message must be a tuple");
        };
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a == &kill_idx),
            "link-propagated kill must keep reason `kill` (not `killed`); got {:?}",
            elems[2]
        );
    }

    #[test]
    fn link_propagated_kill_to_non_trapping_dies_with_reason_kill() {
        // F-0001 counterpart: a link-propagated kill to a NON-trapping process
        // kills it as an ordinary abnormal exit. The status must record an
        // abnormal (non-normal) exit -- it is reason `kill`, not `killed`, but
        // either way `is_normal = false`.
        let a = make_process();
        let mut b = make_process();
        let at = atom_table();
        // b does NOT trap exits.
        let a_pid = a.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &a_pid,
            ExitReason::Kill,
            true, // link_exit
            false,
            &at,
        );

        assert!(
            died,
            "link-propagated kill still kills a non-trapping process"
        );
        assert_eq!(
            b.status,
            ProcessStatus::Exiting(crate::process::ExitStatusReason { is_normal: false }),
            "link-propagated kill is an abnormal exit"
        );
    }

    #[test]
    fn self_exit_normal_kills_non_trapping_process() {
        // F-0002: the exit/2 self-exit quirk. `exit(self(), normal)` on a
        // non-trapping process terminates it with reason `normal`. OTP
        // `erl_proc_sig_queue.c:4758-4763` ignores a normal exit ONLY when the
        // ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS flag is clear; `bif.c`
        // `send_exit_signal_bif` sets that flag (`exit2_suicide`) when the
        // sender and receiver are the same process and the receiver is not
        // trapping. DREAM models the flag as `normal_kills`.
        let mut b = make_process();
        let at = atom_table();
        let self_pid = b.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &self_pid,
            ExitReason::Normal,
            false,
            true, // normal_kills (the self-exit quirk)
            &at,
        );

        assert!(
            died,
            "exit(self(), normal) on a non-trapping process must terminate it"
        );
        assert_eq!(
            b.status,
            ProcessStatus::Exiting(crate::process::ExitStatusReason { is_normal: true }),
            "the self-exit quirk terminates with reason `normal`"
        );
        assert!(
            b.inbox.message_is_empty(),
            "the self-exit quirk delivers no EXIT message"
        );
    }

    #[test]
    fn self_exit_normal_with_trap_exit_delivers_message() {
        // F-0002 boundary: even with the normal_kills flag set, a trapping
        // process converts `exit(self(), normal)` into an `{'EXIT', From,
        // normal}` message rather than dying. OTP checks `trap_exit` first
        // (`erl_proc_sig_queue.c:4738`), before the normal_kills branch.
        let mut b = make_process();
        let at = atom_table();
        b.flags.trap_exit = true;
        let self_pid = b.pid.clone();

        let died = SignalDispatch::deliver_exit_signal(
            &mut b,
            &self_pid,
            ExitReason::Normal,
            false,
            true, // normal_kills
            &at,
        );

        assert!(
            !died,
            "a trapping process must absorb exit(self(), normal) as a message"
        );
        assert_eq!(
            b.inbox.message_len(),
            1,
            "trap_exit converts the self-normal-exit into one EXIT message"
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
    fn process_flag_priority_round_trips_previous_value() {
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
        let accounting = GcAccounting::new();
        SignalDispatch::hibernate(&mut p, &[], &accounting);
        assert_eq!(p.status, ProcessStatus::Hibernated);
        // Accounting uses BEAM heap words, not the number of ProcessHeap
        // bookkeeping slots. Small integers are immediate values and occupy no
        // heap words under either collector.
        assert_eq!(accounting.totals(), (1, 0));
    }

    #[test]
    fn hibernate_shrinks_heap() {
        let mut p = make_process();
        // Allocate many terms to grow the heap.
        for i in 0..100 {
            p.heap.alloc(Term::from(i as i64));
        }
        SignalDispatch::hibernate(&mut p, &[], &GcAccounting::new());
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
    //
    // C4 flip: this asserts the SNAPSHOT-MODEL mechanism -- `heap.alloc` pushes
    // the inert `young` Vec and `old_len()` counts it. Under the copying flip
    // `young_len`/`old_len` count the cons `Region` and the resume args here are
    // IMMEDIATE integers (inline in the word, never heap cells), so `old_len()`
    // is correctly 0 -- the structural assertion does not apply. Building
    // cons-resident args through the arena needs an installed `current_arena`
    // (a scheduler context) beyond this unit test's scope; hibernate-survival
    // under the flip is covered by the integration boot differential. Gated to
    // flip-OFF, matching `max_heap_size_off_heap_mailbox_flood_survives`.
    #[cfg_attr(feature = "unsafe-arena", ignore)]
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
        SignalDispatch::hibernate(&mut p, &resume_args, &GcAccounting::new());
        // Status must be Hibernated.
        assert_eq!(
            p.status,
            ProcessStatus::Hibernated,
            "process must be Hibernated after hibernate call"
        );
        // Hibernate full-sweeps then DISCARDS the old heap (OTP erl_gc.c
        // major_collection): survivors compact into the YOUNG gen, old is
        // discarded. The 3 resume-arg terms survive in young; the 50 dead
        // terms were collected.
        assert_eq!(
            p.heap.young_len(),
            3,
            "young gen must hold exactly the 3 resume args after hibernate GC \
             (young_len was {})",
            p.heap.young_len()
        );
        assert_eq!(
            p.heap.old_len(),
            0,
            "old gen must be empty after hibernate (old heap discarded on fullsweep)"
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
        SignalDispatch::hibernate(&mut p, &[], &GcAccounting::new());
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
    fn demonitor_flush_removes_custom_tag_5tuple_with_matching_ref() {
        // OTP's monitor flush receive is `{_, Ref, _, _, _}`: monitor/3's
        // `{tag, Tag}` replaces the first element, so the tag is deliberately
        // not part of the match.
        let mut observer = make_process();
        let mut target = make_process();
        let at = atom_table();
        let r = make_ref(11);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);

        // Inject a custom-tag monitor message with the matching ref.
        let custom_down = Term::tuple(vec![
            Term::atom_indexed(at.intern("custom_down").unwrap()),
            Term::reference(r.clone()),
            Term::atom_indexed(at.intern("process").unwrap()),
            Term::pid(target.pid.clone()),
            Term::atom_indexed(at.intern("normal").unwrap()),
        ]);
        observer.push_with_token(custom_down, None);
        assert_eq!(observer.inbox.message_len(), 1);

        // demonitor with flush must remove the custom-tag tuple.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, true);
        assert_eq!(
            observer.inbox.message_len(),
            0,
            "flush must remove every monitor 5-tuple whose second element is the ref"
        );
    }

    #[test]
    fn demonitor_flush_removes_down_message_from_mailbox() {
        let mut observer = make_process();
        let mut target = make_process();
        let at = atom_table();
        let r = make_ref(10);
        let mref = SignalDispatch::monitor(&mut observer, &mut target, r.clone(), None);

        // Manually inject a DOWN message into the observer's mailbox
        // (simulating what exit_process would do).
        let down = Term::tuple(vec![
            Term::atom_indexed(at.intern("DOWN").unwrap()),
            Term::reference(r.clone()),
            Term::atom_indexed(at.intern("process").unwrap()),
            Term::pid(target.pid.clone()),
            Term::atom_indexed(at.intern("normal").unwrap()),
        ]);
        observer.push_with_token(down, None);
        assert_eq!(observer.inbox.message_len(), 1);

        // demonitor with flush should remove the DOWN message.
        SignalDispatch::demonitor(&mut observer, &mut target, &mref, true);
        assert_eq!(
            observer.inbox.message_len(),
            0,
            "flush must remove DOWN from mailbox"
        );
    }
}
