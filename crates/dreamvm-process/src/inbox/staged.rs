//! Staged entries and staged signals awaiting publication.

use super::*;

/// One element of cross-owner arrival staging.
///
/// Distinct from [`InboxEntry`] (the inner arrival-ordered deque element)
/// because the staging buffer must remember whether a cross-scheduler message
/// requests EEP-76 priority. The inbox stores accepted priority messages in
/// `priority_messages` and ordinary messages in `entries`, with no per-entry
/// priority tag. A staged message has not entered either lane, so it carries
/// its priority intent until the owning scheduler publishes it.
///
/// The overwhelming common case (`stage_message`, an ordinary cross-scheduler
/// send) sets `priority: false`; only an `erlang:send(PrioAlias, Msg,
/// [priority])` that resolves to a sibling scheduler stages `priority: true`.
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum StagedEntry {
    /// One opaque migration message plan. Payload, optional label, token
    /// metadata, and priority intent have one move-only owner.
    ResidentMessage(ResidentStagedMessage),
    /// One destination-built system-task reply message.
    ResidentSystemTaskReply(Box<ResidentSystemTaskReplyRecipe>),
    /// One destination-built selected call-trace message.
    ResidentCallTrace(Box<ResidentCallTraceRecipe>),
    /// One destination-built selected ordinary send-trace message.
    ResidentSendTrace(Box<ResidentSendTraceRecipe>),
    /// One destination-built selected sequential SEND event.
    ResidentSeqTraceSend(Box<ResidentSeqTraceSendRecipe>),
    /// One destination-built selected process-exit trace message.
    ResidentExitTrace(Box<ResidentExitTraceRecipe>),
    /// One destination-built sequential-trace receive event.
    ResidentSeqTraceReceive(Box<ResidentSeqTraceReceiveRecipe>),
    /// One selected request and its allocation-complete false reply.
    ///
    /// The fallback remains paired with the admitted stable entry until the
    /// request enters the resident inbox. Queued and pending process state is
    /// authoritative after that handoff.
    ResidentSystemTaskRequest {
        /// Destination-built request signal.
        signal: Box<StagedSignal>,
        /// Local requester completion, absent for a foreign or dead requester.
        failure: Option<Box<crate::PreparedResidentSignalDelivery>>,
    },
    /// A staged control signal (folds verbatim, arrival-ordered).
    Signal(Box<StagedSignal>),
}

const _: () = assert!(
    core::mem::size_of::<StagedEntry>() <= 136,
    "StagedEntry must remain compact on the cross-scheduler message path"
);

/// One selected request retired before resident-inbox installation.
#[doc(hidden)]
pub struct RetiredSelectedSystemTaskRequest {
    pub(super) failure: Option<crate::PreparedResidentSignalDelivery>,
    pub(super) source_drop: std::thread::Result<()>,
}

/// One selected liveness request retired before target-inbox installation.
#[doc(hidden)]
pub struct RetiredSelectedProcessLivenessRequest {
    reply: crate::PreparedResidentSignalDelivery,
    source_drop: std::thread::Result<()>,
}

/// One selected introspection request retired before target-inbox installation.
#[doc(hidden)]
pub struct RetiredSelectedIntrospectRequest {
    reply: crate::PreparedResidentSignalDelivery,
    items: dreamvm_resources::IntrospectItems,
}

/// Request payload whose lifecycle source and completion authority have split.
///
/// This move-only carrier may be destroyed only after the target lease and any
/// producer lock have been restored. Its terminal contains a hostile resource
/// destructor without retracting the already selected reply.
#[doc(hidden)]
pub struct SelectedIntrospectSourceRetirement {
    items: dreamvm_resources::IntrospectItems,
}

impl SelectedIntrospectSourceRetirement {
    /// Attempt this source destruction once and retain any panic as data.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.items)))
    }
}

impl RetiredSelectedIntrospectRequest {
    /// Form one retirement after its lifecycle source has been removed.
    ///
    /// Keeping the request items beside the already extracted reply prevents a
    /// user resource destructor from unwinding through the inbox or resident
    /// lock that owned the request. The caller consumes this carrier only after
    /// restoring that authority.
    pub(crate) fn new(
        reply: crate::PreparedResidentSignalDelivery,
        items: dreamvm_resources::IntrospectItems,
    ) -> Self {
        Self { reply, items }
    }

