//! Typed process signals and their drain decision tables.
//!
//! BEAM distinguishes opaque messages from typed control operations such as
//! links, monitors, exits, and group-leader changes. [`Signal`] represents those
//! operations until the receiving process drains them. The per-process
//! [`crate::Inbox`] holds ordinary signals and messages in one arrival-ordered
//! stream, so a signal that becomes an `EXIT` or `DOWN` message keeps its
//! original position.
//!
//! A direct untrappable `kill` is the exception: `is_high_priority` places it in
//! the inbox's small priority lane so it can preempt ordinary work. The other
//! decision helpers in this module classify fatal and observable exits without
//! owning a second queue.
//!
//! Signal shapes and conversion rules follow OTP's `erl_proc_sig_queue`.
//! Distributed producers route the same typed values through scheduler and
//! process-table seams; the network transport remains above this crate.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::ExecutionWord;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_term::{AtomIndex, Pid, Port, Ref};

#[cfg(feature = "term-heap-kernel-migration")]
use crate::inbox::{ResidentInboxMsgToken, ResidentSeqTraceToken};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::process::{MsgToken, SeqTraceToken};
use crate::signals::ExitReason;

/// Opaque resident slot retained by one accepted process signal.
///
/// The word has no public projection or constructor. The future destination
/// installer may mint this wrapper only after the exact ProcessHeap commit;
/// signal constructors outside this crate therefore cannot manufacture an
/// unrooted resident address.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSignalRoot {
    word: ExecutionWord,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentSignalRoot {
    pub(crate) fn unpublished(word: ExecutionWord) -> Self {
        Self { word }
    }

    pub(crate) fn word_mut(&mut self) -> &mut ExecutionWord {
        &mut self.word
    }

    pub(crate) fn word(&self) -> ExecutionWord {
        self.word
    }
}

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

impl From<dreamvm_resources::CrossSchedMonitorObject> for MonitorObject {
    fn from(object: dreamvm_resources::CrossSchedMonitorObject) -> Self {
        match object {
            dreamvm_resources::CrossSchedMonitorObject::Pid(pid) => Self::Pid(pid),
            dreamvm_resources::CrossSchedMonitorObject::Name { name, node } => {
                Self::Name { name, node }
            }
        }
    }
}

impl From<MonitorObject> for dreamvm_resources::CrossSchedMonitorObject {
    fn from(object: MonitorObject) -> Self {
        match object {
            MonitorObject::Pid(pid) => Self::Pid(pid),
            MonitorObject::Name { name, node } => Self::Name { name, node },
        }
    }
}

impl MonitorObject {
    /// Compile-time ownership contract for a monitor's visible identity.
    pub(crate) fn assert_gc_field_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Name { name, node } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
            }
        }
    }

    /// Convert the stored monitor object into its BEAM term shape.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// The kind of system task carried by [`Signal::SystemTask`].
///
/// The payload is fully validated before the signal is queued. Keeping only
/// executable variants here prevents an unknown request from reaching the
/// target and being mistaken for completed work.
///
/// OTP: `erts_proc_sig_send_rpc_request`; request tuple shapes from
/// `erts_internal.erl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemTaskKind {
    /// `{garbage_collect, RequestId, Type}`: collect the target process.
    GarbageCollect {
        /// Whether OTP requested a minor collection hint or a full sweep.
        mode: crate::GcRequest,
    },

    /// `{check_process_code, RequestId, Module}`: check whether the target
    /// process has stack frames in the old-code version of `Module`.
    CheckProcessCode {
        /// The module whose old generation the target is scanned against.
        module: dreamvm_term::AtomIndex,
    },
}

impl SystemTaskKind {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::GarbageCollect { mode } => {
                let _: &crate::GcRequest = mode;
            }
            Self::CheckProcessCode { module } => {
                let _: &AtomIndex = module;
            }
        }
        let _: fn(&crate::GcRequest) = crate::GcRequest::assert_gc_field_contract;
    }
}

// ---------------------------------------------------------------------------
// Signal
// ---------------------------------------------------------------------------

