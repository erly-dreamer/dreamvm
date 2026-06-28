//! Typed signal queue for a DREAM process.
//!
//! # What this module is
//!
//! OTP-faithful typed signal queue. BEAM distinguishes *messages* (opaque
//! `Term` values delivered to the inner queue by the `receive` expression)
//! from *signals* (typed control operations that the VM processes
//! preemptively at receive boundaries before scanning for messages). This
//! module defines the `Signal` enum and the `SignalQueue` container that
//! lives on each `Process`.
//!
//! # OTP signal taxonomy (cite `erl_proc_sig_queue.h`)
//!
//! The C BEAM signal queue handles the following signal ops
//! (`ERTS_SIG_Q_OP_*` constants, `erl_proc_sig_queue.h:176`):
//!
//! ```c
//! #define ERTS_SIG_Q_OP_EXIT              0  /* exit/2 BIF */
//! #define ERTS_SIG_Q_OP_EXIT_LINKED       1  /* linked-process exit */
//! #define ERTS_SIG_Q_OP_MONITOR_DOWN      2
//! #define ERTS_SIG_Q_OP_MONITOR           3
//! #define ERTS_SIG_Q_OP_DEMONITOR         4
//! #define ERTS_SIG_Q_OP_LINK              5
//! #define ERTS_SIG_Q_OP_UNLINK            6
//! ```
//!
//! DREAM v0.3 implements the subset needed for process-BIF correctness
//! and gen_server / supervisor acceptance (F1, G1). The distributed
//! variants (`ERTS_SIG_Q_TYPE_DIST_LINK`, cross-node EXIT/DOWN) are
//! deferred to C2 (`dreamvm-node`).
//!
//! # Conversion rules (OTP citations)
//!
//! These rules are applied by `dreamvm-interp` when it drains the signal
//! queue at `LoopRec` boundaries:
//!
//! | Signal         | trap_exit | Outcome                                          | OTP cite                   |
//! |----------------|-----------|--------------------------------------------------|----------------------------|
//! | `Exit` (kill)  | any       | process dies with reason `killed`                | `handle_exit_signal` ln 4741 |
//! | `Exit` normal  | false     | silently consumed                                | `handle_exit_signal` ln 4741 |
//! | `Exit` normal  | true      | `{'EXIT', From, normal}` into mailbox            | `erl_proc_sig_queue.c:1762` |
//! | `Exit` abnormal| false     | process dies with `reason`                       | `handle_exit_signal` ln 4741 |
//! | `Exit` abnormal| true      | `{'EXIT', From, Reason}` into mailbox            | `erl_proc_sig_queue.c:1762` |
//! | `Down`         | n/a       | `{'DOWN', Ref, process, Pid, Reason}` into mailbox | `erl_proc_sig_queue.c:1767` |
//! | `Monitor`      | n/a       | record incoming monitor in `monitors_in`         | `erts_proc_sig_send_monitor` |
//! | `Link`         | n/a       | insert `from` into `links`                       | `erts_link_tree_insert`      |
//! | `Unlink`       | n/a       | remove `from` from `links`                       | `erts_link_tree_delete`      |
//!
//! # Signal priority (v0.6-IN)
//!
//! `SignalQueue` uses TWO queues to implement kill-signal priority:
//!
//! 1. **High-priority** (`high_prio`): direct kill signals
//!    (`Signal::Exit { reason: Kill, link_exit: false }`).
//!    Drained before any normal-priority signal.
//! 2. **Normal FIFO** (`inner`): all other signals.
//!
//! OTP reference: the ALTACT signal queue in OTP 27+ is the production
//! mechanism; DREAM uses the simpler two-queue model which has the same
//! observable kill-priority semantics without the full ALTACT infrastructure.
//!
//! # v0.3 scope
//!
//! The queue is single-threaded at v0.3; concurrent outer queue is a v0.5+
//! concern when `dreamvm-sched` gains multiple OS threads.
//!
//! # E.9 audit: signal producer / consumer coverage
//!
//! | Signal    | Producer (sender side)                                   | Consumer (receiver side)                          | trap_exit-sensitive |
//! |-----------|----------------------------------------------------------|---------------------------------------------------|---------------------|
//! | `Exit`    | `exit/2` (`do_exit_2`); link death (`ProcessTable::exit_process`); dead-target `noproc` (`bif_link`) | interp drain -> `deliver_exit_signal`: kill / `{'EXIT',From,R}` / ignore | YES (kill bypasses) |
//! | `Down`    | `ProcessTable::exit_process` (v0.6 signal-queue path)    | interp drain: convert to mailbox message          | no (always a message) |
//! | `Monitor` | `monitor/2` (`bif_monitor_2`) into the target's queue    | interp drain: record observer in `monitors_in`    | no                  |
//! | `Link`    | `link/1` (`bif_link`) into the target's queue            | interp drain: insert linker into `links`          | no                  |
//! | `Unlink`  | `unlink/1` (`bif_unlink`) into the target's queue         | interp drain: remove unlinker from `links`        | no                  |

use std::collections::VecDeque;