    /// Consume the default reply and contain destruction of its request source.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        std::thread::Result<()>,
    ) {
        let (reply, source) = self.into_reply_and_source();
        (reply, source.retire())
    }

    /// Split the prepared completion from the source which must retire later.
    #[doc(hidden)]
    pub fn into_reply_and_source(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        SelectedIntrospectSourceRetirement,
    ) {
        let Self { reply, items } = self;
        (reply, SelectedIntrospectSourceRetirement { items })
    }
}

impl RetiredSelectedProcessLivenessRequest {
    /// Consume the default-false reply and contained source-drop result.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        crate::PreparedResidentSignalDelivery,
        std::thread::Result<()>,
    ) {
        (self.reply, self.source_drop)
    }
}

impl RetiredSelectedSystemTaskRequest {
    /// Consume the false-reply authority and contained source-drop result.
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        Option<crate::PreparedResidentSignalDelivery>,
        std::thread::Result<()>,
    ) {
        (self.failure, self.source_drop)
    }
}

/// Rootless queued relationship operation retained for selected owner exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectedQueuedExitRelationship {
    Link {
        from: dreamvm_term::Pid,
    },
    Unlink {
        from: dreamvm_term::Pid,
        id: u64,
    },
    UnlinkAck,
    Monitor {
        ref_id: Ref,
        by: dreamvm_term::Pid,
        registered_name: Option<dreamvm_term::AtomIndex>,
    },
    Demonitor,
}

impl SelectedQueuedExitRelationship {
    pub(super) fn from_signal(signal: &Signal) -> Option<Self> {
        match signal {
            Signal::Link { from, .. } => Some(Self::Link { from: from.clone() }),
            Signal::Unlink { from, id } => Some(Self::Unlink {
                from: from.clone(),
                id: *id,
            }),
            Signal::UnlinkAck { .. } => Some(Self::UnlinkAck),
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => Some(Self::Monitor {
                ref_id: ref_id.clone(),
                by: by.clone(),
                registered_name: registered_name.clone(),
            }),
            Signal::Demonitor { .. } => Some(Self::Demonitor),
            _ => None,
        }
    }
}

/// Exact request source observed by selected owner-exit preparation.
#[derive(Debug, Clone)]
pub(crate) enum SelectedSystemTaskRequestId {
    Resident(ExecutionWord),
    Owned(OwnedTerm),
}

impl SelectedSystemTaskRequestId {
    pub(crate) fn from_original(id: &crate::PendingSystemTaskRequestId) -> Self {
        match id {
            crate::PendingSystemTaskRequestId::Resident(root) => Self::Resident(root.word()),
            crate::PendingSystemTaskRequestId::Owned(owned) => Self::Owned(owned.clone()),
        }
    }

    pub(crate) fn resident_word(&self) -> Option<ExecutionWord> {
        match self {
            Self::Resident(word) => Some(*word),
            Self::Owned(_) => None,
        }
    }
}

/// One queued selected system task visible to owner-exit preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedQueuedExitSystemTask {
    pub(crate) request_id: ExecutionWord,
    pub(crate) requester: dreamvm_term::Pid,
    pub(crate) kind: SystemTaskKind,
}

/// Arrival-order publication recipe for queued owner-exit request failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedQueuedExitReplyOrder {
    /// One rooted public `SystemTask` failure occupies this position.
    SystemTask,
    /// One rootless liveness or internal CPC failure occupies this position.
    ProcessLiveness,
}

impl SelectedQueuedExitSystemTask {
    pub(super) fn from_signal(signal: &Signal) -> Option<Self> {
        let Signal::SystemTask {
            request_id,
            requester,
            kind,
        } = signal
        else {
            return None;
        };
        Some(Self {
            request_id: request_id.word(),
            requester: requester.clone(),
            kind: kind.clone(),
        })
    }
}