/// Authority class retained by one selected process-exit signal.
///
/// Local producers must prove that the source PID belongs to the current VM
/// when the signal is folded. Distribution ingress validates its remote
/// source against the connection before publication and retains that distinct
/// qualification here, so the later owner-local fold does not mistake a
/// legitimate external PID for an unvalidated local source.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSignalExitOrigin {
    /// A VM-local producer whose source PID must validate against this VM.
    LocalSource,
    /// An external source already validated by distribution ingress.
    ValidatedInboundDistribution,
}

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
#[derive(Debug)]
#[cfg_attr(not(feature = "term-heap-kernel-migration"), derive(Clone))]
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
    /// `kill`.
    ///
    /// `normal_kills` mirrors the `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag. It
    /// is set only by the `exit/2` self-exit quirk: a process sending an exit
    /// signal with reason `normal` to itself while not trapping exits terminates
    /// with reason `normal` (the `exit2_suicide` argument of
    /// `send_exit_signal_bif`). Every other producer (link propagation, `exit/2`
    /// to another process) leaves it `false`, so a normal exit is silently
    /// consumed by a non-trapping target.
    ///
    /// OTP: `ERTS_SIG_Q_OP_EXIT` (0) and `ERTS_SIG_Q_OP_EXIT_LINKED` (1).
    Exit {
        /// The PID that sent or originated the exit signal.
        from: Pid,
        /// The authority which qualified `from` before this signal entered the
        /// destination-owned queue.
        #[cfg(feature = "term-heap-kernel-migration")]
        origin: ResidentSignalExitOrigin,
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
        /// `push_with_token`, matching OTP's `ERL_MESSAGE_TOKEN` mechanism for
        /// `DOP_EXIT_TT`.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        trace_token: Option<SeqTraceToken>,
        /// Resident sequential-trace token installed in the receiver heap.
        #[cfg(feature = "term-heap-kernel-migration")]
        trace_token: Option<ResidentSeqTraceToken>,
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
        /// at the receiver from its own `priority_links`, see the `link_exit`
        /// drain path, not carried on the signal). OTP reads the prio bit only
        /// in the alias-exit and link-exit branches; this field mirrors the
        /// alias-exit leg, which the sender can resolve locally because the
        /// alias's priority-ness lives in the shared alias registry.
        priority: bool,
    },

    /// An exit signal whose source is a port rather than a process.
    ///
    /// A port `badsig` uses the same receiver-owned `trap_exit` decision as a
    /// process exit, but a trapped signal converts to
    /// `{'EXIT', Port, Reason}`. Keeping it typed preserves its arrival slot and
    /// prevents the lower process table from performing scheduler teardown.
    PortExit {
        /// The port that originated the exit.
        from: Port,
        /// The exit reason.
        reason: ExitReason,
    },

    /// A monitor-down notification: the monitored process exited.
    ///
    /// Always converts to `{'DOWN', Ref, process, Object, Reason}` in the
    /// message mailbox regardless of `trap_exit`.
    ///
    /// A pid monitor carries [`MonitorObject::Pid`]. A registered-name monitor
    /// carries [`MonitorObject::Name`], preserving `{Name, Node}` after the name
    /// moves or the peer disconnects. Local pid and name monitors both use this
    /// ordinary signal path; distributed name monitors use the same explicit
    /// object after the connection owner resolves their retained identity.
    ///
    /// OTP: `ERTS_SIG_Q_OP_MONITOR_DOWN` (2).
    Down {
        /// The monitor reference originally issued by `monitor/2`.
        ref_id: Ref,
        /// The creation-time monitor object.
        object: MonitorObject,
        /// The exit reason of the monitored process.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: Term,
        /// Resident monitor-down reason.
        #[cfg(feature = "term-heap-kernel-migration")]
        reason: ResidentSignalRoot,
        /// Optional selected custom first element for this one-shot DOWN.
        #[cfg(feature = "term-heap-kernel-migration")]
        tag: Option<ResidentSignalRoot>,
    },

    /// An incoming monitor request: another process wants to monitor this one.
    ///
    /// When drained, the receiver records the monitor in `monitors_in`.
    ///
    /// OTP: `ERTS_SIG_Q_OP_MONITOR` (3).
    Monitor {
        /// The monitor reference issued by the observer.
        ref_id: Ref,
        /// The PID of the monitoring process (the observer).
        by: Pid,
        /// Registered name used to create this local monitor, when any.
        registered_name: Option<AtomIndex>,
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
    /// receiver's `Inbox` (decoupled delivery) so it stays in per-sender arrival
    /// order behind the matching `Signal::Monitor`; a split transport could
    /// apply the demonitor before the monitor and strand a live entry.
    ///
    /// OTP: `ERTS_SIG_Q_OP_DEMONITOR`.
    Demonitor {
        /// The monitor reference being cancelled.
        ref_id: Ref,
    },

    /// A link request: `from` is asking to establish a link.
    ///
    /// When drained, the receiver inserts `from` into its `links` set.
    ///
    /// OTP: `ERTS_SIG_Q_OP_LINK` (5).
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
    /// OTP: `ERTS_SIG_Q_OP_UNLINK` (6), sent by `erts_proc_sig_send_unlink`.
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
    /// OTP: `ERTS_SIG_Q_OP_UNLINK_ACK` (17), sent by
    /// `erts_proc_sig_send_unlink_ack`.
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
    /// tasks that must run against the target's own state. The reply is sent
    /// only after the requested work has completed.
    ///
    /// OTP: `erts_proc_sig_send_rpc_request` and the `request_system_task/3,4`
    /// entry point in `erts_internal`.
    SystemTask {
        /// The request identifier (an opaque term, usually a `Ref`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        request_id: Term,
        /// Resident opaque request identifier.
        #[cfg(feature = "term-heap-kernel-migration")]
        request_id: ResidentSignalRoot,
        /// The PID that receives the tagged result tuple.
        requester: Pid,
        /// The kind of system task being requested.
        kind: SystemTaskKind,
    },

    /// VM-private canonical code check used by selected purge orchestration.
    ///
    /// The request carries no process term. Its allocation-complete reply
    /// route returns the boolean only through the purge caller's exact arrival.
    #[cfg(feature = "term-heap-kernel-migration")]
    InternalSystemTask {
        /// Canonical target-owned system task.
        kind: SystemTaskKind,
        /// Default-false caller reply retained until target service or exit.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Ordered liveness request for selected `erlang:is_process_alive/1`.
    ///
    /// Draining this rootless request after every older signal proves that the
    /// target survived the prefix observed by the caller. The request retains
    /// its prebuilt caller route and defaults to `false` until the target marks
    /// it alive immediately before stable reply publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    IsProcessAlive {
        /// Allocation-complete stable reply retained until target service.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Caller-owned completion of one selected ordered liveness request.
    ///
    /// This signal is admitted through the requester's arrival authority. Its
    /// fold is the only live protocol path that completes the waiting future.
    #[cfg(feature = "term-heap-kernel-migration")]
    ProcessLivenessReply {
        /// Unique reply terminal carrying the selected Boolean result.
        fence: dreamvm_resources::ProcessLivenessReplyFence,
    },

    /// Ordered selected `process_info(OtherPid, Key)` request.
    ///
    /// Request values are immutable [`dreamvm_term::OwnedTerm`] roles inside
    /// `items`. The target retains the prebuilt caller reply until it serves the
    /// snapshot or exits, so either terminal reaches the same stable caller
    /// ingress in signal order.
    #[cfg(feature = "term-heap-kernel-migration")]
    IntrospectRequest {
        /// Snapshot keys and process-independent request values.
        items: dreamvm_resources::IntrospectItems,
        /// Default-`undefined` reply prepared against the caller's producer.
        reply: crate::PreparedResidentSignalDelivery,
        /// Rootless lexical self-call status correction.
        observe_self_as_running: bool,
    },

    /// Caller-owned completion of one selected process-introspection request.
    #[cfg(feature = "term-heap-kernel-migration")]
    IntrospectReply {
        /// Unique terminal carrying either `undefined` or one detached result.
        fence: dreamvm_resources::ResidentIntrospectReplyFence,
    },

    /// Ordered target-side commit for selected `inet:controlling_process/2`.
    ///
    /// The old owner publishes this only after forwarding every matching
    /// mailbox message ahead of the ownership cutoff. Serving the signal while
    /// the target is resident commits the passive provider authority to this
    /// process. Dropping the signal on target exit leaves the provider passive
    /// under the old owner and completes the caller with `badarg`.
    #[cfg(feature = "term-heap-kernel-migration")]
    InetControlOwnerGrant {
        /// Move-only passive socket authority and caller acknowledgement.
        grant: dreamvm_resources::inet_control::SelectedInetControlGrant,
    },

    /// An alias-tagged message signal (`AliasRef ! Msg`, the OTP 24+
    /// `[alias|Ref]` reply target). The RECEIVER-SIDE half of DREAM's
    /// alias-message model: the alias-active decision is deferred to the
    /// owner's signal-queue conversion, in arrival order, exactly as OTP's
    /// `handle_altact_msg` does.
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
    /// OTP: `handle_altact_msg`. The alias state is read from the receiver's
    /// own monitor tree at signal processing, and an inactive alias drops the
    /// message (`remove_nm_sig` + `erts_cleanup_messages`).
    AliasMsg {
        /// The alias reference the message was sent to. Re-checked against the
        /// node-global alias table at drain to decide convert-or-drop.
        alias: dreamvm_term::Ref,
        /// The message term to deliver if the alias is still active.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: Term,
        /// Resident alias message payload.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: ResidentSignalRoot,
        /// The three-state seq_trace message token (PRESERVE / RESET / INSTALL),
        /// applied to the converted mailbox message exactly as the resident
        /// mailbox push would have (`MsgToken::from_user_send`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        token: MsgToken,
        /// Resident three-state token installed beside the payload.
        #[cfg(feature = "term-heap-kernel-migration")]
        token: ResidentInboxMsgToken,
        /// EEP-76 priority-alias delivery. `true` only when the `[priority]`
        /// option was passed AND the alias resolved to an active *priority
        /// alias* at send time (a priority alias loses its priority flag only by
        /// full deactivation, which drops the message entirely, so the resolved
        /// bit stays valid whenever the alias is still active at conversion).
        priority: bool,
    },

    /// Placeholder for a mailbox message whose process-heap payload is being
    /// built across bounded owner turns.
    ///
    /// The builder itself lives on the target [`crate::Process`]; this signal
    /// carries only its process-local id so cloning and transfer never move a
    /// partially-built heap term. Signal conversion replaces this exact inbox
    /// slot, preserving arrival order relative to later messages and signals.
    #[doc(hidden)]
    DeferredMessage { id: u64 },

    /// Rootless arrival-order placeholder for one process-owned signal fold.
    ///
    /// The original signal and all of its resident roots live in the owning
    /// process's cold signal-fold holder while this marker occupies the exact
    /// inbox slot. A bounded owner turn either advances that holder or restores
    /// the original signal without changing queue order.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    ResidentSignalFold { generation: core::num::NonZeroU64 },
}

/// Resident term roles retained by one accepted process signal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignalExecutionRootKind {
    ExitReason,
    SeqTraceLabel,
    DownTag,
    DownReason,
    SystemTaskRequestId,
    AliasMessage,
    AliasSeqTraceLabel,
}