use dreamvm_term::{AtomIndex, Pid, Ref, Term};
use erly_symbols::Ref as ErlRef;

use crate::process::SeqTraceToken;
use crate::signals::ExitReason;

// ---------------------------------------------------------------------------
// SystemTaskKind
// ---------------------------------------------------------------------------

/// The kind of system task carried by `Signal::SystemTask`.
///
/// Maps to the OTP request tuple shapes recognised by
/// `erts_internal:request_system_task/3,4` and dispatched by the C BEAM's
/// `handle_rpc_request` function in `erl_proc_sig_queue.c`.
///
/// v0.6 note: all variants are stubbed; the handler delivers `{RequestId, ok}`
/// to the requester without performing the real work. Real wiring is a
/// follow-up per the task #116 design note.
///
/// OTP source: `erts/emulator/beam/erl_process.c::erts_proc_sig_send_rpc_request`;
/// request tuple shapes from `erts/preloaded/src/erts_internal.erl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemTaskKind {
    /// `{garbage_collect, RequestId}` -- force a GC on the target process.
    ///
    /// OTP: `erts/preloaded/src/erts_internal.erl:304` (`garbage_collect/1`).
    GarbageCollect,

    /// `{check_process_code, RequestId, Module, Opts}` -- check whether the
    /// target process has stack frames in the old-code version of `Module`.
    ///
    /// OTP: `erts/emulator/beam/erl_bif_code.c::request_system_task_3` routes this
    /// through the system-task mechanism. DREAM has no old-code tracking so the
    /// stub returns `false`.
    CheckProcessCode,

    /// Any other system task not yet specifically handled.
    ///
    /// Carries the raw request tuple so it can be surfaced in logs or traces.
    Other(dreamvm_term::Term),
}

// ---------------------------------------------------------------------------
// Signal
// ---------------------------------------------------------------------------

/// A typed process signal queued for preemptive delivery.
///
/// Signals are drained at `LoopRec` boundaries by the interpreter before
/// the message-queue scan. Each variant corresponds to one OTP
/// `ERTS_SIG_Q_OP_*` class; see the module doc for conversion rules.
///
/// # Priority note
///
/// A direct kill (`Signal::Exit { reason: Kill, link_exit: false }`) is
/// placed in `SignalQueue`'s high-priority queue and is drained before any
/// normal-priority signal. All other variants use the normal FIFO queue.
#[derive(Debug, Clone)]
pub enum Signal {
    /// An exit signal sent directly via `erlang:exit/2` or propagated from
    /// a dying linked process.
    ///
    /// `link_exit = true` means this was triggered by link propagation
    /// (`ERTS_SIG_Q_OP_EXIT_LINKED`); `false` means a direct `exit/2` call
    /// (`ERTS_SIG_Q_OP_EXIT`). The distinction matters for the `kill` bypass:
    /// a `kill` from `exit/2` (`op == EXIT`) bypasses `trap_exit` and is
    /// rewritten to reason `killed`; a `kill` arriving via link propagation
    /// (`op == EXIT_LINKED`) is a trappable abnormal exit whose reason stays
    /// `kill` (`erl_proc_sig_queue.c:4738`, `:4767`).
    ///
    /// `normal_kills` mirrors the `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag
    /// (`erl_proc_sig_queue.h:61`). It is set only by the `exit/2` self-exit
    /// quirk: a process sending an exit signal with reason `normal` to itself
    /// while not trapping exits terminates with reason `normal`
    /// (`bif.c` `send_exit_signal_bif`, the `exit2_suicide` argument). Every
    /// other producer (link propagation, `exit/2` to another process) leaves
    /// it `false`, so a normal exit is silently consumed by a non-trapping
    /// target.
    ///
    /// OTP: `erl_proc_sig_queue.h:176` -- `ERTS_SIG_Q_OP_EXIT` (0) and
    /// `ERTS_SIG_Q_OP_EXIT_LINKED` (1).
    Exit {
        /// The PID that sent or originated the exit signal.
        from: Pid,
        /// The exit reason.
        reason: ExitReason,
        /// Whether this signal originated from link propagation (true) or a
        /// direct `exit/2` BIF call (false).
        link_exit: bool,
        /// The `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag.
        normal_kills: bool,
        /// Seq-trace token carried from `DOP_EXIT_TT` / `DOP_EXIT2_TT` (op 13 / 18).
        ///
        /// `Some` only for cross-node exit signals arriving with a `_TT` opcode;
        /// `None` for all local exits and non-TT dist exits. When the process
        /// traps exits and the signal is converted to a `{'EXIT', From, Reason}`
        /// message, this token is attached to the message envelope via
        /// `push_with_token` -- matching OTP's `ERL_MESSAGE_TOKEN` mechanism for
        /// `DOP_EXIT_TT` (dist.c:2764-2802; erl_proc_sig_queue.c:4742-4754).
        trace_token: Option<SeqTraceToken>,
    },

