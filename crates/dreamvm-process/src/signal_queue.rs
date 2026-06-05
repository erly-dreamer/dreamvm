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
//! # v0.3 scope
//!
//! The queue is `VecDeque<Signal>` (single-threaded at v0.3; concurrent
//! outer queue is a v0.5+ concern when `dreamvm-sched` gains multiple OS
//! threads). The dispatcher drains it preemptively before scanning the
//! inner message queue at each `LoopRec` boundary, matching OTP's
//! middle-queue drain semantics (`erts_proc_sig_receive_helper`).
//!
//! Deferred to v0.4+:
//! - Cross-node EXIT/DOWN propagation (C2 dist work).
//! - Signal priority ordering beyond FIFO within the queue.
//! - Async (multi-scheduler) signal processing (v0.5+).
//!
//! # E.9 audit: signal producer / consumer coverage
//!
//! Each signal variant, where it is produced (sender side) and consumed
//! (receiver side), and the trap_exit-dependence of the consumer. The consumer
//! for queued signals is the interpreter's `LoopRec` drain
//! (`dreamvm-interp/src/lib.rs`); `deliver_exit_signal` is the decision function
//! it calls for `Exit`.
//!
//! | Signal    | Producer (sender side)                                   | Consumer (receiver side)                          | trap_exit-sensitive |
//! |-----------|----------------------------------------------------------|---------------------------------------------------|---------------------|
//! | `Exit`    | `exit/2` (`do_exit_2`); link death (`ProcessTable::exit_process`); dead-target `noproc` (`bif_link`) | interp drain -> `deliver_exit_signal`: kill / `{'EXIT',From,R}` / ignore | YES (kill bypasses) |
//! | `Down`    | NOT produced as a queued signal -- `exit_process` delivers the `{'DOWN',...}` 5-tuple straight to the observer's mailbox (see finding below) | interp drain arm exists (consumer-ready) but currently unreached | no (always a message) |
//! | `Monitor` | `monitor/2` (`bif_monitor_2`) into the target's queue    | interp drain: record observer in `monitors_in`    | no                  |
//! | `Link`    | `link/1` (`bif_link`) into the target's queue            | interp drain: insert linker into `links`          | no                  |
//! | `Unlink`  | `unlink/1` (`bif_unlink`) into the target's queue         | interp drain: remove unlinker from `links`        | no                  |
//!
//! There is no `Demonitor` signal variant: `demonitor/1,2` mutates both monitor
//! tables synchronously (`SignalDispatch::demonitor`) rather than enqueuing a
//! signal, which is correct for the single-scheduler v0.4 model where there is
//! no observer/target race.
//!
//! ## Finding (latent, v0.4): `Signal::Down` is producer-less
//!
//! `ProcessTable::exit_process` delivers DOWN by pushing the `{'DOWN', Ref,
//! process, Pid, Reason}` 5-tuple directly into the observer's message mailbox
//! (via `down_message`), NOT by enqueuing `Signal::Down`. This is behaviourally
//! correct in the single-scheduler model -- DOWN always becomes a mailbox
//! message regardless of trap_exit, so the observer receives it either way.
//! The `Signal::Down` consumer arm in the interpreter is therefore currently
//! unreached. The only observable difference from routing through the queue
//! would be ordering of a DOWN relative to other queued signals on the SAME
//! observer, which does not arise at v0.4 (signals to an observer are drained
//! FIFO at its next `LoopRec`, and DOWN delivery happens during the dying
//! process's slot when the observer is not running). Converting DOWN to the
//! queued path is a v0.5 multi-scheduler ordering concern, tracked here so it
//! is not lost.

use std::collections::VecDeque;

use dreamvm_term::{Pid, Ref, Term};
use erly_symbols::Ref as ErlRef;

use crate::signals::ExitReason;

// ---------------------------------------------------------------------------
// Signal
// ---------------------------------------------------------------------------