impl Signal {
    /// Compile-time ownership contract for every signal field retained by an
    /// inbox. Legacy arms are detached before enqueue; migration arms retain
    /// opaque resident roots visited through the owning inbox.
    pub(crate) fn assert_detached_root_contract(&self) {
        match self {
            Self::Exit {
                from,
                #[cfg(feature = "term-heap-kernel-migration")]
                origin,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => {
                let _: &Pid = from;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentSignalExitOrigin = origin;
                let _: &ExitReason = reason;
                let _: &bool = link_exit;
                let _: &bool = normal_kills;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Option<SeqTraceToken> = trace_token;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &Option<ResidentSeqTraceToken> = trace_token;
                let _: &bool = priority;
            }
            Self::PortExit { from, reason } => {
                let _: &Port = from;
                let _: &ExitReason = reason;
            }
            Self::Down {
                ref_id,
                object,
                reason,
                #[cfg(feature = "term-heap-kernel-migration")]
                tag,
            } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Term = reason;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentSignalRoot = reason;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &Option<ResidentSignalRoot> = tag;
            }
            Self::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                let _: &Ref = ref_id;
                let _: &Pid = by;
                let _: &Option<AtomIndex> = registered_name;
            }
            Self::Demonitor { ref_id } => {
                let _: &Ref = ref_id;
            }
            Self::Link { from } => {
                let _: &Pid = from;
            }
            Self::Unlink { from, id } | Self::UnlinkAck { from, id } => {
                let _: &Pid = from;
                let _: &u64 = id;
            }
            Self::SetGroupLeader { new_leader } => {
                let _: &Pid = new_leader;
            }
            Self::SystemTask {
                request_id,
                requester,
                kind,
            } => {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Term = request_id;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentSignalRoot = request_id;
                let _: &Pid = requester;
                let _: &SystemTaskKind = kind;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::InternalSystemTask { kind, reply } => {
                let _: &SystemTaskKind = kind;
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IsProcessAlive { reply } => {
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ProcessLivenessReply { fence } => {
                let _: &dreamvm_resources::ProcessLivenessReplyFence = fence;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => {
                let _: &dreamvm_resources::IntrospectItems = items;
                let _: &crate::PreparedResidentSignalDelivery = reply;
                let _: &bool = observe_self_as_running;
                let _: fn(&dreamvm_resources::IntrospectItems) =
                    dreamvm_resources::IntrospectItems::assert_detached_root_contract;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::IntrospectReply { fence } => {
                let _: &dreamvm_resources::ResidentIntrospectReplyFence = fence;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::InetControlOwnerGrant { grant } => {
                let _: &dreamvm_resources::inet_control::SelectedInetControlGrant = grant;
            }
            Self::AliasMsg {
                alias,
                msg,
                token,
                priority,
            } => {
                let _: &Ref = alias;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &Term = msg;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentSignalRoot = msg;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _: &MsgToken = token;
                #[cfg(feature = "term-heap-kernel-migration")]
                let _: &ResidentInboxMsgToken = token;
                let _: &bool = priority;
            }
            Self::DeferredMessage { id } => {
                let _: &u64 = id;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::ResidentSignalFold { generation } => {
                let _: &core::num::NonZeroU64 = generation;
            }
        }
        let _: fn(&ExitReason) = ExitReason::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&SeqTraceToken) = SeqTraceToken::assert_gc_field_contract;
        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&SystemTaskKind) = SystemTaskKind::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&MsgToken) = MsgToken::assert_gc_field_contract;
    }

    /// Count every resident execution-word role owned by this signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn execution_root_count(&self, mut count: impl FnMut(SignalExecutionRootKind)) {
        match self {
            Self::Exit {
                reason,
                trace_token,
                ..
            } => {
                if matches!(reason, ExitReason::Abnormal(_)) {
                    count(SignalExecutionRootKind::ExitReason);
                }
                if trace_token.is_some() {
                    count(SignalExecutionRootKind::SeqTraceLabel);
                }
            }
            Self::PortExit { reason, .. } => {
                if matches!(reason, ExitReason::Abnormal(_)) {
                    count(SignalExecutionRootKind::ExitReason);
                }
            }
            Self::Down { tag, .. } => {
                if tag.is_some() {
                    count(SignalExecutionRootKind::DownTag);
                }
                count(SignalExecutionRootKind::DownReason);
            }
            Self::SystemTask { .. } => count(SignalExecutionRootKind::SystemTaskRequestId),
            Self::AliasMsg { token, .. } => {
                count(SignalExecutionRootKind::AliasMessage);
                if matches!(token, ResidentInboxMsgToken::Token(_)) {
                    count(SignalExecutionRootKind::AliasSeqTraceLabel);
                }
            }
            Self::Monitor { .. }
            | Self::Demonitor { .. }
            | Self::Link { .. }
            | Self::Unlink { .. }
            | Self::UnlinkAck { .. }
            | Self::SetGroupLeader { .. }
            | Self::InternalSystemTask { .. }
            | Self::IsProcessAlive { .. }
            | Self::ProcessLivenessReply { .. }
            | Self::IntrospectRequest { .. }
            | Self::IntrospectReply { .. }
            | Self::InetControlOwnerGrant { .. }
            | Self::DeferredMessage { .. }
            | Self::ResidentSignalFold { .. } => {}
        }
    }

    /// Visit every resident execution-word role owned by this signal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn visit_execution_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(SignalExecutionRootKind, &'roots mut ExecutionWord),
    ) {
        match self {
            Self::Exit {
                reason,
                trace_token,
                ..
            } => {
                if let ExitReason::Abnormal(reason) = reason {
                    visit(SignalExecutionRootKind::ExitReason, reason.word_mut());
                }
                if let Some(token) = trace_token {
                    token.metadata.retain_scalar_contract();
                    visit(SignalExecutionRootKind::SeqTraceLabel, &mut token.label);
                }
            }
            Self::PortExit { reason, .. } => {
                if let ExitReason::Abnormal(reason) = reason {
                    visit(SignalExecutionRootKind::ExitReason, reason.word_mut());
                }
            }
            Self::Down { reason, tag, .. } => {
                if let Some(tag) = tag {
                    visit(SignalExecutionRootKind::DownTag, tag.word_mut());
                }
                visit(SignalExecutionRootKind::DownReason, reason.word_mut());
            }
            Self::SystemTask { request_id, .. } => {
                visit(
                    SignalExecutionRootKind::SystemTaskRequestId,
                    request_id.word_mut(),
                );
            }
            Self::AliasMsg { msg, token, .. } => {
                visit(SignalExecutionRootKind::AliasMessage, msg.word_mut());
                if let ResidentInboxMsgToken::Token(token) = token {
                    token.metadata.retain_scalar_contract();
                    visit(
                        SignalExecutionRootKind::AliasSeqTraceLabel,
                        &mut token.label,
                    );
                }
            }
            Self::Monitor { .. }
            | Self::Demonitor { .. }
            | Self::Link { .. }
            | Self::Unlink { .. }
            | Self::UnlinkAck { .. }
            | Self::SetGroupLeader { .. }
            | Self::InternalSystemTask { .. }
            | Self::IsProcessAlive { .. }
            | Self::ProcessLivenessReply { .. }
            | Self::IntrospectRequest { .. }
            | Self::IntrospectReply { .. }
            | Self::InetControlOwnerGrant { .. }
            | Self::DeferredMessage { .. }
            | Self::ResidentSignalFold { .. } => {}
        }
    }

    /// Detach every term payload before the signal enters cross-thread storage.
    #[cfg(all(feature = "unsafe-arena", not(feature = "term-heap-kernel-migration")))]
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
            Signal::PortExit { reason, .. } => {
                if let ExitReason::Abnormal(term) = reason {
                    detach(term);
                }
            }
            Signal::Down { reason, .. } => detach(reason),
            Signal::SystemTask { request_id, .. } => {
                detach(request_id);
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
            | Signal::SetGroupLeader { .. }
            | Signal::DeferredMessage { .. } => {}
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
    #[cfg(all(feature = "unsafe-arena", not(feature = "term-heap-kernel-migration")))]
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
/// which drives `is_process_alive/1`'s observed-liveness discipline: when the
/// inspected process has signals enqueued, OTP routes the alive-request
/// *through* the signal queue so any earlier exit signal is processed first;
/// if that exit kills the process, the alive-request observes a dead process
/// and the BIF answers `false`. We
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
        if let Signal::PortExit { reason, .. } = sig {
            match reason {
                ExitReason::Normal => {}
                #[cfg(feature = "term-heap-kernel-migration")]
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed
                    if !trap_exit =>
                {
                    return true;
                }
                ExitReason::Abnormal(_) | ExitReason::Kill if !trap_exit => return true,
                #[cfg(feature = "term-heap-kernel-migration")]
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed => {}
                ExitReason::Abnormal(_) | ExitReason::Kill => {}
            }
            continue;
        }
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
                #[cfg(feature = "term-heap-kernel-migration")]
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed => {
                    if !trap_exit {
                        return true;
                    }
                }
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
        if let Signal::PortExit { reason, .. } = sig {
            if trap_exit || !reason.is_normal() {
                return true;
            }
            continue;
        }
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
                #[cfg(feature = "term-heap-kernel-migration")]
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed => {
                    return true;
                }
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
        if let Signal::PortExit { reason, .. } = signal {
            if !reason.is_normal() && !trap_exit {
                return true;
            }
            continue;
        }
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
                #[cfg(feature = "term-heap-kernel-migration")]
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed => true,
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
/// OTP builds the DOWN message as `TUPLE5(hp, am_DOWN, s_ref, from_type,
/// s_from, s_reason)` where `from_type = am_process`.
///
/// Called by the interpreter's signal-drain loop when it converts a
/// `Signal::Down` into a mailbox message.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn down_message(
    ref_id: &Ref,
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
/// the DOWN names the registered name rather than the resolved pid. Use
/// [`name_node_object`] to build the `{Name, node()}` tuple.
///
/// OTP builds `TUPLE5(am_DOWN, s_ref, am_process, object, s_reason)`:
/// `object` is the pid for a pid-target monitor or `{Name, Node}` for a
/// name-target one.
///
/// # Panics
///
/// Panics if interning the `DOWN` atom returns
/// [`AtomTableError::CapExceeded`](dreamvm_atom_table::AtomTableError::CapExceeded).
/// `DOWN` is a fixed short literal, so this can only happen if `atom_table`'s
/// per-VM cap is already exhausted by unrelated dynamic-atom creation --
/// a real, if rare, exhaustion condition rather than a caller-controlled
/// contract violation. Note that `AtomTableError::CapExceeded`'s own doc
/// says DREAM is meant to report this bound to the runtime caller as
/// `system_limit` rather than abort; this call site does not yet do that
/// (see the inline comment at the `intern` call).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn down_message_with_object(
    ref_id: &Ref,
    object: Term,
    reason: Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Term {
    // NOTE(doc-sweep): this `expect` turns a legitimate, documented
    // `AtomTableError::CapExceeded` into a panic instead of the
    // `system_limit` surfacing the error type's own doc comment says DREAM
    // should give the runtime caller. `DOWN` is a fixed literal so this is
    // reachable only under atom-table exhaustion, not caller misuse, but it
    // is a real resource condition, not an internal invariant. Flagged, not
    // fixed, per the doc-sweep's stay-in-scope rule.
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
///
/// # Panics
///
/// Panics if interning the `process` atom returns
/// [`AtomTableError::CapExceeded`](dreamvm_atom_table::AtomTableError::CapExceeded),
/// under the same atom-table-exhaustion condition documented on
/// [`down_message_with_object`] (see that function's `# Panics` for the
/// full explanation, which applies here unchanged).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn down_message_with_object_tagged(
    ref_id: &Ref,
    tag: Term,
    object: Term,
    reason: Term,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Term {
    // NOTE(doc-sweep): same `system_limit`-vs-panic gap as
    // `down_message_with_object`'s `DOWN` intern above; see its comment.
    let process_idx = atom_table
        .intern("process")
        .expect("atom table cap exceeded");
    Term::tuple(vec![
        tag,
        Term::reference(ref_id.clone()),
        Term::atom_indexed(process_idx),
        object,
        reason,
    ])
}

/// Build the `{Name, node()}` 2-tuple a name-target monitor's DOWN carries as
/// its `Object`.
///
/// `name` is the registered name atom (already interned, as an `AtomIndex`);
/// `node` is the live node name atom. OTP delivers this exact 2-tuple as the
/// DOWN object for `monitor(process, RegisteredName)`
/// (`erl_proc_sig_queue.c::handle_monitor_down`, the `mdp->u.name` branch),
/// both on the synchronous noproc DOWN (unregistered name) and on the DOWN
/// fired when the resolved pid later exits.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{ReprOwned, ReprView, Term};
    use erly_symbols::Atom;

    fn identity_domain() -> &'static dreamvm_term::VmIdentityDomain {
        use std::sync::OnceLock;
        static DOMAIN: OnceLock<dreamvm_term::VmIdentityDomain> = OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    fn make_ref(n: u32) -> Ref {
        identity_domain()
            .mint_ref_words(&[n])
            .expect("valid local ref")
    }

    fn make_pid() -> Pid {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        identity_domain()
            .classify_pid(erly_symbols::Pid::new(node, 1, 0, 0), None)
            .expect("valid local pid")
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
                registered_name: None,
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
                kind: SystemTaskKind::GarbageCollect {
                    mode: crate::GcRequest::Major,
                },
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