    /// A monitor-down notification: the monitored process exited.
    ///
    /// Always converts to `{'DOWN', Ref, process, Pid, Reason}` in the
    /// message mailbox regardless of `trap_exit`.
    ///
    /// A monitor placed on a *registered name* delivers `{Name, node()}` as the
    /// DOWN object rather than the pid (ADR 0015 C10 / C5 GAP 2). That case does
    /// NOT travel through this signal: the exit-walk delivers the name-target
    /// DOWN as a pre-built mailbox message directly (see
    /// `ProcessTable::exit_process`'s name-monitor arm), because the name->object
    /// resolution needs the registered name the signal does not carry. This
    /// variant stays the pid-target shape, untouched.
    ///
    /// OTP: `erl_proc_sig_queue.h:178` -- `ERTS_SIG_Q_OP_MONITOR_DOWN` (2).
    Down {
        /// The monitor reference originally issued by `monitor/2`.
        ref_id: ErlRef,
        /// The PID of the process that exited (the monitored process).
        pid: Pid,
        /// The exit reason of the monitored process.
        reason: Term,
    },

    /// An incoming monitor request: another process wants to monitor this one.
    ///
    /// When drained, the receiver records the monitor in `monitors_in`.
    ///
    /// OTP: `erl_proc_sig_queue.h:179` -- `ERTS_SIG_Q_OP_MONITOR` (3).
    Monitor {
        /// The monitor reference issued by the observer.
        ref_id: ErlRef,
        /// The PID of the monitoring process (the observer).
        by: Pid,
    },

    /// A link request: `from` is asking to establish a link.
    ///
    /// When drained, the receiver inserts `from` into its `links` set.
    ///
    /// OTP: `erl_proc_sig_queue.h:181` -- `ERTS_SIG_Q_OP_LINK` (5).
    Link {
        /// The PID of the process requesting the link.
        from: Pid,
    },

    /// An unlink request: `from` is requesting the link be removed.
    ///
    /// When drained, the receiver removes `from` from its `links` set and
    /// replies with `Signal::UnlinkAck { id, from: self }` back to `from`.
    ///
    /// The `id` is the unlink-operation identifier generated by the initiator
    /// (via `Process::next_unlink_id`). The target echoes it in the ack so
    /// the initiator can correlate the ack with the pending `links_unlinking`
    /// entry and remove the target from its own link set.
    ///
    /// OTP: `erl_proc_sig_queue.h:182` -- `ERTS_SIG_Q_OP_UNLINK` (6).
    /// `erts_proc_sig_send_unlink` in `erl_proc_sig_queue.c:2629`.
    Unlink {
        /// The PID of the process requesting the unlink.
        from: Pid,
        /// The unlink-operation identifier. Echoed in the ack.
        id: u64,
    },

    /// An unlink acknowledgement: the `from` process confirms the unlink.
    ///
    /// When drained by the original initiator: if `links_unlinking[from] == id`,
    /// remove `from` from the initiator's `links` set and clear the
    /// `links_unlinking` entry. The ack arriving after the link was already
    /// removed (e.g. a concurrent exit) is silently ignored.
    ///
    /// OTP: `erl_proc_sig_queue.h:193` -- `ERTS_SIG_Q_OP_UNLINK_ACK` (17).
    /// `erts_proc_sig_send_unlink_ack` in `erl_proc_sig_queue.c:2673`.
    UnlinkAck {
        /// The PID of the process that was asked to unlink (the target).
        /// This is the process that sent the ack back to the initiator.
        from: Pid,
        /// The unlink-operation identifier matching the original `Unlink` id.
        id: u64,
    },

    /// A group-leader update: set `new_leader` as this process's group leader.
    ///
    /// Delivered via `DOP_GROUP_LEADER` from a remote peer. When drained, the
    /// receiver sets `process.group_leader = Some(new_leader)`.
    ///
    /// OTP: `erl_proc_sig_queue.h` `ERTS_SIG_Q_OP_GROUP_LEADER` (11).
    SetGroupLeader {
        /// The new group leader pid.
        new_leader: Pid,
    },

    /// A cross-process system task request from `erts_internal:request_system_task/3,4`.
    ///
    /// OTP uses this mechanism for GC, code-purge checks, and similar VM-level
    /// tasks that must run inside the target process's slot. The signal is
    /// enqueued into the target's signal queue; when drained, the handler
    /// performs the requested action (or a stub) and delivers the reply tuple
    /// `{RequestId, ok}` to the requester's mailbox.
    ///
    /// v0.6 placeholder: the handler stubs all tasks to `ok` and delivers the
    /// reply immediately without performing the real work. Real action wiring is
    /// a follow-up task.
    ///
    /// OTP source: `erts/emulator/beam/erl_process.c::erts_proc_sig_send_rpc_request`;
    /// `erts/preloaded/src/erts_internal.erl` `request_system_task/3,4`.
    SystemTask {
        /// The request identifier (an opaque term, usually a `Ref`).
        request_id: Term,
        /// The PID that should receive the reply `{RequestId, ok}`.
        requester: Pid,
        /// The kind of system task being requested.
        kind: SystemTaskKind,
    },
}

