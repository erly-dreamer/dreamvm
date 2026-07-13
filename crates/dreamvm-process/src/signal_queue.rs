//! Typed process signals and their drain decision tables.
//!
//! # What this module is
//!
//! OTP-faithful typed signals. BEAM distinguishes *messages* (opaque `Term`
//! values delivered to the message queue by the `receive` expression) from
//! *signals* (typed control operations the VM processes preemptively at receive
//! boundaries before scanning for messages). This module defines the `Signal`
//! enum, the message constructors (`down_message*`), and the shared drain
//! decision tables (`pending_fatal_exit_over`, `has_pending_observable_exit_over`,
//! `has_pending_trap_interrupt_exit_over`, `is_high_priority`). The per-process
//! queue that holds signals interleaved with messages in arrival order is the
//! unified [`crate::inbox::Inbox`].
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
//! The unified `Inbox` keeps kill-signal priority with a SEPARATE small queue
//! (`is_high_priority` routes into it):
//!
//! 1. **High-priority**: direct kill signals
//!    (`Signal::Exit { reason: Kill, link_exit: false }`). Drained before any
//!    arrival-ordered entry -- a direct `kill` legitimately preempts queued
//!    normal signals AND messages in OTP.
//! 2. **Arrival-ordered inbox**: all other signals interleaved with messages
//!    in arrival order.
//!
//! OTP reference: the ALTACT signal queue in OTP 27+ is the production
//! mechanism; DREAM uses the simpler model which has the same observable
//! kill-priority semantics without the full ALTACT infrastructure.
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

use dreamvm_term::{AtomIndex, Pid, Ref, Term};
use erly_symbols::Ref as ErlRef;

use crate::process::{MsgToken, SeqTraceToken};
use crate::signals::ExitReason;

/// The object reported in a process monitor's `DOWN` message.
///
/// A monitor placed directly on a pid reports that pid. A monitor placed on a
/// registered name reports `{Name, Node}` even if the name is later
/// unregistered or rebound to another process. Keeping this on the signal
/// makes the monitor's creation-time identity explicit instead of asking the
/// receiver to repeat a mutable name lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorObject {
    /// A monitor placed directly on a process pid.
    Pid(Pid),
    /// A monitor placed on a registered process name at a node.
    Name {
        /// Registered name from the original monitor target.
        name: AtomIndex,
        /// Node named by the original monitor target.
        node: AtomIndex,
    },
}