impl StagedEntry {
    pub(super) fn is_message_queue_conversion(&self) -> bool {
        matches!(self, Self::Signal(signal)
            if matches!(&signal.0, StagedSignalKind::MessageQueueDataConversion(_)))
    }
    /// Stage one term-free relationship signal as an entry, as a producer
    /// would, so a caller can exercise how retirement answers it.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_signal(signal: Signal) -> Self {
        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)))
    }

    /// Classify a retired entry that is a queued relationship signal.
    ///
    /// Link, unlink, monitor, and demonitor signals carry a sender that is owed
    /// the same answer a queued signal gets at owner exit. Any other entry is
    /// returned unchanged.
    #[allow(
        clippy::result_large_err,
        reason = "a non-relationship entry returns exactly as it arrived"
    )]
    pub(crate) fn retire_selected_relationship(
        self,
    ) -> Result<SelectedQueuedExitRelationship, Self> {
        let StagedEntry::Signal(signal) = self else {
            return Err(self);
        };
        match signal.0 {
            StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            } => Ok(SelectedQueuedExitRelationship::Monitor {
                ref_id,
                by,
                registered_name,
            }),
            StagedSignalKind::Link { from, .. } => {
                Ok(SelectedQueuedExitRelationship::Link { from })
            }
            StagedSignalKind::Unlink { from, id } => {
                Ok(SelectedQueuedExitRelationship::Unlink { from, id })
            }
            StagedSignalKind::UnlinkAck { .. } => Ok(SelectedQueuedExitRelationship::UnlinkAck),
            StagedSignalKind::Demonitor { .. } => Ok(SelectedQueuedExitRelationship::Demonitor),
            kind => Err(StagedEntry::Signal(Box::new(StagedSignal(kind)))),
        }
    }

    /// Whether this entry retains selected system-task work.
    ///
    /// Literal release uses the signal entry shape, but its owner still needs
    /// to fold it before resuming a retained semantic service.
    pub(super) fn is_staged_system_task_work(&self) -> bool {
        match self {
            Self::ResidentSystemTaskRequest { .. } => true,
            Self::Signal(signal) => {
                matches!(
                    &signal.0,
                    StagedSignalKind::LiteralRelease { .. }
                        | StagedSignalKind::MessageQueueDataConversion(_)
                )
            }
            Self::ResidentMessage(_)
            | Self::ResidentSystemTaskReply(_)
            | Self::ResidentCallTrace(_)
            | Self::ResidentSendTrace(_)
            | Self::ResidentSeqTraceSend(_)
            | Self::ResidentExitTrace(_)
            | Self::ResidentSeqTraceReceive(_) => false,
        }
    }

    /// Whether this selected stable entry is one direct untrappable kill.
    pub(super) fn is_high_priority_signal(&self) -> bool {
        match self {
            Self::Signal(signal) | Self::ResidentSystemTaskRequest { signal, .. } => {
                signal.is_high_priority()
            }
            Self::ResidentMessage(_)
            | Self::ResidentSystemTaskReply(_)
            | Self::ResidentCallTrace(_)
            | Self::ResidentSendTrace(_)
            | Self::ResidentSeqTraceSend(_)
            | Self::ResidentExitTrace(_)
            | Self::ResidentSeqTraceReceive(_) => false,
        }
    }

    /// Rejoin a retryable request recipe with its durable false reply.
    #[doc(hidden)]
    pub fn restore_selected_system_task_request(
        entry: StagedEntry,
        failure: crate::PreparedResidentSignalDelivery,
    ) -> StagedEntry {
        let StagedEntry::Signal(signal) = entry else {
            unreachable!("a retryable system-task request remains one signal recipe")
        };
        StagedEntry::ResidentSystemTaskRequest {
            signal,
            failure: Some(Box::new(failure)),
        }
    }

    /// Retire an admitted request and recover its false-reply authority.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_system_task_request(
        self,
    ) -> Result<RetiredSelectedSystemTaskRequest, Self> {
        match self {
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let failure = failure.map(|failure| *failure);
                let source_drop = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(signal);
                }));
                Ok(RetiredSelectedSystemTaskRequest {
                    failure,
                    source_drop,
                })
            }
            entry => Err(entry),
        }
    }

    /// Recover both preadmitted replies when a suspension target route closes.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_process_suspension_request(
        self,
    ) -> Result<
        (
            Option<crate::PreparedResidentSignalDelivery>,
            crate::PreparedResidentSignalDelivery,
        ),
        Self,
    > {
        if !matches!(&self, StagedEntry::Signal(signal)
            if matches!(&signal.0, StagedSignalKind::ProcessSuspensionRequest { .. }))
        {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("selected suspension retirement retains its signal");
        };
        let StagedSignalKind::ProcessSuspensionRequest {
            reply, tag_reply, ..
        } = signal.0
        else {
            unreachable!("selected suspension retirement retains its exact purpose");
        };
        Ok((tag_reply, reply))
    }

    /// Retire an admitted liveness request and recover its false reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_process_liveness_request(
        self,
    ) -> Result<RetiredSelectedProcessLivenessRequest, Self> {
        if !matches!(
            &self,
            StagedEntry::Signal(signal)
                if matches!(
                    &signal.0,
                    StagedSignalKind::GroupLeaderRequest { .. } | StagedSignalKind::ProcessBooleanQuery { .. } | StagedSignalKind::ProcessFlagRequest { .. } | StagedSignalKind::ResetSeqTrace { .. } | StagedSignalKind::NativeInfoRequest { .. }
                        | StagedSignalKind::InternalSystemTask { .. }
                )
        ) {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("liveness retirement preclassified one signal entry")
        };
        let reply = match signal.0 {
            StagedSignalKind::GroupLeaderRequest { reply, .. }
            | StagedSignalKind::ProcessBooleanQuery { reply, .. }
            | StagedSignalKind::ProcessFlagRequest { reply, .. }
            | StagedSignalKind::ResetSeqTrace { reply }
            | StagedSignalKind::NativeInfoRequest { reply }
            | StagedSignalKind::InternalSystemTask { reply, .. } => reply,
            _ => unreachable!("boolean request retirement preclassified its exact variant"),
        };
        Ok(RetiredSelectedProcessLivenessRequest {
            reply,
            source_drop: Ok(()),
        })
    }

    /// Retire an admitted introspection request and recover its default reply.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched request returns its exact original entry or armed front for restoration"
    )]
    pub fn retire_selected_introspect_request(
        self,
    ) -> Result<RetiredSelectedIntrospectRequest, Self> {
        if !matches!(
            &self,
            StagedEntry::Signal(signal)
                if matches!(&signal.0, StagedSignalKind::IntrospectRequest { .. })
        ) {
            return Err(self);
        }
        let StagedEntry::Signal(signal) = self else {
            unreachable!("introspection retirement preclassified one signal entry")
        };
        let StagedSignalKind::IntrospectRequest {
            items,
            reply,
            observe_self_as_running: _,
        } = signal.0
        else {
            unreachable!("introspection retirement preclassified its exact variant")
        };
        Ok(RetiredSelectedIntrospectRequest::new(reply, items))
    }

    pub(super) fn assert_detached_root_contract(&self) {
        match self {
            Self::ResidentMessage(message) => {
                let _: &ResidentStagedMessage = message;
            }

            Self::ResidentSystemTaskReply(recipe) => {
                let _: &ResidentSystemTaskReplyRecipe = recipe;
            }

            Self::ResidentCallTrace(recipe) => {
                let _: &ResidentCallTraceRecipe = recipe;
            }

            Self::ResidentSendTrace(recipe) => {
                let _: &ResidentSendTraceRecipe = recipe;
            }

            Self::ResidentSeqTraceSend(recipe) => {
                let _: &ResidentSeqTraceSendRecipe = recipe;
            }

            Self::ResidentExitTrace(recipe) => {
                let _: &ResidentExitTraceRecipe = recipe;
            }

            Self::ResidentSeqTraceReceive(recipe) => {
                let _: &ResidentSeqTraceReceiveRecipe = recipe;
            }

            Self::ResidentSystemTaskRequest { signal, failure } => {
                let _: *const Box<StagedSignal> = signal;
                let _: &Option<Box<crate::PreparedResidentSignalDelivery>> = failure;
            }
            Self::Signal(signal) => {
                let _: *const Box<StagedSignal> = signal;
            }
        }

        let _: fn(&StagedSignal) = StagedSignal::assert_detached_root_contract;
    }
}