impl Signal {
    /// C4 copying-collector flip (design section 3 / 9.10 gap 2): detach every
    /// `Term` this signal carries from the SENDER's collectable arena into the
    /// heap-independent off-heap `Box`-RAII form.
    ///
    /// A signal crosses the process boundary -- its reason / request-id term is
    /// arena-resident in the *sender's* young/old `Region`, but it is enqueued
    /// into the *receiver's* `signal_queue` and held there across an unbounded
    /// number of the receiver's (and the sender's) GCs until the receiver drains
    /// it. Neither heap roots the other's signal-queue entries, so a shared
    /// arena pointer would dangle once either heap collects (the exact UAF the
    /// boot/code-server differential surfaced: an `Exit`/`Down` reason term
    /// reachable only from a parked process's signal queue points at a
    /// bulk-reclaimed from-space cell). Detaching off-heap at enqueue makes the
    /// term heap-independent -- the same cross-boundary escape the message-send
    /// (`push_with_token`), ETS, and exception boundaries already use. Idempotent
    /// (off-heap copy of an already-off-heap term is a no-op-shaped deep copy).
    #[cfg(feature = "unsafe-arena")]
    pub fn detach_terms(&mut self) {
        let mut off = dreamvm_term::Arena::off_heap();
        match self {
            Signal::Exit {
                reason: ExitReason::Abnormal(t),
                ..
            } => *t = t.copy_into(&mut off),
            Signal::Down { reason, .. } => *reason = reason.copy_into(&mut off),
            Signal::SystemTask {
                request_id, kind, ..
            } => {
                *request_id = request_id.copy_into(&mut off);
                if let SystemTaskKind::Other(t) = kind {
                    *t = t.copy_into(&mut off);
                }
            }
            // No collectable `Term`: nothing to detach.
            Signal::Exit {
                reason: ExitReason::Normal | ExitReason::Kill,
                ..
            }
            | Signal::Monitor { .. }
            | Signal::Link { .. }
            | Signal::Unlink { .. }
            | Signal::UnlinkAck { .. }
            | Signal::SetGroupLeader { .. } => {}
        }
    }
}

// ---------------------------------------------------------------------------
// SignalQueue
// ---------------------------------------------------------------------------

/// Per-process signal queue with two priority levels.
///
/// At v0.3 this is single-threaded; the outer queue for multi-scheduler
/// concurrent delivery is a v0.5+ concern.
///
/// ## Priority model
///
/// OTP's kill signal bypasses `trap_exit` and cannot be deferred by other
/// pending signals. DREAM models this with two queues drained in order:
///
/// 1. **High-priority queue** (`high_prio`): holds direct kill signals.
///    Drained completely before any normal-priority signal.
/// 2. **Normal FIFO queue** (`inner`): all other signals, FIFO.
///
/// `pop()` returns from `high_prio` first; only when that queue is empty
/// does it return from `inner`.
#[derive(Debug, Default)]
pub struct SignalQueue {
    /// High-priority signals: direct kill (`exit(Pid, kill)`).
    high_prio: VecDeque<Signal>,
    /// Normal-priority signals: all non-kill signals in FIFO order.
    inner: VecDeque<Signal>,
}

impl SignalQueue {
    /// Construct an empty signal queue.
    pub fn new() -> Self {
        Self {
            high_prio: VecDeque::new(),
            inner: VecDeque::new(),
        }
    }

    /// Enqueue a signal, routing it to the appropriate priority queue.
    ///
    /// A direct kill signal (`Signal::Exit { reason: Kill, link_exit: false }`)
    /// enters the high-priority queue so it is drained before any pending
    /// normal-priority signal.  All other signals go to the FIFO queue.
    pub fn push(&mut self, signal: Signal) {
        if is_high_priority(&signal) {
            self.high_prio.push_back(signal);
        } else {
            self.inner.push_back(signal);
        }
    }

    /// Dequeue the next signal, honouring priority.
    ///
    /// Returns from the high-priority queue first; only when that is empty
    /// does it return from the normal FIFO queue.  Returns `None` when both
    /// queues are empty.
    pub fn pop(&mut self) -> Option<Signal> {
        self.high_prio
            .pop_front()
            .or_else(|| self.inner.pop_front())
    }

    /// Returns `true` if there are no pending signals (either queue).
    pub fn is_empty(&self) -> bool {
        self.high_prio.is_empty() && self.inner.is_empty()
    }

    /// Returns the total number of pending signals across both queues.
    pub fn len(&self) -> usize {
        self.high_prio.len() + self.inner.len()
    }

    /// Iterate the queued signals in drain order (high-priority kills first,
    /// then the normal FIFO). A read-only view for assertions / introspection;
    /// it does not consume the queue.
    pub fn iter(&self) -> impl Iterator<Item = &Signal> {
        self.high_prio.iter().chain(self.inner.iter())
    }