impl MonitorObject {
    /// Convert the stored monitor object into its BEAM term shape.
    pub fn into_term(self) -> Term {
        match self {
            Self::Pid(pid) => Term::pid(pid),
            Self::Name { name, node } => {
                Term::tuple2(Term::atom_indexed(name), Term::atom_indexed(node))
            }
        }
    }
}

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
        /// EEP-76 priority delivery flag. `true` only for a `[priority]` exit
        /// routed through an active *priority alias*
        /// (`exit(PrioAlias, R, [priority])` where `alias([priority])` minted the
        /// ref). When the receiver traps exits, the resulting
        /// `{'EXIT', From, Reason}` message is folded into the priority prefix
        /// ahead of ordinary mailbox traffic instead of at the arrival slot.
        ///
        /// `false` for every ordinary exit source: a plain-pid `exit/2` (the
        /// receiver never reads `X_PRIO` for a bare `ERTS_SIG_Q_OP_EXIT`), a
        /// direct kill, and link propagation (a link-exit's priority is derived
        /// at the receiver from its own `priority_links` -- see the
        /// `link_exit` drain path -- not carried on the signal). OTP reads the
        /// prio bit only in the alias-exit and link-exit branches
        /// (`erl_proc_sig_queue.c:4670` / `:4711`); this field mirrors the
        /// alias-exit leg, which the sender can resolve locally because the
        /// alias's priority-ness lives in the shared alias registry.
        priority: bool,
    },

    /// A monitor-down notification: the monitored process exited.
    ///
    /// Always converts to `{'DOWN', Ref, process, Object, Reason}` in the
    /// message mailbox regardless of `trap_exit`.
    ///
    /// A pid monitor carries [`MonitorObject::Pid`]. A registered-name monitor
    /// carries [`MonitorObject::Name`], preserving `{Name, Node}` after the name
    /// moves or the peer disconnects. The local exit walk still uses a direct
    /// mailbox delivery for its local-name fast path; distributed name monitors
    /// use this explicit object.
    ///
    /// OTP: `erl_proc_sig_queue.h:178` -- `ERTS_SIG_Q_OP_MONITOR_DOWN` (2).
    Down {
        /// The monitor reference originally issued by `monitor/2`.
        ref_id: ErlRef,
        /// The creation-time monitor object.
        object: MonitorObject,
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

    /// An incoming demonitor request: an observer is cancelling a monitor it
    /// holds on this process.
    ///
    /// When drained, the receiver removes `ref_id` from `monitors_in` (so a
    /// later exit no longer fires a DOWN to that observer). Carries no
    /// collectable term.
    ///
    /// This is the queued form of the cross-scheduler demonitor: the same-
    /// scheduler path mutates `monitors_in` directly under `&mut`, but a
    /// demonitor of a process homed on a *sibling* scheduler must ride the
    /// receiver's `Inbox` (ADR 0022 decoupled delivery) so it stays in per-sender
    /// arrival order behind the matching `Signal::Monitor` -- a split transport
    /// could apply the demonitor before the monitor and strand a live entry.
    ///
    /// OTP: `erl_proc_sig_queue.h` `ERTS_SIG_Q_OP_DEMONITOR`.
    Demonitor {
        /// The monitor reference being cancelled.
        ref_id: ErlRef,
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

    /// An alias-tagged message signal (`AliasRef ! Msg`, the OTP 24+
    /// `[alias|Ref]` reply target). The RECEIVER-SIDE half of DREAM's
    /// alias-message model: the alias-active decision is deferred to the
    /// owner's signal-queue conversion, in arrival order, exactly as OTP's
    /// `handle_altact_msg` (`erl_proc_sig_queue.c:6012-6046`) does.
    ///
    /// # Why this is a signal, not a committed mailbox message
    ///
    /// DREAM previously resolved the alias SENDER-SIDE at
    /// [`crate::ProcessTable::deliver_send_prio`]: on a live alias the message
    /// was committed straight to the owner's mailbox; on a dead alias it was
    /// dropped. That is benign single-stream, but it diverges from OTP under a
    /// migration-driven reorder of a `gen:call` DOWN vs its reply: OTP keeps the
    /// alias-active check RECEIVER-SIDE, so a monitor DOWN processed BEFORE the
    /// reply deactivates the `{alias, demonitor}` alias (see
    /// `alias_monitors_out` + `ProcessTable::remove_alias`, #173) and the later
    /// reply signal is DROPPED at conversion -- it never becomes a mailbox
    /// message. DREAM's sender-side commit had already delivered it, so the reply
    /// orphaned into `handle_info` (the serving-core `{[alias|Ref], _}` misroute).
    ///
    /// This variant restores OTP's model. The sender resolves the alias only to
    /// find the OWNER to route to (which inbox to enqueue into) and enqueues this
    /// signal; the owner's [`crate::inbox::Inbox`] drain re-checks the alias state
    /// (`resolve_alias`) at conversion time, in one arrival-ordered queue shared
    /// with the DOWN signal:
    ///
    /// - alias still active -> convert to the `msg` mailbox message at the
    ///   signal's arrival slot (OTP `convert_to_msg`, `*next_sig = msg`);
    /// - alias deactivated (a DOWN drained first) -> drop the message.
    ///
    /// OTP: `erl_proc_sig_queue.c:6012` `handle_altact_msg` -- the alias state is
    /// read from the receiver's own monitor tree at signal processing, and an
    /// inactive alias drops the message (`remove_nm_sig` + `erts_cleanup_messages`).
    AliasMsg {
        /// The alias reference the message was sent to. Re-checked against the
        /// node-global alias table at drain to decide convert-or-drop.
        alias: ErlRef,
        /// The message term to deliver if the alias is still active.
        msg: Term,
        /// The three-state seq_trace message token (PRESERVE / RESET / INSTALL),
        /// applied to the converted mailbox message exactly as the resident
        /// mailbox push would have (`MsgToken::from_user_send`).
        token: MsgToken,
        /// EEP-76 priority-alias delivery. `true` only when the `[priority]`
        /// option was passed AND the alias resolved to an active *priority
        /// alias* at send time (a priority alias loses its priority flag only by
        /// full deactivation, which drops the message entirely, so the resolved
        /// bit stays valid whenever the alias is still active at conversion).
        priority: bool,
    },
}

impl Signal {
    /// Detach every term payload before the signal enters cross-thread storage.
    #[cfg(feature = "unsafe-arena")]
    pub(crate) fn detach_for_transfer(&mut self) {
        fn detach(term: &mut Term) {
            *term = dreamvm_term::OffHeapTerm::detach(term).into_term();
        }
        fn detach_token(token: &mut SeqTraceToken) {
            detach(&mut token.label);
        }
        fn detach_msg_token(token: &mut MsgToken) {
            if let MsgToken::Token(token) = token {
                detach_token(token);
            }
        }

        match self {
            Signal::Exit {
                reason,
                trace_token,
                ..
            } => {
                if let ExitReason::Abnormal(term) = reason {
                    detach(term);
                }
                if let Some(token) = trace_token {
                    detach_token(token);
                }
            }
            Signal::Down { reason, .. } => detach(reason),
            Signal::SystemTask {
                request_id, kind, ..
            } => {
                detach(request_id);
                if let SystemTaskKind::Other(term) = kind {
                    detach(term);
                }
            }
            Signal::AliasMsg { msg, token, .. } => {
                detach(msg);
                detach_msg_token(token);
            }
            Signal::Monitor { .. }
            | Signal::Demonitor { .. }
            | Signal::Link { .. }
            | Signal::Unlink { .. }
            | Signal::UnlinkAck { .. }
            | Signal::SetGroupLeader { .. } => {}
        }
    }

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
        self.detach_for_transfer();
    }
}