#[derive(Debug)]
pub(crate) enum StagedSystemTaskKind {
    GarbageCollect { mode: crate::GcRequest },
    CheckProcessCode { module: dreamvm_term::AtomIndex },
}

impl StagedSystemTaskKind {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::GarbageCollect { mode } => {
                let _: &crate::GcRequest = mode;
            }
            Self::CheckProcessCode { module } => {
                let _: &dreamvm_term::AtomIndex = module;
            }
        }
        let _: fn(&crate::GcRequest) = crate::GcRequest::assert_gc_field_contract;
    }
}

/// A signal whose term payloads use detached transfer representations.
#[derive(Debug)]
pub struct StagedSignal(pub(super) StagedSignalKind);

/// Selected receiving-owner disposition for one staged signal.
#[derive(Debug)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub enum ResidentStagedSignal {
    /// A term-bearing purpose requiring the complete heap transaction.
    Recipe(ResidentSignalPublicationRecipe),
    /// A term-free relationship or control signal.
    Identity(Signal),
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the move-only staged protocol retains its complete admitted owner inline"
)]
pub(super) enum StagedSignalKind {
    ImplicitReceiveMarker {
        reference: Ref,
    },
    Monitor {
        ref_id: Ref,
        by: dreamvm_term::Pid,
        registered_name: Option<dreamvm_term::AtomIndex>,
    },
    Demonitor {
        ref_id: Ref,
    },
    Link {
        from: dreamvm_term::Pid,
        trace_inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
    },
    Unlink {
        from: dreamvm_term::Pid,
        id: u64,
    },
    UnlinkAck {
        from: dreamvm_term::Pid,
        id: u64,
    },
    SetGroupLeader {
        new_leader: dreamvm_term::Pid,
    },