/// A typed process signal queued for preemptive delivery.
///
/// Signals are drained at `LoopRec` boundaries by the interpreter before
/// the message-queue scan. Each variant corresponds to one OTP
/// `ERTS_SIG_Q_OP_*` class; see the module doc for conversion rules.
///
/// # Ordering note
///
/// Within the queue signals are FIFO (matching the C BEAM outer-queue
/// ordering). DREAM v0.3 does not implement priority signals (the C BEAM
/// `ERTS_ML_FLG_PRIO_*` path); all signals use plain FIFO.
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
        /// The `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag: a normal-reason exit
        /// terminates a non-trapping target only when this is set (the
        /// `exit(self(), normal)` quirk).
        normal_kills: bool,
    },

    /// A monitor-down notification: the monitored process exited.
    ///
    /// Always converts to `{'DOWN', Ref, process, Pid, Reason}` in the
    /// message mailbox regardless of `trap_exit`.
    ///
    /// OTP: `erl_proc_sig_queue.h:178` -- `ERTS_SIG_Q_OP_MONITOR_DOWN` (2).
    /// Message shape: `erl_proc_sig_queue.c:1767`:
    /// `s_message = TUPLE5(hp, am_DOWN, s_ref, from_type, s_from, s_reason)`.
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
    /// When drained, the receiver removes `from` from its `links` set.
    ///
    /// OTP: `erl_proc_sig_queue.h:182` -- `ERTS_SIG_Q_OP_UNLINK` (6).
    Unlink {
        /// The PID of the process requesting the unlink.
        from: Pid,
    },

    /// A group-leader update: set `new_leader` as this process's group leader.
    ///
    /// Delivered via `DOP_GROUP_LEADER` from a remote peer. When drained, the
    /// receiver sets `process.group_leader = Some(new_leader)`.
    ///
    /// OTP: `erl_proc_sig_queue.h` `ERTS_SIG_Q_OP_GROUP_LEADER` (11).
    /// Emitted by `erts_proc_sig_send_group_leader`
    /// (`erl_proc_sig_queue.c:2970`); applied by `handle_group_leader`
    /// (`erl_proc_sig_queue.c:5299`) via `erts_set_group_leader`.
    ///
    /// # OTP citation
    ///
    /// `dist.c:2871-2882` (`DOP_GROUP_LEADER` handler):
    /// `erts_proc_sig_send_group_leader(NULL, to, from, NIL)` where
    /// `from = tuple[2]` (leader) and `to = tuple[3]` (member).
    SetGroupLeader {
        /// The new group leader pid.
        new_leader: Pid,
    },
}

// ---------------------------------------------------------------------------
// SignalQueue
// ---------------------------------------------------------------------------

/// Per-process signal queue.
///
/// Wraps a `VecDeque<Signal>`. At v0.3 this is single-threaded; the outer
/// queue for multi-scheduler concurrent delivery is a v0.5+ concern.
///
/// ## API contract
///
/// - `push(signal)`: enqueue a signal at the tail.
/// - `pop() -> Option<Signal>`: dequeue from the head (FIFO).
/// - `is_empty()`: true if no pending signals.
///
/// The interpreter drains the queue by calling `pop()` in a loop at each
/// `LoopRec` dispatch boundary. Draining stops when `pop()` returns `None`.
#[derive(Debug, Default)]
pub struct SignalQueue {
    inner: VecDeque<Signal>,
}

impl SignalQueue {
    /// Construct an empty signal queue.
    pub fn new() -> Self {
        Self {
            inner: VecDeque::new(),
        }
    }

    /// Enqueue a signal at the tail of the queue.
    pub fn push(&mut self, signal: Signal) {
        self.inner.push_back(signal);
    }

    /// Dequeue the next signal from the head of the queue.
    ///
    /// Returns `None` if the queue is empty.
    pub fn pop(&mut self) -> Option<Signal> {
        self.inner.pop_front()
    }

