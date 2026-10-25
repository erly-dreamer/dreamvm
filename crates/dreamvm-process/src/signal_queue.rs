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

use dreamvm_term::ExecutionWord;

use dreamvm_term::{AtomIndex, Pid, Port, Ref};

use crate::inbox::{InboxMessageDataMode, ResidentInboxMsgToken, ResidentSeqTraceToken};

use crate::signals::ExitReason;

/// Scalar observation served only by the target resident owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessBooleanQuery {
    /// Whether the target survived every older signal.
    Alive,
    /// Whether the live target has the immutable system-process classification.
    SystemProcess,
}

/// Rootless suspension operation served by the target's sole owner.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ProcessSuspensionControl {
    /// A caller-side `unless_suspending` decision selects the increment once.
    Suspend { increment: bool, asynchronous: bool },
    /// Release one caller hold.
    Resume,
}

/// Opaque resident slot retained by one accepted process signal.
///
/// The word has no public projection or constructor. The future destination
/// installer may mint this wrapper only after the exact ProcessHeap commit;
/// signal constructors outside this crate therefore cannot manufacture an
/// unrooted resident address.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSignalRoot {
    word: ExecutionWord,
}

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

/// Captured storage facts for an alias message carried by a typed signal.
///
/// The mode and optional Fragment receipt travel with the original alias
/// signal until it either becomes an Inbox message or is retired.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSignalMessageData {
    pub(crate) data_mode: InboxMessageDataMode,
    pub(crate) fragment_words: u32,
    pub(crate) fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
}

impl ResidentSignalMessageData {
    /// Prepare a signal-carried message before its exact copy placement is
    /// known.
    #[doc(hidden)]
    pub const fn empty(data_mode: InboxMessageDataMode) -> Self {
        Self {
            data_mode,
            fragment_words: 0,
            fragment_span: None,
        }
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
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSignalExitOrigin {
    /// A VM-local producer whose source PID must validate against this VM.
    LocalSource,
    /// A failed selected link whose source must match an exact active caller link.
    SelectedLinkFailure,
    /// An external source already validated by distribution ingress.
    ValidatedInboundDistribution,
    /// A local sender retaining the alias for receiver-side qualification.
    LocalAlias(Ref),
    /// Distribution ingress retaining the authored alias until handling.
    ValidatedInboundAlias(Ref),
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
#[allow(
    clippy::large_enum_variant,
    reason = "prepared reply receipts retain their exact owners without a second fallible allocation"
)]
pub enum Signal {
    /// Ordered save-end boundary for a canonical implicit reply receive.
    #[doc(hidden)]
    ImplicitReceiveMarker { reference: Ref },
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
        origin: ResidentSignalExitOrigin,
        /// The exit reason.
        reason: ExitReason,
        /// Whether this signal originated from link propagation (true) or a
        /// direct `exit/2` BIF call (false).
        link_exit: bool,
        /// The `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag.
        normal_kills: bool,

        /// Resident sequential-trace token installed in the receiver heap.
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

        /// Resident monitor-down reason.
        reason: ResidentSignalRoot,
        /// Optional selected custom first element for this one-shot DOWN.
        tag: Option<ResidentSignalRoot>,
    },