    SelectedTraceChange {
        request: crate::SelectedTraceChangeRequest,
    },

    GroupLeaderRequest {
        new_leader: dreamvm_term::Pid,
        reply: crate::PreparedResidentSignalDelivery,
    },

    Resident(ResidentSignalPublicationRecipe),

    ResetSeqTrace {
        reply: crate::PreparedResidentSignalDelivery,
    },

    NativeInfoRequest {
        reply: crate::PreparedResidentSignalDelivery,
    },

    NativeInfoReply {
        fence: crate::process_bif::SelectedNativeInfoReplyFence,
    },

    ProcessBooleanQuery {
        query: crate::signal_queue::ProcessBooleanQuery,
        reply: crate::PreparedResidentSignalDelivery,
    },

    /// Change save-calls under the original ordered target owner.
    ProcessFlagRequest {
        /// Valid depth, or an ordered invalid request that replies badarg.
        save_calls: Option<usize>,
        /// Preadmitted ordinary reference-tagged reply, defaulting to badarg.
        reply: crate::PreparedResidentSignalDelivery,
    },

    RecipientTimerArm {
        deadline: u64,
        payload: dreamvm_term::OwnedTerm,
        kind: dreamvm_timer::DeliveryKind,
        ack: dreamvm_resources::SelectedTimerArmAck,
    },
    ProcessSuspensionRequest {
        requester: dreamvm_term::Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        reply: crate::PreparedResidentSignalDelivery,
        tag_reply: Option<crate::PreparedResidentSignalDelivery>,
    },

    SuspendTargetGone {
        target: dreamvm_term::Pid,
    },

    ProcessSuspensionReply {
        target: dreamvm_term::Pid,
        control: crate::signal_queue::ProcessSuspensionControl,
        fence: dreamvm_resources::ProcessSuspensionReplyFence,
    },

    ProcessLivenessReply {
        fence: dreamvm_resources::ProcessLivenessReplyFence,
    },

    InternalSystemTask {
        kind: SystemTaskKind,
        reply: crate::PreparedResidentSignalDelivery,
    },

    LiteralRelease {
        area: dreamvm_term::ResidentLiteralArea,
        kind: crate::RuntimeLiteralReleaseKind,
        frontier: Option<[Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3]>,
        completion: crate::LiteralReleaseCompletionReceipt,
    },
    LiteralReleaseContinuation,
    MessageQueueDataConversionContinuation,
    MessageQueueDataConversion(crate::PendingMessageQueueDataConversion),

    IntrospectRequest {
        items: dreamvm_resources::IntrospectItems,
        reply: crate::PreparedResidentSignalDelivery,
        observe_self_as_running: bool,
    },