    /// Returns `true` if there are no pending signals.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Returns the number of pending signals.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Remove the first `Signal::Down` whose `ref_id` matches `target_ref`.
    ///
    /// Called by `demonitor(Ref, [flush])` to scrub an in-flight
    /// `Signal::Down` that was enqueued by `exit_process` before the
    /// observer could drain it.  Without this, a post-demonitor drain
    /// would still deliver the DOWN to the observer's mailbox, leaving
    /// a spurious message for the next `receive` -- the
    /// `gen_server:call` timeout-safety pattern's observed symptom.
    ///
    /// Only the FIRST matching signal is removed (a monitor ref is
    /// unique per active monitor; there is at most one `Signal::Down`
    /// per ref in a well-formed queue).
    ///
    /// OTP analogue: `demonitor(Ref, [flush])` scans both the inner
    /// message queue (for an already-converted DOWN term) and the outer
    /// signal queue (for a not-yet-processed `ERTS_SIG_Q_OP_MONITOR_DOWN`
    /// signal).  DREAM previously only scanned the mailbox; this method
    /// covers the signal-queue half.
    pub fn flush_down_signal(&mut self, target_ref: &ErlRef) {
        let mut found = false;
        let old = std::mem::take(&mut self.inner);
        for sig in old {
            if !found {
                if let Signal::Down { ref ref_id, .. } = sig {
                    if ref_id == target_ref {
                        found = true;
                        continue; // drop the first matching Down
                    }
                }
            }
            self.inner.push_back(sig);
        }
    }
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
    use dreamvm_term::Repr;
    let down_idx = atom_table.intern("DOWN").expect("atom table cap exceeded");
    let process_idx = atom_table
        .intern("process")
        .expect("atom table cap exceeded");
    Term(Repr::Tuple(vec![
        Term(Repr::Atom(down_idx)),
        Term(Repr::Ref(Ref::new(ref_id.clone()))),
        Term(Repr::Atom(process_idx)),
        Term(Repr::Pid(pid.clone())),
        reason,
    ]))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{Repr, Term};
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
        q.push(Signal::Unlink { from: pid.clone() });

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
        q.push(Signal::Unlink { from: make_pid() });
        assert_eq!(q.len(), 2);
        q.pop();
        assert_eq!(q.len(), 1);
    }

    // -----------------------------------------------------------------------
    // down_message construction
    // -----------------------------------------------------------------------

    #[test]
    fn down_message_has_correct_shape() {
        let at = AtomTable::default();
        let r = make_ref(42);
        let pid = make_pid();
        let reason = Term(Repr::Atom(at.intern("normal").expect("intern")));
        let msg = down_message(&r, &pid, reason.clone(), &at);

        // Expect a 5-tuple {'DOWN', Ref, process, Pid, Reason}.
        let Repr::Tuple(elems) = msg.into_repr() else {
            panic!("down_message must return a tuple");
        };
        assert_eq!(elems.len(), 5);
        let down_idx = at.intern("DOWN").expect("intern");
        assert!(
            matches!(&elems[0].0, Repr::Atom(a) if a == &down_idx),
            "first element must be 'DOWN'"
        );
        assert!(
            matches!(&elems[1].0, Repr::Ref(_)),
            "second element must be a ref"
        );
        let process_idx = at.intern("process").expect("intern");
        assert!(
            matches!(&elems[2].0, Repr::Atom(a) if a == &process_idx),
            "third element must be 'process'"
        );
        assert!(
            matches!(&elems[3].0, Repr::Pid(_)),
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
            },
            Signal::Down {
                ref_id: r.clone(),
                pid: pid.clone(),
                reason: Term(Repr::Nil),
            },
            Signal::Monitor {
                ref_id: r.clone(),
                by: pid.clone(),
            },
            Signal::Link { from: pid.clone() },
            Signal::Unlink { from: pid.clone() },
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