    /// Persistent clock-service notification, retaining its original ingress slot.
    /// The receiver qualifies the active time-offset origin before conversion;
    /// conversion never consumes that monitor or its custom tag owner.
    TimeOffsetChange {
        /// Exact persistent outgoing monitor reference.
        ref_id: Ref,
        /// Canonical integer offset installed in the receiving owner.
        offset: ResidentSignalRoot,
        /// Original custom monitor tag, when supplied by the observer.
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
        /// Session-scoped trace changes applied immediately before this link.
        trace_inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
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

    /// Change the leader under the target owner and publish its prepared reply.
    GroupLeaderRequest {
        /// Canonical leader identity retained through ordered signal delivery.
        new_leader: Pid,
        /// Preadmitted reference-correlated result, initially `badarg`.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Retain a parsed trace mutation for the exact target-owner service.
    /// No resident word enters ingress; module tracer state remains owned.
    SelectedTraceChange {
        /// Move-only request and unique caller completion producer.
        request: crate::SelectedTraceChangeRequest,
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
        /// Resident opaque request identifier.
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
    InternalSystemTask {
        /// Canonical target-owned system task.
        kind: SystemTaskKind,
        /// Default-false caller reply retained until target service or exit.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Copy one actually retired literal area under this target owner.
    ///
    /// This rootless internal task has no requester or process-term reply. Its
    /// exact source remains owned through service, retry, and target exit.
    LiteralRelease {
        /// Exact immutable source closed by its publication authority.
        area: dreamvm_term::ResidentLiteralArea,
        /// Original publication family, preserving persistent request ordering.
        kind: crate::RuntimeLiteralReleaseKind,
        /// Exact message prefixes that precede this signal in the receiver.
        /// The Inbox fills this once at signal publication.
        frontier: Option<[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3]>,
        /// Move-only acknowledgement completed after copy or postheap close.
        completion: crate::LiteralReleaseCompletionReceipt,
    },

    /// Rootless continuation at a literal-release signal's original Inbox
    /// position while its unread-message check is sliced across owner turns.
    ///
    /// The pending task owns the source and completion. This marker preserves
    /// the signal-chain successor relationship and prevents later controls
    /// from overtaking the incomplete CLA operation.
    #[doc(hidden)]
    LiteralReleaseContinuation,

    /// Rootless ordered anchor for the selected message-queue placement
    /// conversion. The pending internal task owns its cursor; this slot keeps
    /// signals that arrived later behind the original conversion boundary.
    #[doc(hidden)]
    MessageQueueDataConversionContinuation,

    /// Ordered liveness request for selected `erlang:is_process_alive/1`.
    ///
    /// Draining this rootless request after every older signal proves that the
    /// target survived the prefix observed by the caller. The request retains
    /// its prebuilt caller route and defaults to `false` until the target marks
    /// it alive immediately before stable reply publication.
    ProcessBooleanQuery {
        /// Owner-side scalar observation selected by the producer.
        query: ProcessBooleanQuery,
        /// Allocation-complete stable reply retained until target service.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Change save-calls under the original ordered target owner.
    ProcessFlagRequest {
        /// Valid depth, or an ordered invalid request that replies badarg.
        save_calls: Option<usize>,
        /// Preadmitted ordinary reference-tagged reply, defaulting to badarg.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Reset the owner's sequential token and every already queued token.
    ResetSeqTrace {
        /// Preadmitted caller completion, also settled when the target exits.
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Observe native metadata at this exact owner after earlier signals fold.
    NativeInfoRequest {
        /// Preadmitted default-undefined caller reply.
        reply: crate::PreparedResidentSignalDelivery,
    },
    /// Release a native snapshot after its caller's ordered ingress folds.
    NativeInfoReply {
        /// Closed scalar snapshot and existing completion channel.
        fence: crate::process_bif::SelectedNativeInfoReplyFence,
    },

    /// Direct-PID timer arm, serialized by this original recipient owner.
    RecipientTimerArm {
        /// Shared VM epoch deadline validated by the original caller.
        deadline: u64,
        /// Sole detached message, still unwrapped until the owner mints its ref.
        payload: dreamvm_term::OwnedTerm,
        /// Wrapped or bare message policy.
        kind: dreamvm_timer::DeliveryKind,
        /// Original caller's once-only source-free completion.
        ack: dreamvm_resources::SelectedTimerArmAck,
    },
    /// Ordered suspension control carrying only preadmitted caller replies.
    ProcessSuspensionRequest {
        /// Origin whose ordered request changes the suspension count.
        requester: Pid,
        /// Exact suspension operation to fold.
        control: ProcessSuspensionControl,
        /// Preadmitted primary reply to the origin.
        reply: crate::PreparedResidentSignalDelivery,
        /// Optional preadmitted tagged reply to the origin.
        tag_reply: Option<crate::PreparedResidentSignalDelivery>,
    },

    /// Retire the caller-owned count after the canonical target exits.
    SuspendTargetGone {
        /// Exited target whose origin count must retire.
        target: Pid,
    },

    /// Caller-ingress settlement of one exact origin count change.
    ProcessSuspensionReply {
        /// Target named by the caller's exact count change.
        target: Pid,
        /// Suspension operation settled by this reply.
        control: ProcessSuspensionControl,
        /// Sole caller-owned completion for the operation.
        fence: dreamvm_resources::ProcessSuspensionReplyFence,
    },

    /// Caller-owned completion of one selected ordered liveness request.
    ///
    /// This signal is admitted through the requester's arrival authority. Its
    /// fold is the only live protocol path that completes the waiting future.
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
    IntrospectRequest {
        /// Snapshot keys and process-independent request values.
        items: dreamvm_resources::IntrospectItems,
        /// Default-`undefined` reply prepared against the caller's producer.
        reply: crate::PreparedResidentSignalDelivery,
        /// Rootless lexical self-call status correction.
        observe_self_as_running: bool,
    },

    /// Caller-owned completion of one selected process-introspection request.
    IntrospectReply {
        /// Unique terminal carrying either `undefined` or one detached result.
        fence: dreamvm_resources::ResidentIntrospectReplyFence,
    },

    /// Ordered primitive owner update through the original Port graph credit.
    PrimitivePortConnectGrant {
        /// Same original weak provider permission, graph credit and completion.
        grant: dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
    },
    /// Ordered target-side commit for selected `inet:controlling_process/2`.
    ///
    /// The old owner publishes this only after forwarding every matching
    /// mailbox message ahead of the ownership cutoff. Serving the signal while
    /// the target is resident commits the passive provider authority to this
    /// process. Dropping the signal on target exit leaves the provider passive
    /// under the old owner and completes the caller with `badarg`.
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
    /// A monitor DOWN processed before the reply deactivates an
    /// `{alias, demonitor}` alias. The later reply must therefore remain a
    /// signal until the receiver checks that alias in arrival order.
    /// The sender resolves the alias only to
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
        /// Original sender used by the existing receive-trace matcher.
        from: dreamvm_resources::SelectedMessageFrom,

        /// Resident alias message payload.
        msg: ResidentSignalRoot,

        /// Resident three-state token installed beside the payload.
        token: ResidentInboxMsgToken,
        /// Exact message storage facts retained through alias conversion.
        message_data: ResidentSignalMessageData,
        /// EEP-76 priority-alias delivery. `true` only when the `[priority]`
        /// option was passed AND the alias resolved to an active *priority
        /// alias* at send time (a priority alias loses its priority flag only by
        /// full deactivation, which drops the message entirely, so the resolved
        /// bit stays valid whenever the alias is still active at conversion).
        priority: bool,
        /// Original Inbox publication order, retained if this signal becomes a
        /// priority-lane message before a later ordered continuation.
        publication_epoch: Option<core::num::NonZeroU64>,
    },

    /// Placeholder for a mailbox message whose process-heap payload is being
    /// built across bounded owner turns.
    ///
    /// The builder itself lives on the target [`crate::Process`]; this signal
    /// carries only its process-local id so cloning and transfer never move a
    /// partially-built heap term. Signal conversion replaces this exact inbox
    /// slot, preserving arrival order relative to later messages and signals.
    #[doc(hidden)]
    DeferredMessage {
        id: u64,
        /// Original token and lane for a signal already converted to a message.
        publication: Option<crate::inbox::DeferredSignalMessage>,
    },

    /// Rootless arrival-order placeholder for one process-owned signal fold.
    ///
    /// The original signal and all of its resident roots live in the owning
    /// process's cold signal-fold holder while this marker occupies the exact
    /// inbox slot. A bounded owner turn either advances that holder or restores
    /// the original signal without changing queue order.
    #[doc(hidden)]
    ResidentSignalFold { generation: core::num::NonZeroU64 },
}

/// Resident term roles retained by one accepted process signal.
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
    /// The common OTP signal-handler outer unit for this selected source.
    /// A zero result marks a DREAM-only transport with no OTP signal debit.
    #[doc(hidden)]
    #[must_use]
    pub const fn otp_selected_outer_count_units(&self) -> u64 {
        match self {
            Self::Exit { .. }
            | Self::Down { .. }
            | Self::TimeOffsetChange { .. }
            | Self::PortExit { .. }
            | Self::Monitor { .. }
            | Self::Demonitor { .. }
            | Self::Link { .. }
            | Self::Unlink { .. }
            | Self::UnlinkAck { .. }
            | Self::SetGroupLeader { .. }
            | Self::GroupLeaderRequest { .. }
            | Self::SystemTask { .. }
            | Self::ProcessFlagRequest { .. }
            | Self::IntrospectRequest { .. }
            | Self::ProcessSuspensionRequest { .. }
            | Self::ImplicitReceiveMarker { .. }
            | Self::ProcessBooleanQuery {
                query: crate::ProcessBooleanQuery::Alive,
                ..
            } => 1,
            Self::AliasMsg { .. } => 1,
            Self::SelectedTraceChange { request } => match &request.request.target {
                dreamvm_error::YieldingTraceTarget::Port(_)
                | dreamvm_error::YieldingTraceTarget::Ports { .. }
                | dreamvm_error::YieldingTraceTarget::NewPorts => 0,
                _ => 1,
            },
            _ => 0,
        }
    }

    /// Whether this slot represents an OTP message or signal in the original
    /// queue, including operations with separate raw-work accounting.
    #[doc(hidden)]
    #[must_use]
    pub const fn is_otp_message_queue_entry(&self) -> bool {
        self.otp_selected_outer_count_units() != 0 || matches!(self, Self::LiteralRelease { .. })
    }

    /// Create a link signal without inherited process tracing.
    #[must_use]
    pub fn link(from: Pid) -> Self {
        Self::Link {
            from,

            trace_inheritance: None,
        }
    }

    /// Retain exact admitted session changes in the ordered link carrier.
    #[must_use]
    #[doc(hidden)]
    pub fn link_with_trace(
        from: Pid,
        trace_inheritance: dreamvm_trace::registry::SelectedLinkTraceInheritance,
    ) -> Self {
        Self::Link {
            from,
            trace_inheritance: Some(trace_inheritance),
        }
    }
    /// Compile-time ownership contract for every signal field retained by an
    /// inbox. Term-bearing arms retain opaque resident roots visited through
    /// the owning inbox.
    pub(crate) fn assert_detached_root_contract(&self) {
        match self {
            Self::ImplicitReceiveMarker { reference } => {
                let _: &Ref = reference;
            }
            Self::Exit {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                trace_token,
                priority,
            } => {
                let _: &Pid = from;
                let _: &ResidentSignalExitOrigin = origin;
                let _: &ExitReason = reason;
                let _: &bool = link_exit;
                let _: &bool = normal_kills;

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
                tag,
            } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;

                let _: &ResidentSignalRoot = reason;
                let _: &Option<ResidentSignalRoot> = tag;
            }
            Self::TimeOffsetChange {
                ref_id,
                offset,
                tag,
            } => {
                let _: &Ref = ref_id;
                let _: &ResidentSignalRoot = offset;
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
            Self::Link {
                from,
                trace_inheritance,
            } => {
                let _: &Pid = from;
                let _: &Option<dreamvm_trace::registry::SelectedLinkTraceInheritance> =
                    trace_inheritance;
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
                let _: &ResidentSignalRoot = request_id;
                let _: &Pid = requester;
                let _: &SystemTaskKind = kind;
            }
            Self::InternalSystemTask { kind, reply } => {
                let _: &SystemTaskKind = kind;
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            Self::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            } => {
                let _: &dreamvm_term::ResidentLiteralArea = area;
                let _: &crate::RuntimeLiteralReleaseKind = kind;
                let _: &Option<[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3]> =
                    frontier;
                let _: &crate::LiteralReleaseCompletionReceipt = completion;
            }
            Self::LiteralReleaseContinuation => {}
            Self::MessageQueueDataConversionContinuation => {}
            Self::SelectedTraceChange { request } => {
                let _: &crate::SelectedTraceChangeRequest = request;
            }
            Self::GroupLeaderRequest { reply, .. }
            | Self::ProcessBooleanQuery { reply, query: _ }
            | Self::ProcessFlagRequest { reply, .. }
            | Self::ResetSeqTrace { reply }
            | Self::NativeInfoRequest { reply } => {
                let _: &crate::PreparedResidentSignalDelivery = reply;
            }
            Self::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => {
                let _: &u64 = deadline;
                let _: &dreamvm_term::OwnedTerm = payload;
                let _: &dreamvm_timer::DeliveryKind = kind;
                let _: &dreamvm_resources::SelectedTimerArmAck = ack;
            }
            Self::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => {
                let _: &Pid = requester;
                let _: &ProcessSuspensionControl = control;
                let _: &crate::PreparedResidentSignalDelivery = reply;
                let _: &Option<crate::PreparedResidentSignalDelivery> = tag_reply;
            }
            Self::SuspendTargetGone { target } => {
                let _: &Pid = target;
            }
            Self::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => {
                let _: &Pid = target;
                let _: &ProcessSuspensionControl = control;
                let _: &dreamvm_resources::ProcessSuspensionReplyFence = fence;
            }
            Self::NativeInfoReply { fence } => {
                let _: &crate::process_bif::SelectedNativeInfoReplyFence = fence;
            }
            Self::ProcessLivenessReply { fence } => {
                let _: &dreamvm_resources::ProcessLivenessReplyFence = fence;
            }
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
            Self::IntrospectReply { fence } => {
                let _: &dreamvm_resources::ResidentIntrospectReplyFence = fence;
            }
            Self::PrimitivePortConnectGrant { grant } => {
                let _: &dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant = grant;
            }
            Self::InetControlOwnerGrant { grant } => {
                let _: &dreamvm_resources::inet_control::SelectedInetControlGrant = grant;
            }
            Self::AliasMsg {
                alias,
                from,
                msg,
                token,
                message_data,
                priority,
                publication_epoch,
            } => {
                let _: &Ref = alias;
                let _: &dreamvm_resources::SelectedMessageFrom = from;

                let _: &ResidentSignalRoot = msg;

                let _: &ResidentInboxMsgToken = token;
                let _: &ResidentSignalMessageData = message_data;
                let _: &bool = priority;
                let _: &Option<core::num::NonZeroU64> = publication_epoch;
            }
            Self::DeferredMessage { id, publication } => {
                let _: &u64 = id;
                let _: &Option<crate::inbox::DeferredSignalMessage> = publication;
            }
            Self::ResidentSignalFold { generation } => {
                let _: &core::num::NonZeroU64 = generation;
            }
        }
        let _: fn(&ExitReason) = ExitReason::assert_gc_field_contract;

        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&SystemTaskKind) = SystemTaskKind::assert_gc_field_contract;
    }

    /// Count every resident execution-word role owned by this signal.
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
            Self::Down { tag, .. } | Self::TimeOffsetChange { tag, .. } => {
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
            Self::DeferredMessage { publication, .. } => {
                if publication
                    .as_ref()
                    .is_some_and(|message| message.token.live_label().is_some())
                {
                    count(SignalExecutionRootKind::SeqTraceLabel);
                }
            }
            Self::Monitor { .. }
            | Self::Demonitor { .. }
            | Self::Link { .. }
            | Self::Unlink { .. }
            | Self::UnlinkAck { .. }
            | Self::SetGroupLeader { .. }
            | Self::ImplicitReceiveMarker { .. }
            | Self::InternalSystemTask { .. }
            | Self::LiteralRelease { .. }
            | Self::LiteralReleaseContinuation
            | Self::MessageQueueDataConversionContinuation
            | Self::GroupLeaderRequest { .. }
            | Self::SelectedTraceChange { .. }
            | Self::ProcessBooleanQuery { .. }
            | Self::ProcessFlagRequest { .. }
            | Self::ResetSeqTrace { .. }
            | Self::NativeInfoRequest { .. }
            | Self::NativeInfoReply { .. }
            | Self::ProcessLivenessReply { .. }
            | Self::RecipientTimerArm { .. }
            | Self::ProcessSuspensionRequest { .. }
            | Self::ProcessSuspensionReply { .. }
            | Self::SuspendTargetGone { .. }
            | Self::IntrospectRequest { .. }
            | Self::IntrospectReply { .. }
            | Self::PrimitivePortConnectGrant { .. }
            | Self::InetControlOwnerGrant { .. }
            | Self::ResidentSignalFold { .. } => {}
        }
    }

    pub(crate) fn visit_execution_roots(
        &self,
        mut visit: impl FnMut(SignalExecutionRootKind, ExecutionWord),
    ) {
        match self {
            Self::Exit {
                reason,
                trace_token,
                ..
            } => {
                if let ExitReason::Abnormal(reason) = reason {
                    visit(SignalExecutionRootKind::ExitReason, reason.word());
                }
                if let Some(token) = trace_token {
                    visit(SignalExecutionRootKind::SeqTraceLabel, token.label);
                }
            }
            Self::PortExit { reason, .. } => {
                if let ExitReason::Abnormal(reason) = reason {
                    visit(SignalExecutionRootKind::ExitReason, reason.word());
                }
            }
            Self::Down { reason, tag, .. }
            | Self::TimeOffsetChange {
                offset: reason,
                tag,
                ..
            } => {
                if let Some(tag) = tag {
                    visit(SignalExecutionRootKind::DownTag, tag.word());
                }
                visit(SignalExecutionRootKind::DownReason, reason.word());
            }
            _ => unreachable!(
                "only a classified message-producing signal lends its deferred payload roots"
            ),
        }
    }

    /// Visit every resident execution-word role owned by this signal.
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
            Self::Down { reason, tag, .. }
            | Self::TimeOffsetChange {
                offset: reason,
                tag,
                ..
            } => {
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
            Self::DeferredMessage { publication, .. } => {
                if let Some(label) = publication
                    .as_mut()
                    .and_then(|message| message.token.live_label_mut())
                {
                    visit(SignalExecutionRootKind::SeqTraceLabel, label);
                }
            }
            Self::Monitor { .. }
            | Self::Demonitor { .. }
            | Self::Link { .. }
            | Self::Unlink { .. }
            | Self::UnlinkAck { .. }
            | Self::SetGroupLeader { .. }
            | Self::ImplicitReceiveMarker { .. }
            | Self::InternalSystemTask { .. }
            | Self::LiteralRelease { .. }
            | Self::LiteralReleaseContinuation
            | Self::MessageQueueDataConversionContinuation
            | Self::GroupLeaderRequest { .. }
            | Self::SelectedTraceChange { .. }
            | Self::ProcessBooleanQuery { .. }
            | Self::ProcessFlagRequest { .. }
            | Self::ResetSeqTrace { .. }
            | Self::NativeInfoRequest { .. }
            | Self::NativeInfoReply { .. }
            | Self::ProcessLivenessReply { .. }
            | Self::RecipientTimerArm { .. }
            | Self::ProcessSuspensionRequest { .. }
            | Self::ProcessSuspensionReply { .. }
            | Self::SuspendTargetGone { .. }
            | Self::IntrospectRequest { .. }
            | Self::IntrospectReply { .. }
            | Self::PrimitivePortConnectGrant { .. }
            | Self::InetControlOwnerGrant { .. }
            | Self::ResidentSignalFold { .. } => {}
        }
    }

    /// Borrow an alias message's exact attachment and birth mode.
    pub(crate) fn alias_message_data_mut(
        &mut self,
    ) -> Option<(
        &mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        &mut u32,
        InboxMessageDataMode,
    )> {
        let Self::AliasMsg { message_data, .. } = self else {
            return None;
        };
        Some((
            &mut message_data.fragment_span,
            &mut message_data.fragment_words,
            message_data.data_mode,
        ))
    }
}

// ---------------------------------------------------------------------------
// Priority helper
// ---------------------------------------------------------------------------

/// Whether the ordered fold will discard this exit without effect, so a
/// prediction must not count it. OTP's `handle_exit_signal` ignores a linked
/// exit whose link is no longer active (absent, or unlinking) and an alias exit
/// whose alias no longer resolves to the owner. An alias is qualified only at
/// the ordered fold, so every alias-origin exit is treated as inert here.
fn exit_is_inert_for_prediction(
    from: &Pid,
    origin: &ResidentSignalExitOrigin,
    link_exit: bool,
    link_is_active: &impl Fn(&Pid) -> bool,
) -> bool {
    matches!(
        origin,
        ResidentSignalExitOrigin::LocalAlias(_)
            | ResidentSignalExitOrigin::ValidatedInboundAlias(_)
    ) || (link_exit && !link_is_active(from))
}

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
    link_is_active: impl Fn(&Pid) -> bool,
) -> bool {
    for sig in signals {
        if let Signal::PortExit { reason, .. } = sig {
            match reason {
                ExitReason::Normal => {}
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed
                    if !trap_exit =>
                {
                    return true;
                }
                ExitReason::Abnormal(_) | ExitReason::Kill if !trap_exit => return true,
                ExitReason::SystemLimit | ExitReason::LinkedKill | ExitReason::Killed => {}
                ExitReason::Abnormal(_) | ExitReason::Kill => {}
            }
            continue;
        }
        if let Signal::Exit {
            from,
            origin,
            reason,
            link_exit,
            normal_kills,
            ..
        } = sig
        {
            if exit_is_inert_for_prediction(from, origin, *link_exit, &link_is_active) {
                continue;
            }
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
    link_is_active: impl Fn(&Pid) -> bool,
) -> bool {
    for signal in signals {
        if let Signal::PortExit { reason, .. } = signal {
            if !reason.is_normal() && !trap_exit {
                return true;
            }
            continue;
        }
        let Signal::Exit {
            from,
            origin,
            reason,
            link_exit,
            normal_kills,
            ..
        } = signal
        else {
            continue;
        };

        if exit_is_inert_for_prediction(from, origin, *link_exit, &link_is_active) {
            continue;
        }

        if !link_exit {
            if !matches!(reason, ExitReason::Normal) || *normal_kills || trap_exit {
                return true;
            }
            continue;
        }

        if !trap_exit
            && match reason {
                ExitReason::Normal => *normal_kills,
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
    if matches!(
        signal,
        Signal::Exit {
            origin: ResidentSignalExitOrigin::LocalAlias(_)
                | ResidentSignalExitOrigin::ValidatedInboundAlias(_),
            ..
        }
    ) {
        // Alias lifetime must be qualified at its ordered receiver fold.
        return false;
    }
    matches!(
        signal,
        Signal::Exit {
            reason: ExitReason::Kill,
            link_exit: false,
            ..
        }
    )
}