    IntrospectReply {
        fence: dreamvm_resources::ResidentIntrospectReplyFence,
    },

    PrimitivePortConnectGrant {
        /// Same original weak provider permission, graph credit and completion.
        grant: dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
    },
    InetControlOwnerGrant {
        grant: dreamvm_resources::inet_control::SelectedInetControlGrant,
    },
    DeferredMessage {
        id: u64,
    },
}

impl StagedSignalKind {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::ImplicitReceiveMarker { reference } => {
                let _: &Ref = reference;
            }
            Self::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                let _: &Ref = ref_id;
                let _: &dreamvm_term::Pid = by;
                let _: &Option<dreamvm_term::AtomIndex> = registered_name;
            }
            Self::Demonitor { ref_id } => {
                let _: &Ref = ref_id;
            }
            Self::Link {
                from,
                trace_inheritance,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &Option<dreamvm_trace::registry::SelectedLinkTraceInheritance> =
                    trace_inheritance;
            }
            Self::Unlink { from, id } | Self::UnlinkAck { from, id } => {
                let _: &dreamvm_term::Pid = from;
                let _: &u64 = id;
            }
            Self::SetGroupLeader { new_leader } => {
                let _: &dreamvm_term::Pid = new_leader;
            }

            Self::Resident(recipe) => {
                let _: &ResidentSignalPublicationRecipe = recipe;
            }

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
                let _: &dreamvm_term::Pid = requester;
                let _: &crate::signal_queue::ProcessSuspensionControl = control;
                let _: &crate::PreparedResidentSignalDelivery = reply;
                let _: &Option<crate::PreparedResidentSignalDelivery> = tag_reply;
            }

            Self::SuspendTargetGone { target } => {
                let _: &dreamvm_term::Pid = target;
            }

            Self::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => {
                let _: &dreamvm_term::Pid = target;
                let _: &crate::signal_queue::ProcessSuspensionControl = control;
                let _: &dreamvm_resources::ProcessSuspensionReplyFence = fence;
            }

            Self::NativeInfoReply { fence } => {
                let _: &crate::process_bif::SelectedNativeInfoReplyFence = fence;
            }

            Self::ProcessLivenessReply { fence } => {
                let _: &dreamvm_resources::ProcessLivenessReplyFence = fence;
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
            Self::MessageQueueDataConversion(_) => {}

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
            Self::DeferredMessage { id } => {
                let _: &u64 = id;
            }
        }

        let _: fn(&MonitorObject) = MonitorObject::assert_gc_field_contract;
        let _: fn(&StagedSystemTaskKind) = StagedSystemTaskKind::assert_detached_root_contract;
    }
}

impl StagedSignal {
    fn assert_detached_root_contract(&self) {
        let Self(kind) = self;
        let _: &StagedSignalKind = kind;
        let _: fn(&StagedSignalKind) = StagedSignalKind::assert_detached_root_contract;
    }

    pub(super) fn from_resident_recipe(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self(StagedSignalKind::Resident(recipe))
    }

    /// Reconstitute one temporarily blocked owner-side recipe at producer
    /// front. Only the scheduler's guarded consumer may call this after a
    /// retryable destination rejection.
    #[doc(hidden)]
    pub fn from_resident_recipe_for_scheduler(recipe: ResidentSignalPublicationRecipe) -> Self {
        Self::from_resident_recipe(recipe)
    }

    /// Recover either the opaque resident recipe or one structurally term-free
    /// signal. The selected staging enum contains no raw term-bearing arm.
    #[doc(hidden)]
    pub fn into_resident_signal(self) -> ResidentStagedSignal {
        match self.0 {
            StagedSignalKind::ImplicitReceiveMarker { reference } => {
                ResidentStagedSignal::Identity(Signal::ImplicitReceiveMarker { reference })
            }
            StagedSignalKind::Resident(recipe) => ResidentStagedSignal::Recipe(recipe),
            StagedSignalKind::ResetSeqTrace { reply } => {
                ResidentStagedSignal::Identity(Signal::ResetSeqTrace { reply })
            }
            StagedSignalKind::SelectedTraceChange { request } => {
                ResidentStagedSignal::Identity(Signal::SelectedTraceChange { request })
            }
            StagedSignalKind::GroupLeaderRequest { new_leader, reply } => {
                ResidentStagedSignal::Identity(Signal::GroupLeaderRequest { new_leader, reply })
            }
            StagedSignalKind::ProcessBooleanQuery { query, reply } => {
                ResidentStagedSignal::Identity(Signal::ProcessBooleanQuery { query, reply })
            }
            StagedSignalKind::ProcessFlagRequest { save_calls, reply } => {
                ResidentStagedSignal::Identity(Signal::ProcessFlagRequest { save_calls, reply })
            }
            StagedSignalKind::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => ResidentStagedSignal::Identity(Signal::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            }),
            StagedSignalKind::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => ResidentStagedSignal::Identity(Signal::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            }),