    /// Returns `true` if a queued exit signal would terminate the owner when it
    /// next drains, given the owner's current `trap_exit` flag.
    ///
    /// This models OTP's `is_process_alive/1` signal-order discipline
    /// (`erl_bif_info.c:4078`): when the inspected process has signals
    /// enqueued, OTP does not read its liveness flag directly -- it routes the
    /// alive-request *through* the signal queue so any earlier exit signal is
    /// processed first. If that exit kills the process, the alive-request that
    /// follows observes a dead process and the BIF answers `false`.
    ///
    /// We do not own a trap-and-sync primitive at the BIF layer, so we
    /// pre-compute the outcome here: scan the queue in drain order
    /// (high-priority kills first, then FIFO) for the first `Signal::Exit` and
    /// decide whether it is fatal. The decision mirrors `deliver_exit_signal`
    /// (`signal_queue.rs` module table):
    ///
    /// | reason     | link_exit | trap_exit | fatal? |
    /// |------------|-----------|-----------|--------|
    /// | normal     | any       | false     | no (silently consumed, unless normal_kills) |
    /// | normal     | any       | true      | no (becomes a message) |
    /// | abnormal   | any       | false     | YES |
    /// | abnormal   | any       | true      | no (becomes a message) |
    /// | kill       | false     | any       | YES (direct kill bypasses trap_exit) |
    /// | kill       | true      | true      | no (trappable, becomes a message) |
    /// | kill       | true      | false     | YES |
    ///
    /// Only the FIRST exit signal in drain order matters: once it is fatal the
    /// process is dead before any later signal (or the synthetic alive-request)
    /// is reached. A non-fatal exit (trapped, or a silently-consumed normal) is
    /// drained without dying, so the scan continues past it.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_info.c:4078` (the
    /// `ERTS_PSFLG_SIG_Q` branch of `is_process_alive_1`).
    pub fn pending_fatal_exit(&self, trap_exit: bool) -> bool {
        // Drain order: high-priority kills, then the normal FIFO.
        pending_fatal_exit_over(self.high_prio.iter().chain(self.inner.iter()), trap_exit)
    }

    /// Returns `true` if a queued exit signal would be *observed* by the owner
    /// when it drains -- i.e. it either terminates the process or (with
    /// `trap_exit`) becomes an `{'EXIT', From, Reason}` message. A `normal` exit
    /// to a non-trapping owner is silently consumed and so is NOT observed.
    ///
    /// Used by the scheduler to decide whether to interrupt a trap-parked
    /// (`TrapWaiting`) process. A process blocked inside an async-I/O BIF trap
    /// (e.g. `gen_tcp:accept` at `infinity`) has no Erlang-level `receive`
    /// boundary to absorb a signal, and its trap future may never resolve (the
    /// listen socket is being torn down, so no connection ever arrives). An
    /// observable exit signal can therefore NEVER be acted on while the process
    /// stays parked, deadlocking a supervisor that waits for the child to
    /// terminate. OTP has no such gap: `gen_tcp:accept` there sits in an Erlang
    /// `receive`, so `erts_proc_notify_new_sig` schedules the process and the
    /// signal is drained at the receive. DREAM models the blocking BIF as a
    /// Rust-level trap, so it must abandon the trap and resume the process when an
    /// observable exit signal lands -- mirroring OTP's "an exit signal aborts a
    /// blocking BIF" semantics. Non-exit signals (Down/Monitor/Link/...) and a
    /// silently-consumed `normal` exit stay subject to the K1 contract: they are
    /// delivered/consumed without a premature wake; the process sees any message
    /// at its next receive after the trap resolves normally.
    ///
    /// The fatal-vs-trapped decision mirrors [`Self::pending_fatal_exit`]'s
    /// table; this predicate additionally returns `true` for a *trapped* exit
    /// (one that becomes a message), which `pending_fatal_exit` excludes. A
    /// silently-consumed `normal` exit (non-trapping owner, no `normal_kills`)
    /// is drained without effect, so the scan continues past it -- a later exit
    /// in drain order may still be observable.
    pub fn has_pending_observable_exit(&self, trap_exit: bool) -> bool {
        has_pending_observable_exit_over(self.high_prio.iter().chain(self.inner.iter()), trap_exit)
    }

    /// Remove the first `Signal::Down` whose `ref_id` matches `target_ref`.
    ///
    /// Called by `demonitor(Ref, [flush])` to scrub an in-flight
    /// `Signal::Down` that was enqueued by `exit_process` before the
    /// observer could drain it.
    ///
    /// `Signal::Down` always lands in the normal-priority queue, so this
    /// scan covers `inner` only.
    pub fn flush_down_signal(&mut self, target_ref: &ErlRef) {
        let mut found = false;
        let old = std::mem::take(&mut self.inner);
        for sig in old {
            if !found
                && let Signal::Down { ref ref_id, .. } = sig
                && ref_id == target_ref
            {
                found = true;
                continue; // drop the first matching Down
            }
            self.inner.push_back(sig);
        }
    }
}

// ---------------------------------------------------------------------------
// Priority helper
// ---------------------------------------------------------------------------