// ---------------------------------------------------------------------------
// Priority helper
// ---------------------------------------------------------------------------

/// Scan `signals` (in drain order) for the first exit signal that would
/// *terminate* the owner, given its `trap_exit` flag.
///
/// The shared decision table behind [`crate::inbox::Inbox::pending_fatal_exit`],
/// which drives `is_process_alive/1`'s observed-liveness discipline
/// (`erts/emulator/beam/erl_bif_info.c:4078`): when the inspected process has
/// signals enqueued, OTP routes the alive-request *through* the signal queue so
/// any earlier exit signal is processed first; if that exit kills the process,
/// the alive-request observes a dead process and the BIF answers `false`. We
/// pre-compute that outcome here. Only the FIRST exit in drain order matters: a
/// fatal one kills the process before any later signal is reached; a non-fatal
/// exit (trapped, or a silently-consumed normal) is drained without dying, so
/// the scan continues. Per-reason decision (mirrors `deliver_exit_signal`):
///
/// | reason   | link_exit | trap_exit | fatal? |
/// |----------|-----------|-----------|--------|
/// | normal   | any       | false     | no (silently consumed, unless normal_kills) |
/// | normal   | any       | true      | no (becomes a message) |
/// | abnormal | any       | false     | YES |
/// | abnormal | any       | true      | no (becomes a message) |
/// | kill     | false     | any       | YES (direct kill bypasses trap_exit) |
/// | kill     | true      | true      | no (trappable, becomes a message) |
/// | kill     | true      | false     | YES |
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
/// This is the shared decision table behind
/// [`crate::inbox::Inbox::has_pending_observable_exit`]. It is used for native
/// fibers whose trap represents a mailbox wait: a trapped exit becomes a
/// message and therefore makes that wait ready. Ordinary I/O traps use
/// [`has_pending_trap_interrupt_exit_over`] instead, because linked exits must
/// remain ordered behind the operation. This table extends
/// [`pending_fatal_exit_over`] by additionally returning `true` for a trapped
/// exit. A silently consumed `normal` exit is not observable, so the scan
/// continues past it.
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

/// Whether a queued exit should interrupt a process parked in an ordinary I/O
/// trap.
///
/// Fatal exits always interrupt so the process dies without running its
/// continuation. A non-fatal direct `exit/2` also interrupts: DREAM retains
/// that prompt-shutdown extension for supervised accept loops. A trapped
/// linked exit does not interrupt. OTP keeps linked lifecycle signals ordered
/// behind the in-flight operation; abandoning a send when its linked child
/// exits can turn a successfully-written response into `{error, closed}` and
/// close the socket before the protocol writes its terminator.
pub(crate) fn has_pending_trap_interrupt_exit_over<'a>(
    signals: impl Iterator<Item = &'a Signal>,
    trap_exit: bool,
) -> bool {
    for signal in signals {
        let Signal::Exit {
            reason,
            link_exit,
            normal_kills,
            ..
        } = signal
        else {
            continue;
        };

        if !link_exit {
            return true;
        }

        if !trap_exit
            && match reason {
                ExitReason::Normal => *normal_kills,
                ExitReason::Abnormal(_) | ExitReason::Kill => true,
            }
        {
            return true;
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
                priority: false,
            },
            Signal::Down {
                ref_id: r.clone(),
                object: MonitorObject::Pid(pid.clone()),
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
            priority: false,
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