            StagedSignalKind::SuspendTargetGone { target } => {
                ResidentStagedSignal::Identity(Signal::SuspendTargetGone { target })
            }

            StagedSignalKind::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => ResidentStagedSignal::Identity(Signal::ProcessSuspensionReply {
                target,
                control,
                fence,
            }),

            StagedSignalKind::NativeInfoRequest { reply } => {
                ResidentStagedSignal::Identity(Signal::NativeInfoRequest { reply })
            }

            StagedSignalKind::NativeInfoReply { fence } => {
                ResidentStagedSignal::Identity(Signal::NativeInfoReply { fence })
            }

            StagedSignalKind::ProcessLivenessReply { fence } => {
                ResidentStagedSignal::Identity(Signal::ProcessLivenessReply { fence })
            }
            StagedSignalKind::InternalSystemTask { kind, reply } => {
                ResidentStagedSignal::Identity(Signal::InternalSystemTask { kind, reply })
            }
            StagedSignalKind::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            } => ResidentStagedSignal::Identity(Signal::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            }),
            StagedSignalKind::LiteralReleaseContinuation => {
                ResidentStagedSignal::Identity(Signal::LiteralReleaseContinuation)
            }
            StagedSignalKind::MessageQueueDataConversionContinuation => {
                ResidentStagedSignal::Identity(Signal::MessageQueueDataConversionContinuation)
            }
            StagedSignalKind::MessageQueueDataConversion(task) => {
                ResidentStagedSignal::Identity(Signal::MessageQueueDataConversion(task))
            }
            StagedSignalKind::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => ResidentStagedSignal::Identity(Signal::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            }),
            StagedSignalKind::IntrospectReply { fence } => {
                ResidentStagedSignal::Identity(Signal::IntrospectReply { fence })
            }
            StagedSignalKind::PrimitivePortConnectGrant { grant } => {
                ResidentStagedSignal::Identity(Signal::PrimitivePortConnectGrant { grant })
            }
            StagedSignalKind::InetControlOwnerGrant { grant } => {
                ResidentStagedSignal::Identity(Signal::InetControlOwnerGrant { grant })
            }
            StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            } => ResidentStagedSignal::Identity(Signal::Monitor {
                ref_id,
                by,
                registered_name,
            }),
            StagedSignalKind::Demonitor { ref_id } => {
                ResidentStagedSignal::Identity(Signal::Demonitor { ref_id })
            }
            StagedSignalKind::Link {
                from,
                trace_inheritance,
            } => ResidentStagedSignal::Identity(Signal::Link {
                from,
                trace_inheritance,
            }),
            StagedSignalKind::Unlink { from, id } => {
                ResidentStagedSignal::Identity(Signal::Unlink { from, id })
            }
            StagedSignalKind::UnlinkAck { from, id } => {
                ResidentStagedSignal::Identity(Signal::UnlinkAck { from, id })
            }
            StagedSignalKind::SetGroupLeader { new_leader } => {
                ResidentStagedSignal::Identity(Signal::SetGroupLeader { new_leader })
            }
            StagedSignalKind::DeferredMessage { id } => {
                ResidentStagedSignal::Identity(Signal::DeferredMessage {
                    id,
                    publication: None,
                })
            }
        }
    }

    /// Move one term-free relationship signal into cross-owner staging.
    ///
    /// # Panics
    ///
    /// Panics if a term-bearing signal reaches this identity-only door. Those
    /// signals require a typed detached cohort and destination installation.
    pub(super) fn from_identity_signal(signal: Signal) -> Self {
        Self(match signal {
            Signal::ImplicitReceiveMarker { reference } => {
                StagedSignalKind::ImplicitReceiveMarker { reference }
            }
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => StagedSignalKind::Monitor {
                ref_id,
                by,
                registered_name,
            },
            Signal::Demonitor { ref_id } => StagedSignalKind::Demonitor { ref_id },
            Signal::Link {
                from,
                trace_inheritance,
            } => StagedSignalKind::Link {
                from,
                trace_inheritance,
            },
            Signal::Unlink { from, id } => StagedSignalKind::Unlink { from, id },
            Signal::UnlinkAck { from, id } => StagedSignalKind::UnlinkAck { from, id },
            Signal::SetGroupLeader { new_leader } => {
                StagedSignalKind::SetGroupLeader { new_leader }
            }
            Signal::ResetSeqTrace { reply } => StagedSignalKind::ResetSeqTrace { reply },
            Signal::SelectedTraceChange { request } => {
                StagedSignalKind::SelectedTraceChange { request }
            }
            Signal::GroupLeaderRequest { new_leader, reply } => {
                StagedSignalKind::GroupLeaderRequest { new_leader, reply }
            }
            Signal::ProcessBooleanQuery { query, reply } => {
                StagedSignalKind::ProcessBooleanQuery { query, reply }
            }
            Signal::ProcessFlagRequest { save_calls, reply } => {
                StagedSignalKind::ProcessFlagRequest { save_calls, reply }
            }
            Signal::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            } => StagedSignalKind::RecipientTimerArm {
                deadline,
                payload,
                kind,
                ack,
            },
            Signal::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            } => StagedSignalKind::ProcessSuspensionRequest {
                requester,
                control,
                reply,
                tag_reply,
            },

            Signal::SuspendTargetGone { target } => StagedSignalKind::SuspendTargetGone { target },

            Signal::ProcessSuspensionReply {
                target,
                control,
                fence,
            } => StagedSignalKind::ProcessSuspensionReply {
                target,
                control,
                fence,
            },

            Signal::NativeInfoRequest { reply } => StagedSignalKind::NativeInfoRequest { reply },

            Signal::NativeInfoReply { fence } => StagedSignalKind::NativeInfoReply { fence },

            Signal::ProcessLivenessReply { fence } => {
                StagedSignalKind::ProcessLivenessReply { fence }
            }
            Signal::InternalSystemTask { kind, reply } => {
                StagedSignalKind::InternalSystemTask { kind, reply }
            }
            Signal::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            } => StagedSignalKind::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            },
            Signal::LiteralReleaseContinuation => StagedSignalKind::LiteralReleaseContinuation,
            Signal::MessageQueueDataConversionContinuation => {
                StagedSignalKind::MessageQueueDataConversionContinuation
            }
            Signal::MessageQueueDataConversion(task) => {
                StagedSignalKind::MessageQueueDataConversion(task)
            }
            Signal::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            } => StagedSignalKind::IntrospectRequest {
                items,
                reply,
                observe_self_as_running,
            },
            Signal::IntrospectReply { fence } => StagedSignalKind::IntrospectReply { fence },
            Signal::PrimitivePortConnectGrant { grant } => {
                StagedSignalKind::PrimitivePortConnectGrant { grant }
            }
            Signal::InetControlOwnerGrant { grant } => {
                StagedSignalKind::InetControlOwnerGrant { grant }
            }
            Signal::DeferredMessage {
                id,
                publication: None,
            } => StagedSignalKind::DeferredMessage { id },
            Signal::DeferredMessage {
                publication: Some(_),
                ..
            } => {
                unreachable!("an accepted resident message is never restaged as a control signal")
            }
            Signal::ResidentSignalFold { .. } => {
                panic!("a process-owned signal-fold placeholder cannot cross owners")
            }
            Signal::Exit { .. }
            | Signal::PortExit { .. }
            | Signal::Down { .. }
            | Signal::TimeOffsetChange { .. }
            | Signal::SystemTask { .. }
            | Signal::AliasMsg { .. } => {
                panic!("a term-bearing signal requires typed detached staging")
            }
        })
    }
}