/// Scan `signals` (in drain order) for the first exit signal that would
/// *terminate* the owner, given its `trap_exit` flag.
///
/// Extracted so both [`SignalQueue`] and the unified [`crate::inbox::Inbox`]
/// share one decision table. See [`SignalQueue::pending_fatal_exit`] for the
/// per-reason rationale and OTP citations.
pub(crate) fn pending_fatal_exit_over<'a>(
    signals: impl Iterator<Item = &'a Signal>,
    trap_exit: bool,
) -> bool {
    for sig in signals {
        if let Signal::Exit {
            reason,
            link_exit,
            normal_kills,
            ..
        } = sig
        {
            match reason {
                // Normal exit: only fatal via the `exit(self, normal)`
                // suicide quirk (`normal_kills`) against a non-trapping
                // owner. Otherwise inert -- keep scanning.
                ExitReason::Normal => {
                    if *normal_kills && !trap_exit {
                        return true;
                    }
                }
                // Abnormal exit: fatal unless trapped.
                ExitReason::Abnormal(_) => {
                    if !trap_exit {
                        return true;
                    }
                }
                // Kill: a direct `exit/2` kill bypasses trap_exit and is
                // always fatal; a link-propagated kill is trappable.
                ExitReason::Kill => {
                    if !*link_exit || !trap_exit {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Scan `signals` (in drain order) for the first exit signal that would be
/// *observed* by the owner (terminate, or with `trap_exit` become a message).
///
/// Extracted so both [`SignalQueue`] and the unified [`crate::inbox::Inbox`]
/// share one decision table. See [`SignalQueue::has_pending_observable_exit`]
/// for the full rationale.
pub(crate) fn has_pending_observable_exit_over<'a>(
    signals: impl Iterator<Item = &'a Signal>,
    trap_exit: bool,
) -> bool {
    for sig in signals {
        if let Signal::Exit {
            reason,
            normal_kills,
            ..
        } = sig
        {
            match reason {
                // Normal: observed only as the `exit(self, normal)` suicide
                // against a non-trapping owner, or as a message when trapping.
                // Otherwise silently consumed -- keep scanning.
                ExitReason::Normal => {
                    // `(normal_kills && !trap_exit) || trap_exit`
                    // simplifies (boolean absorption) to the below.
                    if *normal_kills || trap_exit {
                        return true;
                    }
                }
                // Abnormal / kill: always observed (terminates, or with
                // trap_exit becomes a message). A fatal one would kill the
                // process before any later signal, so this is also the last
                // signal that matters -- returning here is correct.
                ExitReason::Abnormal(_) | ExitReason::Kill => return true,
            }
        }
    }
    false
}

/// Returns `true` if `signal` should be placed in the high-priority queue.
///
/// Only a direct (non-link-propagated) kill warrants high-priority placement.
/// A link-propagated kill (`link_exit = true`) is a trappable abnormal exit
/// and follows the normal FIFO path.
pub(crate) fn is_high_priority(signal: &Signal) -> bool {
    matches!(
        signal,
        Signal::Exit {
            reason: ExitReason::Kill,
            link_exit: false,
            ..
        }
    )
}

// ---------------------------------------------------------------------------
// Helper: build a DOWN term from a Signal::Down
// ---------------------------------------------------------------------------

/// Build a `{'DOWN', Ref, process, Pid, Reason}` `Term` from the components
/// carried in a `Signal::Down`.
///
/// OTP: `erl_proc_sig_queue.c:1767`:
/// `s_message = TUPLE5(hp, am_DOWN, s_ref, from_type, s_from, s_reason);`
/// where `from_type = am_process`.
///
/// Called by the interpreter's signal-drain loop when it converts a
/// `Signal::Down` into a mailbox message.
pub fn down_message(
    ref_id: &ErlRef,
    pid: &Pid,
    reason: Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Term {
    down_message_with_object(ref_id, Term::pid(pid.clone()), reason, atom_table)
}

/// Build a `{'DOWN', Ref, process, Object, Reason}` message with an explicit
/// `Object` term.
///
/// The general form behind [`down_message`] (which passes the monitored pid as
/// the object). A name-target monitor passes `{Name, node()}` as `object` so
/// the DOWN names the registered name rather than the resolved pid (ADR 0015
/// C10 / C5 GAP 2). Use [`name_node_object`] to build the `{Name, node()}`
/// tuple.
///
/// OTP: `erl_proc_sig_queue.c:1767` `TUPLE5(am_DOWN, s_ref, am_process, object,
/// s_reason)` -- `object` is the pid for a pid-target monitor or `{Name, Node}`
/// for a name-target one.
pub fn down_message_with_object(
    ref_id: &ErlRef,
    object: Term,
    reason: Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Term {
    let down_idx = atom_table.intern("DOWN").expect("atom table cap exceeded");
    down_message_with_object_tagged(
        ref_id,
        Term::atom_indexed(down_idx),
        object,
        reason,
        atom_table,
    )
}

/// Build a DOWN message with an explicit first-element `tag` (OTP 24+
/// `monitor/3` `{tag, T}`): `{Tag, Ref, process, Object, Reason}`. The
/// default-`'DOWN'` form is [`down_message_with_object`]; a tagged monitor
/// passes its stored `Tag` (looked up in `ProcessTable::monitor_tags` by the
/// DOWN-build site).
///
/// OTP: `erl_proc_sig_queue.c` builds `TUPLE5(tag, ...)` where `tag` is the
/// monitor's `tag` term (`am_DOWN` when none was given).
pub fn down_message_with_object_tagged(
    ref_id: &ErlRef,
    tag: Term,
    object: Term,
    reason: Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Term {
    let process_idx = atom_table
        .intern("process")
        .expect("atom table cap exceeded");
    Term::tuple(vec![
        tag,
        Term::reference(Ref::new(ref_id.clone())),
        Term::atom_indexed(process_idx),
        object,
        reason,
    ])
}

/// Build the `{Name, node()}` 2-tuple a name-target monitor's DOWN carries as
/// its `Object` (ADR 0015 C10 / C5 GAP 2).
///
/// `name` is the registered name atom (already interned, as an `AtomIndex`);
/// `node` is the live node name atom. OTP delivers this exact 2-tuple as the
/// DOWN object for `monitor(process, RegisteredName)`
/// (`erl_proc_sig_queue.c::handle_monitor_down`, the `mdp->u.name` branch),
/// both on the synchronous noproc DOWN (unregistered name) and on the DOWN
/// fired when the resolved pid later exits.
pub fn name_node_object(name: &AtomIndex, node: &erly_symbols::Atom) -> Term {
    let node_idx = AtomIndex::pack(node.clone(), 0, 0);
    Term::tuple(vec![
        Term::atom_indexed(name.clone()),
        Term::atom_indexed(node_idx),
    ])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprOwned, ReprView, Term};
    use erly_symbols::Atom;

    fn make_ref(n: u32) -> ErlRef {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        ErlRef::new(node, 0, &[n]).expect("valid ref")
    }

    fn make_pid() -> Pid {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        Pid::new(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    // -----------------------------------------------------------------------
    // SignalQueue basic ops
    // -----------------------------------------------------------------------

    #[test]
    fn new_queue_is_empty() {
        let q = SignalQueue::new();
        assert!(q.is_empty());
        assert_eq!(q.len(), 0);
    }

    #[test]
    fn push_then_pop_returns_fifo() {
        let mut q = SignalQueue::new();
        let pid = make_pid();
        q.push(Signal::Link { from: pid.clone() });
        q.push(Signal::Unlink {
            from: pid.clone(),
            id: 1,
        });

        let first = q.pop().expect("must have first signal");
        assert!(matches!(first, Signal::Link { .. }));
        let second = q.pop().expect("must have second signal");
        assert!(matches!(second, Signal::Unlink { .. }));
        assert!(q.is_empty());
    }

    #[test]
    fn pop_on_empty_returns_none() {
        let mut q = SignalQueue::new();
        assert!(q.pop().is_none());
    }

    #[test]
    fn len_tracks_queue_size() {
        let mut q = SignalQueue::new();
        assert_eq!(q.len(), 0);
        q.push(Signal::Link { from: make_pid() });
        assert_eq!(q.len(), 1);
        q.push(Signal::Unlink {
            from: make_pid(),
            id: 1,
        });
        assert_eq!(q.len(), 2);
        q.pop();
        assert_eq!(q.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Kill priority: direct kill jumps ahead of queued normal signals
    // -----------------------------------------------------------------------

    #[test]
    fn kill_pops_before_queued_normal_signal() {
        // Normal exit enqueued first, Kill second; Kill must come out first.
        let mut q = SignalQueue::new();
        let pid = make_pid();

        q.push(Signal::Exit {
            from: pid.clone(),
            reason: ExitReason::Normal,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
        });
        q.push(Signal::Exit {
            from: pid.clone(),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
        });

        let first = q.pop().expect("must have first signal");
        assert!(
            matches!(
                first,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                }
            ),
            "direct kill must be dequeued before a queued normal exit"
        );
        let second = q.pop().expect("must have second signal");
        assert!(
            matches!(
                second,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ),
            "normal exit must follow kill"
        );
        assert!(q.is_empty());
    }

    #[test]
    fn link_propagated_kill_is_not_high_priority() {
        // A kill arriving via link propagation is trappable; it must NOT
        // jump the normal queue.
        let mut q = SignalQueue::new();
        let pid = make_pid();

        q.push(Signal::Exit {
            from: pid.clone(),
            reason: ExitReason::Normal,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
        });
        q.push(Signal::Exit {
            from: pid.clone(),
            reason: ExitReason::Kill,
            link_exit: true, // link propagation -- NOT high priority
            normal_kills: false,
            trace_token: None,
        });

        let first = q.pop().expect("first signal");
        assert!(
            matches!(
                first,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ),
            "link-propagated kill must not jump ahead of a queued normal exit"
        );
        let second = q.pop().expect("second signal");
        assert!(
            matches!(
                second,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    link_exit: true,
                    ..
                }
            ),
            "link-propagated kill must follow in FIFO order"
        );
        assert!(q.is_empty());
    }

    // -----------------------------------------------------------------------
    // pending_fatal_exit: drives is_process_alive/1 observed-liveness
    // -----------------------------------------------------------------------

    fn exit_sig(reason: ExitReason, link_exit: bool, normal_kills: bool) -> Signal {
        Signal::Exit {
            from: make_pid(),
            reason,
            link_exit,
            normal_kills,
            trace_token: None,
        }
    }

    #[test]
    fn pending_fatal_exit_truth_table() {
        // (reason, link_exit, normal_kills, trap_exit) -> fatal?
        // Mirrors the deliver_exit_signal table documented on the method.
        let int = || ExitReason::Abnormal(Term::from(1i64));

        // abnormal, non-trapping -> fatal
        let mut q = SignalQueue::new();
        q.push(exit_sig(int(), true, false));
        assert!(q.pending_fatal_exit(false));
        // abnormal, trapping -> not fatal (becomes a message)
        assert!(!q.pending_fatal_exit(true));

        // normal exit -> never fatal (silently consumed / becomes a message)
        let mut q = SignalQueue::new();
        q.push(exit_sig(ExitReason::Normal, true, false));
        assert!(!q.pending_fatal_exit(false));
        assert!(!q.pending_fatal_exit(true));

        // normal exit with the exit(self, normal) suicide quirk -> fatal only
        // against a non-trapping owner.
        let mut q = SignalQueue::new();
        q.push(exit_sig(ExitReason::Normal, false, true));
        assert!(q.pending_fatal_exit(false));
        assert!(!q.pending_fatal_exit(true));

        // direct kill (link_exit=false) -> fatal regardless of trap_exit
        let mut q = SignalQueue::new();
        q.push(exit_sig(ExitReason::Kill, false, false));
        assert!(q.pending_fatal_exit(false));
        assert!(q.pending_fatal_exit(true));

        // link-propagated kill -> trappable: fatal only when not trapping
        let mut q = SignalQueue::new();
        q.push(exit_sig(ExitReason::Kill, true, false));
        assert!(q.pending_fatal_exit(false));
        assert!(!q.pending_fatal_exit(true));
    }

    #[test]
    fn pending_fatal_exit_empty_and_non_exit_signals() {
        // Empty queue: nothing fatal.
        let q = SignalQueue::new();
        assert!(!q.pending_fatal_exit(false));

        // A non-Exit signal (e.g. a Link request) does not kill.
        let mut q = SignalQueue::new();
        q.push(Signal::Link { from: make_pid() });
        assert!(!q.pending_fatal_exit(false));

        // A non-fatal normal exit followed by a fatal abnormal exit: the scan
        // must continue past the inert normal and find the abnormal.
        let mut q = SignalQueue::new();
        q.push(exit_sig(ExitReason::Normal, true, false));
        q.push(exit_sig(
            ExitReason::Abnormal(Term::from(2i64)),
            true,
            false,
        ));
        assert!(q.pending_fatal_exit(false));
    }

    // -----------------------------------------------------------------------
    // down_message construction
    // -----------------------------------------------------------------------

    #[test]
    fn down_message_has_correct_shape() {
        let at = AtomTable::default();
        let r = make_ref(42);
        let pid = make_pid();
        let reason = Term::atom_indexed(at.intern("normal").expect("intern"));
        let msg = down_message(&r, &pid, reason.clone(), &at);

        // Expect a 5-tuple {'DOWN', Ref, process, Pid, Reason}.
        let ReprOwned::Tuple(elems) = msg.into_repr_owned() else {
            panic!("down_message must return a tuple");
        };
        assert_eq!(elems.len(), 5);
        let down_idx = at.intern("DOWN").expect("intern");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a == &down_idx),
            "first element must be 'DOWN'"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Ref(_)),
            "second element must be a ref"
        );
        let process_idx = at.intern("process").expect("intern");
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a == &process_idx),
            "third element must be 'process'"
        );
        assert!(
            matches!(elems[3].view(), ReprView::Pid(_)),
            "fourth element must be a pid"
        );
    }

    // -----------------------------------------------------------------------
    // Signal variants are Debug / Clone
    // -----------------------------------------------------------------------

    #[test]
    fn signal_variants_are_clone_and_debug() {
        let pid = make_pid();
        let r = make_ref(1);
        let signals = vec![
            Signal::Exit {
                from: pid.clone(),
                reason: ExitReason::Normal,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
            },
            Signal::Down {
                ref_id: r.clone(),
                pid: pid.clone(),
                reason: Term::nil(),
            },
            Signal::Monitor {
                ref_id: r.clone(),
                by: pid.clone(),
            },
            Signal::Link { from: pid.clone() },
            Signal::Unlink {
                from: pid.clone(),
                id: 1,
            },
            Signal::UnlinkAck {
                from: pid.clone(),
                id: 1,
            },
            Signal::SystemTask {
                request_id: Term::int(1),
                requester: pid.clone(),
                kind: SystemTaskKind::GarbageCollect,
            },
        ];
        for sig in &signals {
            let _ = format!("{:?}", sig); // Debug
            let _ = sig.clone(); // Clone
        }
    }

    #[test]
    fn exit_kill_variant() {
        let pid = make_pid();
        let sig = Signal::Exit {
            from: pid.clone(),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
        };
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Kill,
                ..
            }
        ));
    }
}
