//! The arrival-ordered inbound queue for a process.
//!
//! [`Inbox`] keeps messages and ordinary process signals in one [`VecDeque`],
//! matching OTP's causal ordering. When a signal becomes an `EXIT` or `DOWN`
//! message, it is converted at its original queue position. Sequence-trace
//! tokens travel in the same [`InboxEntry::Message`] as their message.
//!
//! A pending direct kill prevents bytecode and trap resumption, but stays at
//! its original signal position behind earlier relationship effects. The
//! separate priority lane contains EEP-76 messages. Resident message and
//! signal words are exposed through [`Inbox::visit_roots_mut`] for copying GC.
//! Cross-owner staged signals retain move-only detached owners until
//! destination installation.

use core::cell::Cell;
use std::collections::VecDeque;

use std::num::NonZeroU64;

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use std::sync::Arc;

#[cfg(loom)]
use loom::sync::{Condvar, Mutex, MutexGuard};
#[cfg(not(loom))]
use std::sync::{Condvar, Mutex, MutexGuard};

use dreamvm_gc::{
    ProcessRegionOwnedTermCohortInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermTermBuildPreparationFailure, ProcessRegionRootAdmission,
    ProcessTermScope, Rootset,
};

use dreamvm_resources::{OwnedBatchDrain, OwnedBatchQueue, PreparedOwnedBatch};
use dreamvm_term::Ref;

use dreamvm_term::{
    ExecutionWord, OwnedTerm, OwnedTermCohort, PreparedTermBuildPlan,
    RegionSetFragmentInstallFailure, RegionSetTermBuildRejection, SchedulerTermLease,
};

use crate::signal_queue::{
    MonitorObject, Signal, SystemTaskKind, has_pending_observable_exit_over,
    has_pending_trap_interrupt_exit_over, is_high_priority, pending_fatal_exit_over,
};

use crate::signal_queue::{ResidentSignalExitOrigin, SignalExecutionRootKind};
use crate::signals::ExitReason;
#[cfg(test)]
use arrival::ArrivalOwnerClaimKind;
#[cfg(test)]
use arrival::ArrivalWakeState;
#[cfg(test)]
use arrival::FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION;
mod arrival;
pub(crate) use arrival::PreparedArrivalOwnerClaimStorage;
use arrival::SameOwnerInboxArrivalSlot;
pub use arrival::{
    ArrivalIngress, ArrivalOwnerClaim, ArrivalOwnerTransferFence, ArrivalWakeClaim,
    ArrivalWakeNotice, GuardedResidentRootlessStagedPublication, GuardedResidentStagedDrain,
    GuardedResidentStagedFront, GuardedResidentStagedPublication, OwnerLocalArrivalCommit,
    PreparedArrivalOwnerAction, PreparedOwnerLocalArrivalBatch, PreparedOwnerLocalArrivalStorage,
    PreparedOwnerLocalArrivalStorageError, PreparedResidentCallTraceBatch,
    PreparedResidentEntryCommit, PreparedResidentExitTraceBatch, PreparedResidentMessageBatch,
    PreparedResidentPortExitReason, PreparedResidentSendTraceBatch,
    PreparedResidentSeqTraceReceiveBatch, PreparedResidentSeqTraceSendBatch,
    PreparedResidentSignalBatch, PreparedResidentSystemTaskReplyBatch,
    PreparedSameOwnerInboxArrival, ResidentRootlessStagedFrontPreparation,
    ResidentStagedFrontPreparation, RoutedArrivalOwnerClaim, SameOwnerInboxArrival,
};
#[cfg(test)]
use publication::InboxPublicationReservation;
#[cfg(test)]
use publication::ResidentInboxPublicationCredit;
#[cfg(test)]
use publication::SchedulerResidentInboxPostcommitKind;
#[cfg(test)]
use publication::restore_prevalidated_send_trace;
#[cfg(test)]
use publication::restore_prevalidated_seq_trace_receive;
mod publication;
#[cfg(test)]
pub(crate) use publication::refuse_deferred_monitor_flush_match_for_test;
pub use publication::{
    DeferredMessagePublicationReservation, InboxMessageInsertionReservation,
    PreparedOwnerLocalAliasSignal, PreparedOwnerLocalDirectMessage,
    PreparedResidentInboxPublication, PreparedResidentSignalPublication,
    PreparedSchedulerResidentInboxPostcommitPublication, PrevalidatedResidentBuiltTermPublication,
    PrevalidatedResidentCallTracePublication, PrevalidatedResidentExitTracePublication,
    PrevalidatedResidentInboxPublication, PrevalidatedResidentSendTracePublication,
    PrevalidatedResidentSeqTraceReceivePublication, PrevalidatedResidentSeqTraceSendPublication,
    PrevalidatedResidentSignalPublication, PrevalidatedResidentStagedPublication,
    PrevalidatedResidentSystemTaskReplyPublication, ResidentCallTraceParts, ResidentExitTraceParts,
    ResidentInboxPublicationCreditRejection, ResidentInboxPublicationInstallFailure,
    ResidentInboxPublicationPreparationError, ResidentInboxPublicationRetry,
    ResidentRootlessStagedPublicationPreparationFailure, ResidentSendTraceParts,
    ResidentSeqTraceReceiveParts, ResidentSeqTraceSendParts,
    ResidentSignalFoldPublicationReservation, ResidentSignalPublicationPreparationError,
    ResidentStagedPublicationPreparationFailure, ResidentSystemTaskReplyParts,
    SchedulerResidentInboxPostcommitPublication,
};
pub(crate) use publication::{DeferredMonitorReceive, PreparedDeferredMonitorFlush};
use publication::{InboxMessageCounts, InboxPublicationBrand, InboxPublicationIdentity};
mod staged;
use staged::StagedSignalKind;
pub use staged::{
    ResidentStagedSignal, RetiredSelectedIntrospectRequest, RetiredSelectedProcessLivenessRequest,
    RetiredSelectedSystemTaskRequest, SelectedIntrospectSourceRetirement, StagedEntry,
    StagedSignal,
};
pub(crate) use staged::{
    SelectedQueuedExitRelationship, SelectedQueuedExitReplyOrder, SelectedQueuedExitSystemTask,
    SelectedSystemTaskRequestId, StagedSystemTaskKind,
};
mod trace_recipes;
#[cfg(test)]
use signal_recipes::PreparedTwoRootSignal;
use trace_recipes::{
    PreparationFailure, ResidentCallTraceShape, ResidentSeqTraceEventTarget,
    ResidentSystemTaskReplyResult, ResidentTraceIdentity,
};
pub use trace_recipes::{
    ResidentCallTraceRecipe, ResidentCallTraceRecipeFailure, ResidentExitTraceRecipe,
    ResidentExitTraceRecipeFailure, ResidentGcTraceInfo, ResidentGcTraceOperation,
    ResidentPortScheduleWhere, ResidentRelationshipTraceOperation, ResidentRelationshipTraceTarget,
    ResidentSendTraceOperation, ResidentSendTraceRecipe, ResidentSendTraceRecipeFailure,
    ResidentSendTraceTarget, ResidentSeqTraceReceiveRecipe, ResidentSeqTraceReceiveRecipeFailure,
    ResidentSeqTraceSendReceiver, ResidentSeqTraceSendRecipe, ResidentSeqTraceSendRecipeFailure,
    ResidentSystemTaskReplyRecipe, ResidentSystemTaskReplyRecipeFailure, ResidentTracePortParts,
    ResidentTracePortTarget,
};
/// Selected custom-tracer event recipe alias for [`ResidentTracePortParts`].
pub type SelectedTracerEventRecipe = ResidentTracePortParts;
mod signal_recipes;
pub use signal_recipes::{
    InboxMessageInsertionReservationRejection, ResidentInboxPublicationReservationRejection,
    ResidentSignalPublicationDraft, ResidentSignalPublicationRecipe, ResidentSignalRecipeRejection,
    SelectedInboundDistExitReasonKind,
};
use signal_recipes::{
    PreparedOneRootSignal, PreparedScalarMessageToken, PreparedSignalTarget,
    ResidentSignalExitKind, ResidentSignalOwnedRoots, ResidentSignalRecipeKind,
};

// ---------------------------------------------------------------------------
// InboxEntry
// ---------------------------------------------------------------------------

/// One slot in the unified arrival-ordered inbox.
///
/// `Signal` is boxed so the enum stays small: the overwhelmingly common
/// `Message` carries a process-heap word and its resident trace token. Signals
/// are boxed because they are less frequent than messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum InboxMessageDataMode {
    /// The message was committed to the receiver's on-heap mailbox mode.
    #[default]
    OnHeap,
    /// The message was committed to the receiver's off-heap mailbox mode.
    OffHeap,
}

impl InboxMessageDataMode {
    #[doc(hidden)]
    pub const fn from_off_heap(off_heap: bool) -> Self {
        if off_heap {
            Self::OffHeap
        } else {
            Self::OnHeap
        }
    }

    #[doc(hidden)]
    pub const fn is_off_heap(self) -> bool {
        matches!(self, Self::OffHeap)
    }
}

/// Admission-time mode and the placement required by the sender's copy fee.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedMessagePlacement {
    OnHeapAuto,
    OnHeapFragment,
    OffHeapFragment,
}

impl SelectedMessagePlacement {
    pub(crate) fn new(mode: InboxMessageDataMode, force_fragment: bool) -> Self {
        match (mode, force_fragment) {
            (InboxMessageDataMode::OnHeap, false) => Self::OnHeapAuto,
            (InboxMessageDataMode::OnHeap, true) => Self::OnHeapFragment,
            (InboxMessageDataMode::OffHeap, _) => Self::OffHeapFragment,
        }
    }

    pub(crate) fn mode(self) -> InboxMessageDataMode {
        match self {
            Self::OnHeapAuto | Self::OnHeapFragment => InboxMessageDataMode::OnHeap,
            Self::OffHeapFragment => InboxMessageDataMode::OffHeap,
        }
    }

    pub(crate) fn forces_fragment(self) -> bool {
        !matches!(self, Self::OnHeapAuto)
    }
}

/// Mutable per-message metadata borrowed during the complete Inbox root pass.
#[doc(hidden)]
pub enum InboxLiteralMessageCarrier<'roots> {
    /// One queued or accepted message in its original source lane.
    Message {
        lane: dreamvm_term::RegionSetLiteralMessageLane,
        ordinal: dreamvm_term::RegionSetLiteralMessageOrdinal,
        payload_root_index: usize,
        label_root_index: Option<usize>,
        fragment_span: &'roots mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        fragment_words: &'roots mut u32,
        data_mode: InboxMessageDataMode,
    },
    /// An alias message still held in its original typed signal position.
    /// Its identity is signal order, not an Inbox message-lane ordinal.
    AliasSignal {
        signal_ordinal: usize,
        payload_root_index: usize,
        label_root_index: Option<usize>,
        fragment_span: &'roots mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        fragment_words: &'roots mut u32,
        data_mode: InboxMessageDataMode,
    },
    /// An alias message temporarily withdrawn from the Inbox while its
    /// receiver-side signal fold retains the original payload.
    FoldedAliasSignal {
        request: crate::ResidentSignalFoldRequest,
        payload_root_index: usize,
        label_root_index: Option<usize>,
        fragment_span: &'roots mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        fragment_words: &'roots mut u32,
        data_mode: InboxMessageDataMode,
    },
    /// A converting signal whose message payload is held by its deferred
    /// builder while the original signal slot remains installed.
    DeferredSignal {
        signal_ordinal: usize,
        deferred_id: u64,
        /// Process-category ordinal for the original resident payload, when
        /// this builder has one and its message carrier owns Fragment data.
        payload_root_index: Option<usize>,
        /// Inbox-signal category ordinal for the separately retained live
        /// sequential-trace label, when one is present.
        label_root_index: Option<usize>,
        fragment_span: &'roots mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        fragment_words: &'roots mut u32,
        data_mode: InboxMessageDataMode,
    },
    /// One already matched message fragment in OTP order.
    MatchedFragment { semantic_words: usize },
}

/// Root coordinates and committed placement for one message in a frozen
/// queue-mode conversion prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct InboxMessageConversionCandidate {
    /// Original append-only source lane.
    pub(crate) lane: dreamvm_term::RegionSetLiteralMessageLane,
    /// Stable publication epoch and deferred-part ordinal.
    pub(crate) ordinal: dreamvm_term::RegionSetLiteralMessageOrdinal,
    /// Checked physical row hint in the source lane. The selected row's stable
    /// identity is revalidated before a copy can commit.
    pub(crate) row_index: usize,
    /// Positions after the already exhausted earlier lanes and this row.
    pub(crate) next_lane_positions: [usize; 3],
    /// Placement committed when the message entered this inbox.
    pub(crate) data_mode: InboxMessageDataMode,
    /// Same-owner arrival slots are visible roots before installation. Such
    /// a row must be awaited rather than copied until its original publication
    /// installs the source value or retires the reservation.
    pub(crate) installed: bool,
}

impl InboxMessageConversionCandidate {
    /// The original source lane, for exact scheduler-side revalidation.
    #[doc(hidden)]
    pub const fn lane(&self) -> dreamvm_term::RegionSetLiteralMessageLane {
        self.lane
    }

    /// The original publication identity, for exact scheduler-side revalidation.
    #[doc(hidden)]
    pub const fn ordinal(&self) -> dreamvm_term::RegionSetLiteralMessageOrdinal {
        self.ordinal
    }
}

/// One installed on-heap message held in its original Inbox row while its
/// queue placement is converted. The source words are copied out before a
/// heap owner loan; publication writes the result back into these same roots.
#[doc(hidden)]
pub struct PreparedInboxMessageQueueDataConversion<'inbox> {
    source_payload: ExecutionWord,
    source_label: Option<ExecutionWord>,
    payload: &'inbox mut ExecutionWord,
    label: Option<&'inbox mut ExecutionWord>,
    fragment_span: &'inbox mut Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    fragment_words: &'inbox mut u32,
    data_mode: &'inbox mut InboxMessageDataMode,
    fragment_state: &'inbox mut Option<InboxFragmentStateBox>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Counter values checked before a message's heap-to-Fragment copy commits.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct PreparedInboxMessageQueueDataConversionCommit {
    fragment_words: u32,
    queued_fragment_words: Option<u32>,
    queued_fragment_span_count: Option<usize>,
}

/// Why a message queue conversion could not preadmit one copied row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum InboxMessageConversionPrepareError {
    /// The selected row no longer has the expected on-heap, unattached source.
    StaleSource,
    /// Fragment custody storage could not be reserved.
    Allocation,
    /// A fragment extent or aggregate count exceeds its representation.
    CapacityOverflow,
    /// Fragment words and the optional span disagree.
    InvalidFragmentSpan,
}

impl PreparedInboxMessageQueueDataConversion<'_> {
    /// The current payload root under its original Inbox row.
    #[doc(hidden)]
    pub const fn source_payload(&self) -> ExecutionWord {
        self.source_payload
    }

    /// The current live sequence-token root, if this message has one.
    #[doc(hidden)]
    pub const fn source_label(&self) -> Option<ExecutionWord> {
        self.source_label
    }

    /// Whether OTP considers this message's payload already attached.
    #[doc(hidden)]
    pub fn is_attached(&self) -> bool {
        self.fragment_span.is_some()
    }

    /// Reclassify an already attached message without copying its payload.
    ///
    /// OTP skips attached messages when moving a queue off heap. Only the
    /// on-heap aggregate changes; the source receipt and fragment word count
    /// remain with the same message row.
    #[doc(hidden)]
    pub fn commit_already_attached(self) {
        assert_eq!(*self.data_mode, InboxMessageDataMode::OnHeap);
        assert!(self.fragment_span.is_some());
        let state = self
            .fragment_state
            .as_mut()
            .expect("an attached message retains its fragment accounting owner");
        state.queued_on_heap_fragment_words = state
            .queued_on_heap_fragment_words
            .checked_sub(*self.fragment_words)
            .expect("attached on-heap fragments remain in their exact subtotal");
        *self.data_mode = InboxMessageDataMode::OffHeap;
    }

    /// Reserve fragment custody and precheck counters before the owner tail
    /// becomes visible. The copy path starts with an unattached on-heap row.
    #[doc(hidden)]
    pub fn prepare_copy_commit(
        &mut self,
        fragment_words: usize,
        has_fragment_span: bool,
    ) -> Result<PreparedInboxMessageQueueDataConversionCommit, InboxMessageConversionPrepareError>
    {
        if *self.data_mode != InboxMessageDataMode::OnHeap
            || self.fragment_span.is_some()
            || *self.fragment_words != 0
        {
            return Err(InboxMessageConversionPrepareError::StaleSource);
        }
        let fragment_words = u32::try_from(fragment_words)
            .map_err(|_| InboxMessageConversionPrepareError::CapacityOverflow)?;
        if fragment_words != 0 && !has_fragment_span {
            return Err(InboxMessageConversionPrepareError::InvalidFragmentSpan);
        }
        let (queued_fragment_words, queued_fragment_span_count) = if has_fragment_span {
            let state = Inbox::ensure_fragment_state(self.fragment_state)
                .map_err(|_| InboxMessageConversionPrepareError::Allocation)?;
            let queued_fragment_words = state
                .queued_fragment_words
                .checked_add(fragment_words)
                .ok_or(InboxMessageConversionPrepareError::CapacityOverflow)?;
            let queued_fragment_span_count = state
                .queued_fragment_span_count
                .checked_add(1)
                .ok_or(InboxMessageConversionPrepareError::CapacityOverflow)?;
            state
                .matched_fragments
                .try_reserve(queued_fragment_span_count)
                .map_err(|_| InboxMessageConversionPrepareError::Allocation)?;
            (
                Some(queued_fragment_words),
                Some(queued_fragment_span_count),
            )
        } else {
            (None, None)
        };
        Ok(PreparedInboxMessageQueueDataConversionCommit {
            fragment_words,
            queued_fragment_words,
            queued_fragment_span_count,
        })
    }

    /// Publish the copied roots and attachment after all owner preparation
    /// has succeeded. No allocation or fallible arithmetic remains here.
    #[doc(hidden)]
    pub fn commit_copy(
        self,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        prepared: PreparedInboxMessageQueueDataConversionCommit,
    ) {
        assert_eq!(*self.data_mode, InboxMessageDataMode::OnHeap);
        assert!(self.fragment_span.is_none());
        assert_eq!(self.source_label.is_some(), label.is_some());
        assert_eq!(
            fragment_span.is_some(),
            prepared.queued_fragment_span_count.is_some(),
            "the attached Fragment span owns its preadmitted Inbox credit"
        );
        *self.payload = payload;
        if let (Some(destination), Some(label)) = (self.label, label) {
            *destination = label;
        }
        *self.fragment_span = fragment_span;
        *self.fragment_words = prepared.fragment_words;
        if let (Some(queued_fragment_words), Some(queued_fragment_span_count)) = (
            prepared.queued_fragment_words,
            prepared.queued_fragment_span_count,
        ) {
            let state = self
                .fragment_state
                .as_mut()
                .expect("a copied Fragment span retains its preadmitted owner");
            state.queued_fragment_words = queued_fragment_words;
            state.queued_fragment_span_count = queued_fragment_span_count;
        } else {
            assert_eq!(prepared.fragment_words, 0);
        }
        *self.data_mode = InboxMessageDataMode::OffHeap;
    }
}

/// One ordered entry in a process inbox.
#[derive(Debug)]
pub enum InboxEntry {
    /// A plain message delivered by `send`, with its optional seq_trace token.
    ///
    /// The token is boxed because it is `None` for almost every message, and a
    /// `None` slot is a single null pointer.
    Message {
        /// The process-heap word (arrival order; what `receive` scans).
        term: ExecutionWord,

        /// The resident three-state token. Its live label, when present, is a
        /// word in the same process heap as `term`.
        token: ResidentInboxMsgToken,

        /// Exact selected publication, stable across heap moves and deque edits.
        publication_epoch: Option<NonZeroU64>,

        /// Original signal publication, retained when a priority alias folds
        /// into this lane after a later continuation was accepted.
        source_signal_epoch: Option<NonZeroU64>,

        /// Mailbox storage mode captured when this message was accepted.
        data_mode: InboxMessageDataMode,

        /// Words of this message that arrived as an attached fragment
        /// (OTP's `mbuf_sz` share once received); zero when the copy landed
        /// on the receiver heap or the collector has since absorbed it.
        fragment_words: u32,

        /// Exact source allocations retained by this attached message. The
        /// value moves to `Inbox::matched_fragments` when receive removes the
        /// message, matching OTP's transfer from `mbuf` to `msg_frag`.
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
}

/// Fallibly prepared capacity and the rootless marker for one queue-mode
/// transition. The marker is published only with its pending task.
#[doc(hidden)]
pub struct PreparedMessageQueueDataConversionMarker {
    signal: Box<Signal>,
    next_signal_count: usize,
}

impl PreparedMessageQueueDataConversionMarker {
    pub(crate) fn install_record(&mut self, request: crate::PendingMessageQueueDataConversion) {
        *self.signal = Signal::MessageQueueDataConversion(request);
    }
}

/// One actual attached message-fragment source moved from its queued message
/// into matched-message custody without allocating at receive time.
#[derive(Debug)]
pub(super) struct InboxFragmentSpan {
    pub(super) source: dreamvm_term::RegionSetLiteralAreaFragmentSpan,
    semantic_words: usize,
}

#[derive(Debug, Default)]
struct InboxFragmentState {
    received_fragment_words: u32,
    matched_fragments: Vec<InboxFragmentSpan>,
    queued_on_heap_fragment_words: u32,
    queued_fragment_words: u32,
    queued_fragment_span_count: usize,
}

#[derive(Debug)]
struct InboxFragmentStateBox(Box<[InboxFragmentState; 1]>);

#[cfg(test)]
std::thread_local! {
    static REFUSE_FRAGMENT_STATE_ALLOCATION: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

impl InboxFragmentStateBox {
    fn try_new() -> Result<Self, ()> {
        #[cfg(test)]
        if REFUSE_FRAGMENT_STATE_ALLOCATION.replace(false) {
            return Err(());
        }
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(InboxFragmentState::default());
        Ok(Self(storage.into_boxed_slice().try_into().unwrap_or_else(
            |_| unreachable!("one fragment state retains its admitted storage"),
        )))
    }
}

impl core::ops::Deref for InboxFragmentStateBox {
    type Target = InboxFragmentState;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl core::ops::DerefMut for InboxFragmentStateBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

/// Message metadata retained at an already converted signal's original slot.
/// Its payload roots live in the process's existing deferred builder.
#[derive(Debug)]
#[doc(hidden)]
pub struct DeferredSignalMessage {
    pub(crate) priority: bool,
    pub(crate) token: DeferredSignalToken,
    pub(crate) epoch: NonZeroU64,
    pub(crate) message_data: crate::signal_queue::ResidentSignalMessageData,
}

#[derive(Debug)]
pub(crate) enum DeferredSignalToken {
    Resident(ResidentInboxMsgToken),
    Owned {
        purpose: ResidentStagedSeqTrace,
        monitor_down: Option<ResidentMonitorDownMessageBox>,
    },
}

impl DeferredSignalToken {
    pub(crate) fn live_label(&self) -> Option<ExecutionWord> {
        match self {
            Self::Resident(token) => token.live_label(),
            Self::Owned { .. } => None,
        }
    }

    pub(crate) fn live_label_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Resident(token) => token.live_label_mut(),
            Self::Owned { .. } => None,
        }
    }

    fn final_root_count(&self) -> usize {
        match self {
            Self::Resident(token) => message_gc_root_count(token),
            Self::Owned { purpose, .. } => {
                1 + usize::from(matches!(purpose, ResidentStagedSeqTrace::Live(_)))
            }
        }
    }

    fn reset_seq_trace(&mut self) {
        match self {
            Self::Resident(token) => {
                token.reset_seq_trace();
            }
            Self::Owned { purpose, .. } => *purpose = ResidentStagedSeqTrace::Reset,
        }
    }

    fn reset_stale_seq_trace(&mut self) {
        match self {
            Self::Resident(token) => {
                token.reset_stale_seq_trace();
            }
            Self::Owned { purpose, .. } => {
                if matches!(purpose, ResidentStagedSeqTrace::Live(metadata) if !metadata.is_current())
                {
                    *purpose = ResidentStagedSeqTrace::Reset;
                }
            }
        }
    }

    fn finish(self, label: Option<ExecutionWord>) -> ResidentInboxMsgToken {
        match self {
            Self::Resident(token) => {
                assert!(label.is_none());
                token
            }
            Self::Owned {
                purpose,
                monitor_down,
            } => {
                let token = match purpose {
                    ResidentStagedSeqTrace::Preserve => ResidentInboxMsgToken::Undefined,
                    ResidentStagedSeqTrace::Reset => ResidentInboxMsgToken::Nil,
                    ResidentStagedSeqTrace::Live(metadata) => {
                        ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                            label: label
                                .expect("the original owned label joins its message terminal"),
                            metadata,
                        })
                    }
                };
                match monitor_down {
                    Some(down) => ResidentInboxMsgToken::MonitorDown(down.install_token(token)),
                    None => token,
                }
            }
        }
    }
}

/// Exact identity of one selected message after mailbox publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct SelectedInboxMessageBookmark {
    priority: bool,
    epoch: NonZeroU64,
}

/// Preallocated selected mailbox rewrite for one purpose-specific flush.
///
/// Classification and every allocation complete before the caller mutates the
/// process heap. The later commit only moves retained entries into the exact
/// reserved deques and updates scalar accounting.
#[doc(hidden)]
pub struct PreparedResidentMessageFlush {
    priority_remove: Box<[bool]>,
    ordinary_remove: Box<[bool]>,
    priority_kept: VecDeque<InboxEntry>,
    ordinary_kept: VecDeque<InboxEntry>,
    final_removals: u64,
}

/// Why a selected mailbox flush could not be prepared without mutation.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMessageFlushPreparationFailure<E> {
    /// Exact decision or retained-entry scratch could not be reserved.
    Capacity,
    /// One resident message could not be classified under its owner borrow.
    Classify(E),
    /// The nonrepeating mailbox removal generation would be exhausted.
    GenerationExhausted,
}

#[inline]
fn message_gc_root_count(token: &ResidentInboxMsgToken) -> usize {
    token.gc_root_count()
}

pub use dreamvm_resources::seq_trace::{
    seq_trace_counter_from_serial, seq_trace_serial_from_counter,
};
/// Scalar state of one live sequential-trace token stored beside a mailbox
pub use dreamvm_resources::{OwnedSeqTraceToken, ResidentSeqTraceMetadata};

/// Exact sequence-token purpose for a scheduler-owned mailbox insertion.
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageTokenPurpose {
    Preserve,
    Reset,
    Install(ResidentSeqTraceMetadata),
}

/// Destination-neutral selected user-send payload.
///
/// The message and optional live sequential token are immutable owned roots.
/// A local mailbox, process alias, channel alias, or distribution terminal
/// consumes this carrier exactly once. No destination-specific resident word
/// or heap authority is retained here.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "an owned send payload must publish or retire"]
pub struct ResidentOwnedSendPayload {
    message: OwnedTerm,
    token: Option<OwnedSeqTraceToken>,
}

impl ResidentOwnedSendPayload {
    pub(crate) fn new(message: OwnedTerm, token: Option<OwnedSeqTraceToken>) -> Self {
        Self { message, token }
    }

    /// Form one tokenless selected payload from an off-VM canonical source.
    #[doc(hidden)]
    pub fn from_owned_message(message: OwnedTerm) -> Self {
        Self {
            message,
            token: None,
        }
    }

    /// Convert this destination-neutral source into one local user message.
    #[doc(hidden)]
    pub fn into_local_message(
        self,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> ResidentStagedMessage {
        let roles = Vec::with_capacity(2);
        self.into_local_message_with_storage(priority, from, roles)
    }

    /// Convert this source with destination-reserved role storage.
    #[doc(hidden)]
    pub fn into_local_message_with_storage(
        self,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
        mut roles: Vec<OwnedTerm>,
    ) -> ResidentStagedMessage {
        let Self { message, token } = self;
        assert!(roles.is_empty());
        assert!(roles.capacity() > usize::from(token.is_some()));
        roles.push(message);
        let token = match token {
            None => ResidentStagedSeqTrace::Reset,
            Some(token) => {
                let (label, metadata) = token.into_parts();
                roles.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        ResidentStagedMessage::from_owned_source(roles, token, priority, from)
            .expect("one destination-neutral send retains its declared roles")
    }

    /// Split the exact payload and optional distribution token.
    #[doc(hidden)]
    pub fn into_owned_parts(self) -> (OwnedTerm, Option<OwnedSeqTraceToken>) {
        (self.message, self.token)
    }

    /// Bind one native `exit/2` source to a local process signal.
    ///
    /// The caller supplies destination-reserved role storage, so the
    /// conversion cannot refuse after the sender's sequential token advances.
    /// A tokenless exit deliberately carries the reset state, while a live
    /// token contributes its immutable label beside an abnormal reason.
    #[doc(hidden)]
    pub fn into_exit_signal_with_storage(
        self,
        from: dreamvm_term::Pid,
        normal_kills: bool,
        mut roots: Vec<OwnedTerm>,
    ) -> ResidentSignalPublicationRecipe {
        let Self { message, token } = self;
        assert!(roots.is_empty());
        let reason = match message.as_portable_atom().map(|atom| atom.as_str()) {
            Some("normal") => ResidentSignalExitKind::Normal,
            Some("kill") => ResidentSignalExitKind::Kill,
            _ => ResidentSignalExitKind::Abnormal,
        };
        let root_count = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal))
            + usize::from(token.is_some());
        assert!(roots.capacity() >= root_count);
        if matches!(reason, ResidentSignalExitKind::Abnormal) {
            roots.push(message);
        } else {
            drop(message);
        }
        let trace = token.map(|token| {
            let (label, metadata) = token.into_parts();
            roots.push(label);
            metadata
        });
        ResidentSignalPublicationRecipe {
            accepted_placement: None,
            roots: (!roots.is_empty()).then_some(ResidentSignalOwnedRoots::Batch(roots)),
            kind: ResidentSignalRecipeKind::Exit {
                from,
                origin: ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit: false,
                normal_kills,
                trace,
                priority: false,
            },
        }
    }

    /// Bind this source with destination-reserved role storage.
    #[doc(hidden)]
    pub fn into_alias_signal_with_storage(
        self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
        mut roots: Vec<OwnedTerm>,
    ) -> ResidentSignalPublicationRecipe {
        assert!(roots.is_empty());
        assert!(roots.capacity() > usize::from(self.token.is_some()));
        let Self { message, token } = self;
        roots.push(message);
        let token = match token {
            None => ResidentStagedSeqTrace::Reset,
            Some(token) => {
                let (label, metadata) = token.into_parts();
                roots.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        ResidentSignalPublicationRecipe {
            accepted_placement: None,
            roots: Some(ResidentSignalOwnedRoots::Batch(roots)),
            kind: ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            },
        }
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceToken {
    pub(crate) label: ExecutionWord,
    pub(crate) metadata: ResidentSeqTraceMetadata,
}

impl ResidentSeqTraceToken {
    pub(crate) fn selected_from_built(
        label: dreamvm_gc::ProcessBuiltTerm,
        metadata: ResidentSeqTraceMetadata,
        owner_nil: ExecutionWord,
    ) -> Self {
        let mut token = Self {
            label: owner_nil,
            metadata,
        };
        label.publish_into(&mut token.label);
        token
    }

    pub(crate) fn is_current(&self) -> bool {
        self.metadata.is_current()
    }

    pub(crate) fn prepared_for_send(
        &self,
        sender: dreamvm_term::Pid,
        clock: u64,
        lastcnt: u64,
    ) -> Self {
        let mut prepared = Self {
            label: self.label,
            metadata: self.metadata.clone(),
        };
        prepared.advance_for_send(sender, clock, lastcnt);
        prepared
    }

    pub(crate) fn advance_for_send(&mut self, sender: dreamvm_term::Pid, clock: u64, lastcnt: u64) {
        self.metadata.serial_curr = seq_trace_serial_from_counter(clock);
        self.metadata.serial_prev = seq_trace_serial_from_counter(lastcnt);
        self.metadata.sender = Some(sender.into());
    }

    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, ResidentSeqTraceMetadata) {
        (self.label, self.metadata.clone())
    }

    #[cfg(test)]
    pub(crate) fn fixture(label: ExecutionWord, serial_prev: i64, serial_curr: i64) -> Self {
        Self {
            label,
            metadata: ResidentSeqTraceMetadata {
                generation: None,
                serial_prev,
                serial_curr,
                send: true,
                recv: false,
                print: false,
                timestamp: false,
                monotonic_timestamp: false,
                strict_monotonic_timestamp: false,
                sender: None,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn serial_pair(&self) -> (i64, i64) {
        (self.metadata.serial_prev, self.metadata.serial_curr)
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxMsgToken {
    Undefined,
    Nil,
    Token(ResidentSeqTraceToken),
    /// A delivered monitor `DOWN` and its ordinary sequential-trace state.
    ///
    /// The special carrier is boxed so the existing inline live-token variant
    /// continues to determine [`InboxEntry`] size. Ordinary messages therefore
    /// pay no per-entry storage cost for demonitor flush metadata.
    MonitorDown(ResidentMonitorDownMessageBox),
}

/// Exact rootless identity of one selected receive candidate.
///
/// The token carries only the mailbox lane, physical slot, and the inbox's
/// nonrepeating receive generation. It cannot expose the payload or live trace
/// label and cannot remove an entry by itself. An active interpreter task or
/// bounded native detach retains it; every inbox terminal revalidates the
/// complete coordinate before changing a cursor or entry. The role preserves
/// BEAM match custody while native detach retains fresh priority-first checks.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentReceiveCandidate {
    lane: ResidentReceiveLane,
    index: usize,
    generation: core::num::NonZeroU64,
    /// The BEAM interpreter retains its match across required self service.
    /// Native scan candidates still requalify priority-first on every turn.
    role: ResidentReceiveCandidateRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentReceiveCandidateRole {
    BeamMatch,
    NativeScan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentReceiveLane {
    Priority,
    Ordinary,
}

/// Independent selected native-mailbox scan position.
///
/// These cursors never read or modify the BEAM receive save pointers. A
/// mailbox removal changes the shared generation and conservatively restarts
/// both lanes, while tail publication lets each lane continue incrementally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentMailboxAwaitCursor {
    priority: usize,
    ordinary: usize,
    generation: core::num::NonZeroU64,
}

/// Exact rootless coordinate selected by one native mailbox-await scan.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResidentMailboxAwaitCandidate {
    lane: ResidentReceiveLane,
    index: usize,
    generation: core::num::NonZeroU64,
}

impl ResidentReceiveCandidate {
    /// Rootless generation used to correlate one interpreter request.
    #[must_use]
    #[doc(hidden)]
    pub const fn generation(&self) -> core::num::NonZeroU64 {
        self.generation
    }
}

/// Why an exact selected receive candidate no longer names the mailbox front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentReceiveCandidateRejection {
    /// The mailbox cursor, removal generation, or physical lane changed.
    Stale,
    /// The receive generation can no longer advance without reuse.
    GenerationExhausted,
}

#[derive(Debug)]
struct ResidentMonitorDownMessage {
    monitor_ref: Ref,
    token: ResidentInboxMsgToken,
}

/// One-pointer cold carrier for a delivered monitor `DOWN` identity.
///
/// Construction reserves exact backing fallibly before the inbox reservation
/// can consume publication authority. The wrapper is private so no generic
/// mailbox-purpose tag or resident token capability escapes this module.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentMonitorDownMessageBox(Box<[ResidentMonitorDownMessage; 1]>);

impl ResidentMonitorDownMessageBox {
    fn try_new(monitor_ref: Ref) -> Result<Self, std::collections::TryReserveError> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1)?;
        storage.push(ResidentMonitorDownMessage {
            monitor_ref,
            token: ResidentInboxMsgToken::Undefined,
        });
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one prepared DOWN carrier retains one slot"));
        Ok(Self(storage))
    }

    fn monitor_ref(&self) -> &Ref {
        &self.0[0].monitor_ref
    }

    fn token(&self) -> &ResidentInboxMsgToken {
        &self.0[0].token
    }

    fn token_mut(&mut self) -> &mut ResidentInboxMsgToken {
        &mut self.0[0].token
    }

    fn install_token(mut self, token: ResidentInboxMsgToken) -> Self {
        debug_assert!(matches!(self.0[0].token, ResidentInboxMsgToken::Undefined));
        self.0[0].token = token;
        self
    }

    fn into_token(mut self) -> ResidentInboxMsgToken {
        std::mem::replace(&mut self.0[0].token, ResidentInboxMsgToken::Undefined)
    }
}

impl ResidentInboxMsgToken {
    fn admit_seq_trace_destination(&mut self, service: &crate::SeqTraceResetGeneration) {
        match self {
            Self::Token(token) => token.metadata.admit_destination(service),
            Self::MonitorDown(message) => message.token_mut().admit_seq_trace_destination(service),
            Self::Undefined | Self::Nil => {}
        }
    }

    fn reset_stale_seq_trace(&mut self) -> usize {
        match self {
            Self::Token(token) if !token.is_current() => self.reset_seq_trace(),
            Self::MonitorDown(message) => message.token_mut().reset_stale_seq_trace(),
            _ => 0,
        }
    }

    fn gc_root_count(&self) -> usize {
        match self {
            Self::Undefined | Self::Nil => 1,
            Self::Token(_) => 2,
            Self::MonitorDown(message) => message.token().gc_root_count(),
        }
    }

    fn reset_seq_trace(&mut self) -> usize {
        let before = self.gc_root_count();
        match self {
            Self::MonitorDown(message) => {
                message.token_mut().reset_seq_trace();
            }
            Self::Undefined | Self::Nil | Self::Token(_) => *self = Self::Nil,
        }
        before - self.gc_root_count()
    }

    pub(crate) fn live_label(&self) -> Option<ExecutionWord> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => Some(token.label),
            Self::MonitorDown(message) => message.token().live_label(),
        }
    }

    fn live_trace_parts(&self) -> Option<(ExecutionWord, ResidentSeqTraceMetadata)> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => token
                .is_current()
                .then(|| (token.label, token.metadata.clone())),
            Self::MonitorDown(message) => message.token().live_trace_parts(),
        }
    }

    pub(crate) fn live_label_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Undefined | Self::Nil => None,
            Self::Token(token) => {
                token.metadata.retain_scalar_contract();
                Some(&mut token.label)
            }
            Self::MonitorDown(message) => message.token_mut().live_label_mut(),
        }
    }

    pub(crate) fn monitor_down_ref(&self) -> Option<&Ref> {
        match self {
            Self::MonitorDown(message) => Some(message.monitor_ref()),
            Self::Undefined | Self::Nil | Self::Token(_) => None,
        }
    }

    pub(crate) fn into_seq_trace_token(self) -> Self {
        match self {
            Self::MonitorDown(message) => message.into_token(),
            token => token,
        }
    }
}

/// One staged mailbox payload with its exact token and priority intent.
///
/// Detached sources own their payload and optional live sequential-trace label
/// together. A same-owner copied source carries only a locator for the original
/// receiver Inbox root; it uses reset and owns no sender or receiver word.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a staged resident message must stage, publish, or retire"]
pub struct ResidentStagedMessage {
    source: ResidentStagedMessageSource,
    token: ResidentStagedSeqTrace,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
    accepted_placement: Option<SelectedMessagePlacement>,
}

#[derive(Debug)]
enum ResidentStagedMessageSource {
    Owned(Vec<dreamvm_term::OwnedTerm>),
    PortableSmall(dreamvm_term::PortableSmallMessage),
    SameOwner(SameOwnerInboxArrival),
    NativeRecipe(Box<ResidentMessageBuildRecipe>),
}

/// Recipient-side messages share the existing retained build transaction.
#[derive(Clone, Debug)]
pub(crate) enum ResidentMessageBuildRecipe {
    Native(dreamvm_resources::OwnedMessageBuildRecipe),
    Timeout {
        envelope_ref: Ref,
        message: OwnedTerm,
    },
}

impl ResidentMessageBuildRecipe {
    /// Build scalar timeout envelopes without a plan or complete-root admission.
    /// Cursor refusal rolls back, leaving the recipe available to the builder.
    fn try_build_young_timeout(
        &self,
        heap: &mut ProcessTermScope<'_>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<Option<dreamvm_gc::ProcessBuiltTerm>, RegionSetTermBuildRejection> {
        let Self::Timeout {
            envelope_ref,
            message,
        } = self
        else {
            return Ok(None);
        };
        if !envelope_ref.is_internal() {
            return Ok(None);
        }
        let timeout = atoms
            .intern("timeout")
            .ok()
            .and_then(|atom| heap.atom(&atom).ok());
        let message = if message.is_portable_nil() {
            Some(heap.nil())
        } else if message.is_portable_empty_tuple() {
            Some(heap.empty_tuple())
        } else if let Some(value) = message.as_portable_small() {
            dreamvm_term::execution_word_proof().small(value).ok()
        } else if let Some(atom) = message.as_portable_atom() {
            atoms
                .intern(atom.as_str())
                .ok()
                .and_then(|atom| heap.atom(&atom).ok())
        } else {
            None
        };
        let (Some(timeout), Some(message)) = (timeout, message) else {
            return Ok(None);
        };
        // Local references use three physical words, or four for a wide
        // reference. Their arity-three envelope adds four tuple words.
        let words = if envelope_ref.ids().len() > 3 { 8 } else { 7 };
        heap.with_young_built_term(words, 0, |cursor| {
            let reference = cursor.alloc_reference(envelope_ref)?;
            let fields = [timeout, reference, message];
            cursor.alloc_tuple_with(fields.len(), |_, index| Ok(fields[index]))
        })
    }

    pub(crate) fn prepare_plan(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        self.prepare_message_plan(false)
    }

    pub(crate) fn prepare_deferred_message_plan(
        self,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        self.prepare_message_plan(true)
    }

    fn prepare_message_plan(
        self,
        deferred: bool,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        match self {
            Self::Native(recipe) => {
                if deferred {
                    recipe.prepare_deferred_message_plan()
                } else {
                    recipe.prepare_plan()
                }
            }
            Self::Timeout {
                envelope_ref,
                message,
            } => PreparedTermBuildPlan::build(0, move |builder, roots| {
                if !roots.is_empty() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let timeout = builder.atom(erly_symbols::Atom::known("timeout"))?;
                let reference = builder.reference(envelope_ref)?;
                let message = if message.is_portable_nil() {
                    builder.nil()?
                } else if message.is_portable_empty_tuple() {
                    builder.tuple(&[])?
                } else if let Some(value) = message.as_portable_small() {
                    builder.small(value)?
                } else if let Some(atom) = message.as_portable_atom() {
                    builder.atom(atom.clone())?
                } else {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                };
                let tuple = builder.tuple(&[timeout, reference, message])?;
                let result = if deferred {
                    builder.tuple(&[tuple])?
                } else {
                    tuple
                };
                builder.select_result(result)
            }),
        }
    }
}

#[derive(Debug)]
pub(crate) enum ResidentStagedSeqTrace {
    Preserve,
    Reset,
    Live(ResidentSeqTraceMetadata),
}

impl ResidentStagedMessage {
    pub(crate) fn selected_send_priority(&self) -> bool {
        self.priority
    }
    pub(super) fn selected_send_has_token(&self) -> bool {
        matches!(self.token, ResidentStagedSeqTrace::Live(_))
    }
    pub(super) fn take_selected_send_roles(&mut self) -> Vec<OwnedTerm> {
        let ResidentStagedMessageSource::Owned(roles) = &mut self.source else {
            unreachable!("a selected send retains its detached roles");
        };
        std::mem::take(roles)
    }

    pub(super) fn restore_selected_send_roles(&mut self, replacement: Vec<OwnedTerm>) {
        let ResidentStagedMessageSource::Owned(roles) = &mut self.source else {
            unreachable!("a selected send retains its detached roles");
        };
        assert!(roles.is_empty(), "the selected roles are withdrawn once");
        assert_eq!(
            replacement.len(),
            1 + usize::from(matches!(self.token, ResidentStagedSeqTrace::Live(_)))
        );
        *roles = replacement;
    }

    pub(super) fn reset_selected_send_token(&mut self) {
        assert!(matches!(self.token, ResidentStagedSeqTrace::Live(_)));
        self.token = ResidentStagedSeqTrace::Reset;
    }

    /// Retain a source-free native socket registry message at its original
    /// Arrival position. The receiver builds it under its complete roots.
    #[doc(hidden)]
    pub fn socket_registry(
        add: bool,
        socket: dreamvm_term::Ref,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Self {
        Self {
            source: ResidentStagedMessageSource::NativeRecipe(Box::new(
                ResidentMessageBuildRecipe::Native(
                    dreamvm_resources::OwnedMessageBuildRecipe::SocketRegistry {
                        action: if add {
                            dreamvm_resources::SocketRegistryAction::Add
                        } else {
                            dreamvm_resources::SocketRegistryAction::Delete
                        },
                        socket,
                    },
                ),
            )),
            token: ResidentStagedSeqTrace::Preserve,
            priority: false,
            from,
            accepted_placement: None,
        }
    }

    /// Retain one selected system payload without changing the receiver token.
    ///
    /// VM-generated messages such as OS-signal notifications have no sending
    /// process token. They preserve the destination's current sequential-trace
    /// token rather than applying ordinary user-send reset semantics.
    #[doc(hidden)]
    pub fn try_from_selected_system_payload(
        payload: dreamvm_term::OwnedTerm,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<Self, dreamvm_term::OwnedTerm> {
        let mut source = Vec::new();
        if source.try_reserve_exact(1).is_err() {
            return Err(payload);
        }
        source.push(payload);
        match Self::from_owned_source(source, ResidentStagedSeqTrace::Preserve, false, from) {
            Ok(message) => Ok(message),
            Err(mut source) => Err(source
                .pop()
                .expect("the selected system source retains exactly one payload")),
        }
    }

    /// Retain one selected timer message for ordinary mailbox publication.
    ///
    /// Timer delivery preserves the destination's sequential trace token. A
    /// deferred scalar timeout builds its tuple directly in the recipient heap,
    /// retaining the original envelope reference across suspension and retries.
    #[doc(hidden)]
    pub fn try_from_selected_timer_payload(
        payload: dreamvm_timer::SelectedTimerMessage,
    ) -> Result<Self, dreamvm_timer::SelectedTimerMessage> {
        let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
            "clock_service",
        ));
        match payload {
            dreamvm_timer::SelectedTimerMessage::Term(payload) => {
                Self::try_from_selected_system_payload(payload, from)
                    .map_err(dreamvm_timer::SelectedTimerMessage::Term)
            }
            dreamvm_timer::SelectedTimerMessage::DeferredTimeout {
                envelope_ref,
                message,
            } => Ok(Self {
                source: ResidentStagedMessageSource::NativeRecipe(Box::new(
                    ResidentMessageBuildRecipe::Timeout {
                        envelope_ref,
                        message,
                    },
                )),
                token: ResidentStagedSeqTrace::Preserve,
                priority: false,
                from,
                accepted_placement: None,
            }),
        }
    }

    /// Couple one compact portable small message to tokenless local-send delivery.
    #[doc(hidden)]
    pub fn from_portable_small(
        small: dreamvm_term::PortableSmallMessage,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Self {
        Self {
            source: ResidentStagedMessageSource::PortableSmall(small),
            token: ResidentStagedSeqTrace::Reset,
            priority,
            from,
            accepted_placement: None,
        }
    }

    /// Couple one immutable owned source to its exact mailbox token state.
    ///
    /// Roles are payload first and, for a live token, label second. The source
    /// retains neither a sender word nor a Fragment coordinate.
    pub(crate) fn from_owned_source(
        source: Vec<dreamvm_term::OwnedTerm>,
        token: ResidentStagedSeqTrace,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<Self, Vec<dreamvm_term::OwnedTerm>> {
        let expected = 1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)));
        if source.len() != expected {
            return Err(source);
        }
        Ok(Self {
            source: ResidentStagedMessageSource::Owned(source),
            token,
            priority,
            from,
            accepted_placement: None,
        })
    }

    pub(crate) fn into_deferred_message_parts(
        self,
    ) -> (
        Vec<OwnedTerm>,
        ResidentStagedSeqTrace,
        dreamvm_resources::SelectedMessageFrom,
        Option<ResidentMessageBuildRecipe>,
    ) {
        let (roles, registry) = match self.source {
            ResidentStagedMessageSource::Owned(roles) => (roles, None),
            ResidentStagedMessageSource::PortableSmall(small) => (
                Vec::new(),
                Some(ResidentMessageBuildRecipe::Native(
                    dreamvm_resources::OwnedMessageBuildRecipe::PortableSmall(std::sync::Arc::new(
                        small,
                    )),
                )),
            ),
            ResidentStagedMessageSource::NativeRecipe(recipe) => (Vec::new(), Some(*recipe)),
            ResidentStagedMessageSource::SameOwner(_) => {
                unreachable!("a deferred arrival owns its original input")
            }
        };
        (roles, self.token, self.from, registry)
    }

    /// Borrow OTP's exact message origin while this source remains staged.
    #[doc(hidden)]
    pub fn from(&self) -> &dreamvm_resources::SelectedMessageFrom {
        &self.from
    }

    fn root_count(&self) -> usize {
        1 + usize::from(matches!(self.token, ResidentStagedSeqTrace::Live(_)))
    }
}

impl InboxMessageCounts {
    const MESSAGE_BITS: u32 = 31;
    const MESSAGE_MASK: u64 = (1_u64 << Self::MESSAGE_BITS) - 1;
    const ROOT_SHIFT: u32 = Self::MESSAGE_BITS;
    const ROOT_MAX: u64 = (1_u64 << (u64::BITS - Self::ROOT_SHIFT)) - 1;

    #[inline]
    fn message_len(&self) -> usize {
        usize::try_from(self.0 & Self::MESSAGE_MASK)
            .expect("the packed inbox message count fits usize")
    }

    #[inline]
    fn gc_root_count(&self) -> usize {
        usize::try_from(self.0 >> Self::ROOT_SHIFT).expect("the packed inbox root count fits usize")
    }

    fn checked_add(&self, messages: usize, gc_roots: usize) -> Option<Self> {
        let messages = self.message_len().checked_add(messages)?;
        let gc_roots = self.gc_root_count().checked_add(gc_roots)?;
        let messages = u64::try_from(messages).ok()?;
        let gc_roots = u64::try_from(gc_roots).ok()?;
        if messages > Self::MESSAGE_MASK || gc_roots > Self::ROOT_MAX {
            return None;
        }
        Some(Self(messages | (gc_roots << Self::ROOT_SHIFT)))
    }

    fn remove(&mut self, messages: usize, gc_roots: usize) {
        let messages = self
            .message_len()
            .checked_sub(messages)
            .expect("inbox message count underflowed");
        let gc_roots = self
            .gc_root_count()
            .checked_sub(gc_roots)
            .expect("inbox GC root count underflowed");
        self.0 = (messages as u64) | ((gc_roots as u64) << Self::ROOT_SHIFT);
    }
}

/// Heap-bearing slots exposed by one on-heap inbox message.
///
/// The residency bit applies to the whole message entry. An off-heap message
/// owns both its payload and any sequential-trace label in its fragment, so
/// neither slot participates in process collection. Keeping the two kinds in
/// one visitor prevents the label from becoming a second mailbox root list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum InboxRootKind {
    /// A queued or accepted receiver-local BEAM message payload.
    Message,
    /// The arbitrary label carried by a live sequential-trace token.
    SeqTraceLabel,
    /// Abnormal exit reason retained by an accepted signal.
    SignalExitReason,
    /// Sequential-trace label retained by an accepted exit signal.
    SignalSeqTraceLabel,
    /// Custom first element retained by an accepted monitor-down signal.
    SignalDownTag,
    /// Monitor-down reason retained by an accepted signal.
    SignalDownReason,
    /// Opaque request identifier retained by an accepted system task.
    SignalSystemTaskRequestId,
    /// Alias-message payload retained by an accepted signal.
    SignalAliasMessage,
    /// Sequential-trace label retained by an accepted alias message.
    SignalAliasSeqTraceLabel,
}

const fn inbox_signal_root_kind(kind: SignalExecutionRootKind) -> InboxRootKind {
    match kind {
        SignalExecutionRootKind::ExitReason => InboxRootKind::SignalExitReason,
        SignalExecutionRootKind::SeqTraceLabel => InboxRootKind::SignalSeqTraceLabel,
        SignalExecutionRootKind::DownTag => InboxRootKind::SignalDownTag,
        SignalExecutionRootKind::DownReason => InboxRootKind::SignalDownReason,
        SignalExecutionRootKind::SystemTaskRequestId => InboxRootKind::SignalSystemTaskRequestId,
        SignalExecutionRootKind::AliasMessage => InboxRootKind::SignalAliasMessage,
        SignalExecutionRootKind::AliasSeqTraceLabel => InboxRootKind::SignalAliasSeqTraceLabel,
    }
}

/// Proof that one inbox traversal classified every message holder slot.
///
/// Only [`Inbox::visit_roots_mut`] can mint this token. That visitor enumerates
/// resident payloads, live labels, and signal roots in both message lanes. It
/// verifies the complete root count before collection uses this proof.
#[doc(hidden)]
pub struct InboxFragmentRootAuthority<'inbox> {
    fragment_state_slot: Option<&'inbox mut Option<InboxFragmentStateBox>>,
    matched_fragments: Option<&'inbox mut Vec<InboxFragmentSpan>>,
    queued_fragment_words: Option<&'inbox mut u32>,
    queued_on_heap_fragment_words: Option<&'inbox mut u32>,
    queued_fragment_span_count: Option<&'inbox mut usize>,
    queued_fragment_spans: usize,
}

impl<'inbox> InboxFragmentRootAuthority<'inbox> {
    fn ensure_fragment_state(&mut self) -> Result<(), ()> {
        if self.matched_fragments.is_some() {
            return Ok(());
        }
        let slot = self
            .fragment_state_slot
            .take()
            .expect("an absent fragment owner retains its admission slot");
        if Inbox::ensure_fragment_state(slot).is_err() {
            self.fragment_state_slot = Some(slot);
            return Err(());
        }
        let state: &mut InboxFragmentState = slot
            .as_mut()
            .expect("successful fragment admission retains its owner");
        self.matched_fragments = Some(&mut state.matched_fragments);
        self.queued_fragment_words = Some(&mut state.queued_fragment_words);
        self.queued_on_heap_fragment_words = Some(&mut state.queued_on_heap_fragment_words);
        self.queued_fragment_span_count = Some(&mut state.queued_fragment_span_count);
        Ok(())
    }

    /// Retain the exhaustive inbox proof through collection.
    #[doc(hidden)]
    pub fn retain(&self) {}

    pub(crate) fn with_pending_fragment_spans(mut self, pending: usize) -> Self {
        // A withdrawn fold can return to its original Inbox seat without
        // allocation. Incoming copies must reserve beside that existing seat.
        self.queued_fragment_spans = self
            .queued_fragment_spans
            .checked_add(pending)
            .expect("pending fragment seats fit the complete process inventory");
        self
    }

    /// Reserve custody for one incoming Fragment before its publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "overflow and allocation refusal both leave the original census retryable"
    )]
    pub fn try_reserve_matched_fragment_slot(&mut self) -> Result<(), ()> {
        let additional = self.queued_fragment_spans.checked_add(1).ok_or(())?;
        self.ensure_fragment_state()?;
        self.matched_fragments
            .as_deref_mut()
            .expect("fragment admission retains its matched vector")
            .try_reserve(additional)
            .map_err(|_| ())?;
        self.queued_fragment_spans = additional;
        Ok(())
    }

    /// Reserve one new attached message source during literal release.
    ///
    /// A release can commit several message copies while this root census is
    /// retained. Advance the temporary frontier only after the corresponding
    /// vector capacity is secured, so a refusal leaves the original frontier
    /// usable on retry.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "overflow and allocation refusal both leave the release census retryable"
    )]
    pub fn try_reserve_literal_release_matched_fragment_slot(&mut self) -> Result<(), ()> {
        let additional = self.queued_fragment_spans.checked_add(1).ok_or(())?;
        self.ensure_fragment_state()?;
        self.matched_fragments
            .as_deref_mut()
            .expect("literal-release admission retains its matched vector")
            .try_reserve(additional)
            .map_err(|_| ())?;
        self.queued_fragment_spans = additional;
        Ok(())
    }

    /// Borrow one matched fragment in OTP scan order.
    #[doc(hidden)]
    pub fn matched_fragment_span(
        &self,
        ordinal: usize,
    ) -> Option<(&dreamvm_term::RegionSetLiteralAreaFragmentSpan, usize)> {
        let matched_fragments = self.matched_fragments.as_deref()?;
        let index = matched_fragments
            .len()
            .checked_sub(ordinal.checked_add(1)?)?;
        let fragment = matched_fragments.get(index)?;
        Some((&fragment.source, fragment.semantic_words))
    }

    /// Transfer queued-fragment accounting to the selected collection.
    ///
    /// The references are moved out of the Inbox authority so they can be
    /// retained beside the collector's carrier loans without borrowing the
    /// census that owns the remaining matched-fragment proof.
    #[doc(hidden)]
    pub fn take_literal_message_fragment_accounting(
        &mut self,
    ) -> dreamvm_gc::ProcessRegionLiteralMessageFragmentAccounting<'inbox> {
        dreamvm_gc::ProcessRegionLiteralMessageFragmentAccounting {
            queued_words: self
                .queued_fragment_words
                .take()
                .expect("literal message accounting was preadmitted before the root walk"),
            queued_on_heap_words: self
                .queued_on_heap_fragment_words
                .take()
                .expect("literal message accounting was preadmitted before the root walk"),
            queued_span_count: self
                .queued_fragment_span_count
                .take()
                .expect("literal message accounting was preadmitted before the root walk"),
        }
    }

    /// Number of attached fragments retained by matched messages.
    #[doc(hidden)]
    pub fn matched_fragment_count(&self) -> usize {
        self.matched_fragments
            .as_ref()
            .map_or(0, |fragments| fragments.len())
    }
}

// ---------------------------------------------------------------------------
// ArrivalIngress and the default staging producer (ADR 0022, ADR 0043)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Selective receive markers (OTP parity optimization)
// ---------------------------------------------------------------------------

/// Maximum number of concurrent receive markers tracked per process (matches OTP).
pub const RECV_MARKER_BLOCK_SIZE: usize = 4;

/// State of one slot in the process receive marker table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecvMarkerState {
    /// Slot is available for a new reservation.
    #[default]
    Free,
    /// Marker is reserved with an opaque token, awaiting bind to a reference.
    Reserved {
        /// Opaque positive token identifying this reservation.
        token: i64,
    },
    /// Marker is bound to an internal reference identity ([u32; 3] words).
    Bound {
        /// Internal reference words bound to this marker slot.
        ref_words: [u32; 3],
    },
    /// An implicit reply receive whose ordered Arrival marker is not installed.
    RequiredPending {
        /// Original VM-minted reference shared with the reply and helper.
        ref_words: [u32; 3],
    },
    /// The same implicit receive, with exact Inbox watermarks installed.
    RequiredReady {
        /// The same protected binding at its installed FIFO position.
        ref_words: [u32; 3],
    },
}

/// One entry in the selective receive marker table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecvMarkerSlot {
    /// State of this marker slot.
    pub state: RecvMarkerState,
    /// Message queue watermark in `entries` when reserved.
    pub ordinary_watermark: usize,
    /// Priority message queue watermark when reserved.
    pub priority_watermark: usize,
    /// Whether this marker reference has occurred in the current priority
    /// message queue.
    pub in_priority_queue: bool,
    /// Monotonic sequence number for LRU eviction when all slots are occupied.
    pub alloc_order: u64,
}

/// Stack-only candidate state for OTP's priority-message receive-marker scan.
///
/// The term owner reports checked internal references while it traverses the
/// incoming message. The inbox commits the observed mask only after that term
/// import succeeds, immediately before publishing the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct InboxPriorityMessageMarkerScan {
    markers: [Option<([u32; 3], bool)>; RECV_MARKER_BLOCK_SIZE],
    clear_existing: bool,
    matched: u8,
}

impl InboxPriorityMessageMarkerScan {
    /// Visit active marker references without allocating a second marker list.
    #[doc(hidden)]
    pub fn visit_marker_references(&self, mut visit: impl FnMut([u32; 3])) {
        for (reference, _) in self.markers.into_iter().flatten() {
            visit(reference);
        }
    }

    /// Record one checked internal reference observed in the candidate term.
    #[doc(hidden)]
    pub fn observe_internal_reference(&mut self, reference: [u32; 3]) {
        for (index, marker) in self.markers.iter().enumerate() {
            if let Some((marker_reference, already_seen)) = marker
                && *marker_reference == reference
                && !*already_seen
            {
                self.matched |= 1 << index;
            }
        }
    }
}

/// Table of selective receive markers for one process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecvMarkerTable {
    /// Fixed-size block of marker slots.
    pub slots: [RecvMarkerSlot; RECV_MARKER_BLOCK_SIZE],
    /// Generator for unique reservation tokens.
    pub next_token: i64,
    /// Monotonic counter for allocation ordering.
    pub next_alloc_order: u64,
    /// Greatest live same-owner arrival ordinal. Conversion admission seeds
    /// this cache before retaining its acceptance frontier.
    same_owner_latest_live_ordinal: Option<u64>,
    /// Greatest live priority message ordinal, preserving its original
    /// signal epoch when an alias is converted.
    priority_latest_live_message_ordinal: Option<dreamvm_term::RegionSetLiteralMessageOrdinal>,
    /// Fixed ordinary Inbox prefix admitted for one selected request cleanup.
    /// This owner is independent of the bounded selective-receive marker slots.
    native_request_cleanup_end: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecvMarkerTableBox(Box<[RecvMarkerTable; 1]>);

impl RecvMarkerTableBox {
    fn try_new() -> Result<Self, ()> {
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ())?;
        if storage.capacity() != 1 {
            return Err(());
        }
        storage.push(RecvMarkerTable::default());
        Ok(Self(storage.into_boxed_slice().try_into().unwrap_or_else(
            |_| unreachable!("one marker table retains its admitted storage"),
        )))
    }
}

impl core::ops::Deref for RecvMarkerTableBox {
    type Target = RecvMarkerTable;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl core::ops::DerefMut for RecvMarkerTableBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

// ---------------------------------------------------------------------------
// Inbox
// ---------------------------------------------------------------------------

/// The per-process inbound queue: arrival-ordered messages and signals, plus
/// the separate EEP-76 priority-message lane.
///
/// The message-facing API (`push_message`, `try_receive`, `peek_current`,
/// `advance_save`, `consume_current`, `reset_save`, `peek_all`, `sweep`, ...)
/// present selective-receive semantics over the MESSAGE entries of the unified
/// deque; signal entries are skipped by the scan. The signal-facing API
/// (`push_signal`, `next_signal`, `pending_fatal_exit`, ...) drains the SIGNAL
/// entries in arrival order.
pub struct Inbox {
    seq_trace_generation: Option<crate::SeqTraceResetGeneration>,
    /// Safe owner identity and exclusive nonwrapping publication epoch.
    publication_identity: InboxPublicationIdentity,
    /// Messages and signals in true arrival order.
    entries: VecDeque<InboxEntry>,
    /// Pending copied roots remain invisible until their original FIFO front.
    same_owner_arrivals: Vec<SameOwnerInboxArrivalSlot>,
    /// Selected EEP-76 priority-message lane. It is scanned before `entries`
    /// and preserves FIFO within the priority class without positional deque
    /// insertion after the heap commit.
    priority_messages: VecDeque<InboxEntry>,
    /// Selective-receive save pointer: a physical index into `entries` at which
    /// the next message scan begins.
    ///
    /// BEAM selection is bounded by the visible inner end; a fetched middle
    /// control cannot be skipped to select a later message. Native consumers
    /// retain their separate whole-Inbox scan contract.
    ///
    /// Invariant: `save_ptr <= entries.len()`.
    save_ptr: usize,

    /// Selected scan cursor for the independent priority-message lane.
    priority_save_ptr: usize,
    /// Owner-fetched prefix of each normalized lane. A copied incoming root
    /// can already be resident without belonging to OTP's private queue.
    receive_private_end: usize,
    priority_receive_private_end: usize,
    /// Visible inner message queues, distinct from the fetched middle prefix.
    receive_inner_end: usize,
    priority_receive_inner_end: usize,
    /// Packed count of [`InboxEntry::Message`] entries and the exact number of
    /// in-place term slots [`Self::visit_roots_mut`] will expose from on-heap
    /// messages and their live sequence-trace labels.
    ///
    /// Packing both values into the former message-count word keeps the hot
    /// process layout unchanged. The collector uses the O(1) root half to
    /// reserve a large default on-heap mailbox in one allocation. Residency is
    /// counted from accepted resident message words and labels in either
    /// mailbox mode.
    message_counts: InboxMessageCounts,
    /// Already converted messages whose payload is still in an existing builder.
    /// This physical-root deficit is independent of logical message visibility.
    deferred_message_count: usize,
    /// Cached count of `InboxEntry::Signal` entries in `entries`. Mirrors the
    /// packed message count so `signal_len` and `signal_is_empty` stay O(1)
    /// instead of scanning the whole deque every scheduler slot. Every signal
    /// enqueue and dequeue updates it; a debug reconciliation against the O(n)
    /// scan (`scan_signal_len`) guards against a missed update.
    signal_count: usize,
    /// Signal scan floor: `entries[..signal_floor]` contains NO
    /// [`InboxEntry::Signal`] -- a monotone lower bound the signal scanners
    /// start from instead of index 0.
    ///
    /// WHY: in the OTP signal-queue model every incoming message is a SIGNAL
    /// until the owner converts it in place, so under sustained delivery the
    /// deque is a long converted-message prefix followed by fresh signals at
    /// the tail. Scanning from 0 per take made `take_next_queued_signal` the
    /// single hottest symbol of the cross-scheduler stress rig (14.1%,
    /// `mscheduler_stress.escript`, frame-pointer perf 2026-07-02). The floor
    /// marches past the prefix: each conversion advances it one slot, so the
    /// steady-state scan is O(1).
    ///
    /// Maintenance: signal pushes APPEND (tail), so they never invalidate the
    /// bound; message removals below the floor shift it down by one (the same
    /// adjustment `save_ptr` makes); the signal scanners reset it to the index
    /// they removed from; the in-place conversion advances it past the message
    /// it inserted. Scanners check the scalar bound; the mixed mutation law
    /// reconciles the complete prefix and signal count without hot-path scans.
    signal_floor: usize,
    /// Every entry before this bound is a Message, including when the selected
    /// control scanner skips deferred data. Read-only probes advance this cache;
    /// it is independent of structural publication snapshots and reservations.
    any_signal_floor: Cell<usize>,
    /// Nonrepeating receive-coordinate generation for removals and visibility.
    ///
    /// Independent mailbox-await cursors and bounded native detaches retain
    /// physical indices outside the inbox's save-pointer adjustment.
    /// Committed removals and in-place signal/message visibility changes
    /// invalidate those coordinates, including non-converting signals settled
    /// through `discard_signal_slot`.
    /// Reversible signal withdrawals leave this unchanged until settlement.
    removals: u64,
    /// Lazy custody for nonempty message fragments and their O(1) accounting.
    fragment_state: Option<InboxFragmentStateBox>,
    /// Selective receive marker table (OTP parity optimization), lazily boxed on first non-empty reservation.
    recv_markers: Option<RecvMarkerTableBox>,
}

impl Inbox {
    fn ensure_fragment_state(
        fragment_state: &mut Option<InboxFragmentStateBox>,
    ) -> Result<&mut InboxFragmentState, ()> {
        if fragment_state.is_none() {
            *fragment_state = Some(InboxFragmentStateBox::try_new()?);
        }
        Ok(fragment_state
            .as_mut()
            .expect("the fallibly admitted fragment owner remains installed"))
    }

    /// Preadmit fragment accounting for a collection that captures Inbox
    /// message carriers. Ordinary root walks do not materialize this owner.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the only refusal is fallible state admission, which callers retry unchanged"
    )]
    pub fn try_reserve_literal_message_fragment_state(&mut self) -> Result<(), ()> {
        let (queued, matched) = self.literal_area_fragment_span_counts();
        assert!(
            self.fragment_state.is_some() || (queued == 0 && matched == 0),
            "existing fragment spans retain their accounting owner"
        );
        Self::ensure_fragment_state(&mut self.fragment_state).map(|_| ())
    }

    /// Lend the exact published ordinary message retained by a receive trace.
    ///
    /// The epoch was minted by this inbox and never wraps. A deque removal or
    /// later insertion cannot redirect the bookmark to another message.
    #[doc(hidden)]
    pub fn with_selected_bookmarked_message<R>(
        &self,
        bookmark: SelectedInboxMessageBookmark,
        lend: impl FnOnce(ExecutionWord) -> R,
    ) -> Option<R> {
        let entries = if bookmark.priority {
            &self.priority_messages
        } else {
            &self.entries
        };
        entries
            .iter()
            .find_map(|entry| match entry {
                InboxEntry::Message {
                    term,
                    publication_epoch: Some(epoch),
                    ..
                } if *epoch == bookmark.epoch => Some(*term),
                _ => None,
            })
            .map(lend)
    }

    pub(crate) fn seq_trace_generation_stamp(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.seq_trace_generation
            .as_ref()
            .map(crate::SeqTraceResetGeneration::stamp)
    }

    pub(crate) fn bind_seq_trace_generation(&mut self, service: crate::SeqTraceResetGeneration) {
        assert!(
            self.seq_trace_generation
                .as_ref()
                .is_none_or(|existing| existing.same_service(&service)),
            "an inbox binds only its exact VM generation service"
        );
        self.seq_trace_generation = Some(service);
    }

    /// Fragment words of the messages taken since the last collection.
    #[doc(hidden)]
    #[must_use]
    pub fn received_fragment_words(&self) -> usize {
        self.fragment_state
            .as_ref()
            .map_or(0, |state| state.received_fragment_words as usize)
    }

    /// Total fragment words accounting for mbuf_size (OTP parity):
    /// received fragment words taken since last collection + queued on-heap fragment words.
    #[doc(hidden)]
    #[must_use]
    pub fn mbuf_words(&self) -> usize {
        self.fragment_state.as_ref().map_or(0, |state| {
            (state.received_fragment_words as usize)
                .saturating_add(state.queued_on_heap_fragment_words as usize)
        })
    }

    /// Fragment words for mbuf_size: received fragments plus queued fragments
    /// whose messages were published in on-heap mode. Queued off-heap fragments
    /// remain outside the process heap even if the current mode later changes.
    #[doc(hidden)]
    #[must_use]
    pub fn effective_mbuf_words(&self) -> usize {
        self.mbuf_words()
    }

    #[cfg(test)]
    pub(crate) fn set_received_fragment_words_for_test(&mut self, words: u32) {
        if words == 0 && self.fragment_state.is_none() {
            return;
        }
        Self::ensure_fragment_state(&mut self.fragment_state)
            .expect("test fragment accounting owner can be admitted")
            .received_fragment_words = words;
    }

    /// A collection absorbs received fragments and every queued fragment whose
    /// committed mode is on heap. When the latest request is on heap, queued
    /// off-heap fragments are incorporated as well. Uninstalled same-owner
    /// arrivals keep their captured mode because they have no committed heap
    /// allocation yet.
    #[doc(hidden)]
    pub fn collection_completed(&mut self, requested_off_heap: bool) {
        {
            let Self {
                same_owner_arrivals,
                priority_messages,
                entries,
                fragment_state,
                ..
            } = self;
            if let Some(state) = fragment_state.as_mut() {
                state.received_fragment_words = 0;
                state.matched_fragments.clear();
                state.queued_fragment_words = 0;
                state.queued_on_heap_fragment_words = 0;
            }
            for slot in same_owner_arrivals {
                if !slot.is_installed() || slot.payload.is_none() {
                    continue;
                }
                if slot.data_mode == InboxMessageDataMode::OffHeap && requested_off_heap {
                    if slot.fragment_words != 0 {
                        let state = fragment_state
                            .as_mut()
                            .expect("an attached message retains its fragment owner");
                        state.queued_fragment_words = state
                            .queued_fragment_words
                            .saturating_add(slot.fragment_words);
                    }
                } else {
                    slot.fragment_words = 0;
                    slot.fragment_span = None;
                    slot.data_mode = InboxMessageDataMode::OnHeap;
                }
            }
            for entry in priority_messages.iter_mut().chain(entries.iter_mut()) {
                if let InboxEntry::Message {
                    fragment_words,
                    fragment_span,
                    data_mode,
                    ..
                } = entry
                {
                    if *data_mode == InboxMessageDataMode::OffHeap && requested_off_heap {
                        if *fragment_words != 0 {
                            let state = fragment_state
                                .as_mut()
                                .expect("an attached message retains its fragment owner");
                            state.queued_fragment_words =
                                state.queued_fragment_words.saturating_add(*fragment_words);
                        }
                    } else {
                        *fragment_words = 0;
                        *fragment_span = None;
                        *data_mode = InboxMessageDataMode::OnHeap;
                    }
                }
            }
            let signal_fragment_words = priority_messages
                .iter()
                .chain(entries.iter())
                .filter_map(|entry| match entry {
                    InboxEntry::Signal(signal) => {
                        Self::queued_signal_fragment_state(signal).map(|(words, _)| words)
                    }
                    InboxEntry::Message { .. } => None,
                })
                .fold(0u32, u32::saturating_add);
            if signal_fragment_words != 0 {
                let state = fragment_state
                    .as_mut()
                    .expect("an attached signal message retains its fragment owner");
                state.queued_fragment_words = state
                    .queued_fragment_words
                    .saturating_add(signal_fragment_words);
            }
        }
        let queued_fragment_span_count = self.literal_area_fragment_span_counts().0;
        if let Some(state) = self.fragment_state.as_mut() {
            state.queued_fragment_span_count = queued_fragment_span_count;
        }
    }

    fn add_received_fragment_words(&mut self, words: u32) {
        if words == 0 {
            return;
        }
        let state = self
            .fragment_state
            .as_mut()
            .expect("a received Fragment retains its admitted owner");
        state.received_fragment_words = state.received_fragment_words.saturating_add(words);
    }

    fn retain_matched_fragment(
        &mut self,
        source: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
        semantic_words: usize,
    ) {
        if let Some(source) = source {
            let state = self
                .fragment_state
                .as_mut()
                .expect("a matched fragment retains its admitted owner");
            assert!(
                state.matched_fragments.len() < state.matched_fragments.capacity(),
                "each published message preadmits one matched-fragment slot"
            );
            state.matched_fragments.push(InboxFragmentSpan {
                source,
                semantic_words,
            });
        }
    }

    /// Construct an empty inbox.
    pub fn new() -> Self {
        Self {
            seq_trace_generation: None,

            publication_identity: InboxPublicationIdentity::new(),
            entries: VecDeque::new(),
            same_owner_arrivals: Vec::new(),

            priority_messages: VecDeque::new(),
            save_ptr: 0,

            priority_save_ptr: 0,
            receive_private_end: 0,
            priority_receive_private_end: 0,
            receive_inner_end: 0,
            priority_receive_inner_end: 0,
            message_counts: InboxMessageCounts::default(),
            deferred_message_count: 0,
            signal_count: 0,
            signal_floor: 0,
            any_signal_floor: Cell::new(0),
            removals: 0,
            fragment_state: None,
            recv_markers: None,
        }
    }

    fn add_queued_fragment_words(
        &mut self,
        words: u32,
        data_mode: InboxMessageDataMode,
        has_fragment_span: bool,
    ) {
        if !has_fragment_span {
            assert_eq!(words, 0, "fragment words retain their attached span");
            return;
        }
        self.add_queued_fragment_span(words);
        if data_mode == InboxMessageDataMode::OnHeap {
            let state = self
                .fragment_state
                .as_mut()
                .expect("an attached fragment retains its admitted owner");
            state.queued_on_heap_fragment_words =
                state.queued_on_heap_fragment_words.saturating_add(words);
        }
    }

    fn add_queued_fragment_span(&mut self, words: u32) {
        let state = self
            .fragment_state
            .as_mut()
            .expect("an attached fragment retains its admitted owner");
        state.queued_fragment_words = state.queued_fragment_words.saturating_add(words);
        state.queued_fragment_span_count = state
            .queued_fragment_span_count
            .checked_add(1)
            .expect("queued fragment count fits the Inbox length");
    }

    fn queued_signal_fragment_state(signal: &Signal) -> Option<(u32, InboxMessageDataMode)> {
        let message_data = match signal {
            Signal::AliasMsg { message_data, .. } => message_data,
            Signal::DeferredMessage {
                publication: Some(message),
                ..
            } => &message.message_data,
            _ => return None,
        };
        assert!(
            message_data.fragment_words == 0 || message_data.fragment_span.is_some(),
            "fragment words retain their exact Fragment source"
        );
        message_data
            .fragment_span
            .is_some()
            .then_some((message_data.fragment_words, message_data.data_mode))
    }

    fn add_queued_signal_fragment_words(&mut self, signal: &Signal) {
        if let Some((words, _)) = Self::queued_signal_fragment_state(signal) {
            // Alias and deferred-message carriers are still signals here.
            // OTP's mbuf accounting includes their Fragment words only after
            // they become actual queued messages.
            self.add_queued_fragment_span(words);
        }
    }

    fn remove_queued_signal_fragment_words(&mut self, signal: &Signal) {
        if let Some((words, _)) = Self::queued_signal_fragment_state(signal) {
            self.remove_queued_fragment_span(words);
        }
    }

    fn remove_queued_fragment_words(
        &mut self,
        words: u32,
        data_mode: InboxMessageDataMode,
        has_fragment_span: bool,
    ) {
        if has_fragment_span || words != 0 {
            self.remove_queued_fragment_span(words);
        }
        if words != 0 && data_mode == InboxMessageDataMode::OnHeap {
            let state = self
                .fragment_state
                .as_mut()
                .expect("an attached fragment retains its admitted owner");
            state.queued_on_heap_fragment_words =
                state.queued_on_heap_fragment_words.saturating_sub(words);
        }
    }

    fn remove_queued_fragment_span(&mut self, words: u32) {
        let state = self
            .fragment_state
            .as_mut()
            .expect("an attached fragment retains its admitted owner");
        state.queued_fragment_words = state.queued_fragment_words.saturating_sub(words);
        state.queued_fragment_span_count = state
            .queued_fragment_span_count
            .checked_sub(1)
            .expect("queued fragment count tracks attached Inbox rows");
    }

    #[cfg(test)]
    pub(crate) fn native_receive_snapshot_for_test(
        &self,
    ) -> impl Copy + std::fmt::Debug + Eq + use<> {
        self.publication_snapshot()
    }

    #[cfg(test)]
    pub(crate) fn push_test_message(&mut self, term: ExecutionWord) {
        if let Some(counts) = self.message_counts.checked_add(1, 1) {
            self.message_counts = counts;
        }
        self.entries.push_back(InboxEntry::Message {
            term,
            token: ResidentInboxMsgToken::Undefined,
            publication_epoch: None,
            source_signal_epoch: None,
            data_mode: InboxMessageDataMode::OnHeap,
            fragment_words: 0,
            fragment_span: None,
        });
        self.signal_floor = self.entries.len();
        self.receive_private_end = self.entries.len();
        self.receive_inner_end = self.entries.len();
    }

    #[cfg(test)]
    pub(crate) fn push_test_priority_message(&mut self, term: ExecutionWord) {
        if let Some(counts) = self.message_counts.checked_add(1, 1) {
            self.message_counts = counts;
        }
        let entry = InboxEntry::Message {
            term,
            token: ResidentInboxMsgToken::Undefined,
            publication_epoch: None,
            source_signal_epoch: None,
            data_mode: InboxMessageDataMode::OnHeap,
            fragment_words: 0,
            fragment_span: None,
        };
        self.priority_messages.push_back(entry);
        self.record_priority_message_order(None);
        self.priority_receive_private_end = self.priority_messages.len();
        self.priority_receive_inner_end = self.priority_messages.len();
    }
}

impl Inbox {
    // -- producer / ingest (cross-scheduler delivery, ADR 0022) -------------

    /// Preallocate and copy the rootless relationship suffix visible to exit.
    pub(crate) fn prepare_selected_exit_relationships(
        &self,
    ) -> Result<Vec<SelectedQueuedExitRelationship>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| {
                matches!(
                    signal,
                    Signal::Link { .. }
                        | Signal::Unlink { .. }
                        | Signal::UnlinkAck { .. }
                        | Signal::Monitor { .. }
                        | Signal::Demonitor { .. }
                )
            })
            .count();
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(count)?;
        prepared.extend(
            self.signal_iter()
                .filter_map(SelectedQueuedExitRelationship::from_signal),
        );
        Ok(prepared)
    }

    /// Preallocate and copy queued system-task metadata visible to exit.
    pub(crate) fn prepare_selected_exit_system_tasks(
        &self,
    ) -> Result<Vec<SelectedQueuedExitSystemTask>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .filter(|signal| matches!(signal, Signal::SystemTask { .. }))
            .count();
        let mut prepared = Vec::new();
        prepared.try_reserve_exact(count)?;
        prepared.extend(
            self.signal_iter()
                .filter_map(SelectedQueuedExitSystemTask::from_signal),
        );
        Ok(prepared)
    }

    /// Preserve the mixed queued request order across typed exit carriers.
    pub(crate) fn prepare_selected_exit_reply_order(
        &self,
    ) -> Result<Vec<SelectedQueuedExitReplyOrder>, std::collections::TryReserveError> {
        let count = self
            .signal_iter()
            .try_fold(0usize, |count, signal| {
                count.checked_add(match signal {
                    Signal::SystemTask { .. } => 1,
                    _ => liveness_reply_slots(signal),
                })
            })
            .unwrap_or(usize::MAX);
        let mut order = Vec::new();
        order.try_reserve_exact(count)?;
        order.extend(self.signal_iter().flat_map(|signal| {
            let scalar = Some(SelectedQueuedExitReplyOrder::ProcessLiveness);
            match signal {
                Signal::SystemTask { .. } => [Some(SelectedQueuedExitReplyOrder::SystemTask), None],
                Signal::GroupLeaderRequest { .. }
                | Signal::ProcessBooleanQuery { .. }
                | Signal::ProcessFlagRequest { .. }
                | Signal::ResetSeqTrace { .. }
                | Signal::NativeInfoRequest { .. }
                | Signal::InternalSystemTask { .. } => [scalar, None],
                Signal::ProcessSuspensionRequest { tag_reply, .. } => [
                    scalar,
                    tag_reply
                        .as_ref()
                        .map(|_| SelectedQueuedExitReplyOrder::ProcessLiveness),
                ],
                _ => [None, None],
            }
            .into_iter()
            .flatten()
        }));
        Ok(order)
    }

    /// Count queued ordered-liveness requests before owner exit mutates state.
    pub(crate) fn prepare_selected_exit_process_liveness_count(&self) -> usize {
        self.signal_iter().map(liveness_reply_slots).sum()
    }

    pub(crate) fn prepare_selected_exit_trace_change_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| matches!(signal, Signal::SelectedTraceChange { .. }))
            .count()
    }

    /// Remove every queued signal `select` accepts, in arrival order, handing
    /// each to `sink`. Keeps the signal count, receive cursor, and signal floor
    /// consistent with the removals.
    fn remove_signals_where(
        &mut self,
        mut select: impl FnMut(&Signal) -> bool,
        mut sink: impl FnMut(Signal),
    ) {
        let mut index = 0;
        while index < self.entries.len() {
            if !matches!(&self.entries[index], InboxEntry::Signal(signal) if select(signal)) {
                index += 1;
                continue;
            }
            let InboxEntry::Signal(signal) =
                self.entries.remove(index).expect("index remains valid")
            else {
                unreachable!("the selected entry is a signal");
            };
            self.adjust_any_signal_floor_for_removal(index);
            self.remove_queued_signal_fragment_words(&signal);
            sink(*signal);
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
            self.adjust_receive_for_ordinary_removal(index);
        }
        self.signal_floor = self
            .entries
            .iter()
            .position(|entry| matches!(entry, InboxEntry::Signal(_)))
            .unwrap_or(self.entries.len());
    }

    pub(crate) fn commit_selected_exit_trace_changes(
        &mut self,
        expected: usize,
        retired: &mut Vec<crate::SelectedTraceChangeRequest>,
    ) {
        let initial = retired.len();
        assert!(
            retired.capacity().saturating_sub(initial) >= expected,
            "trace-change retirement capacity is prepared before exit"
        );
        self.remove_signals_where(
            |signal| matches!(signal, Signal::SelectedTraceChange { .. }),
            |signal| {
                let Signal::SelectedTraceChange { request } = signal else {
                    unreachable!("trace-change preflight selected its exact request");
                };
                retired.push(request);
            },
        );
        assert_eq!(
            retired.len() - initial,
            expected,
            "trace-change exit census remains exact"
        );
    }

    /// Count queued ordered introspection requests before owner exit mutates
    /// state. Each request already retains one default-`undefined` caller reply.
    pub(crate) fn prepare_selected_exit_introspect_count(&self) -> usize {
        self.signal_iter()
            .filter(|signal| matches!(signal, Signal::IntrospectRequest { .. }))
            .count()
    }

    /// Remove the exact preflighted relationship suffix without allocating.
    pub(crate) fn commit_selected_exit_relationships(
        &mut self,
        expected: &[SelectedQueuedExitRelationship],
    ) {
        let mut observed = 0usize;
        self.remove_signals_where(
            |signal| SelectedQueuedExitRelationship::from_signal(signal).is_some(),
            |signal| {
                let relationship = SelectedQueuedExitRelationship::from_signal(&signal)
                    .expect("relationship preflight selected one signal");
                assert_eq!(
                    expected.get(observed),
                    Some(&relationship),
                    "selected exit commits the exact preflighted relationship order"
                );
                observed += 1;
            },
        );
        assert_eq!(
            observed,
            expected.len(),
            "selected exit removes every preflighted relationship exactly once"
        );
    }

    /// Remove the exact preflighted queued system tasks without allocating.
    pub(crate) fn commit_selected_exit_system_tasks(
        &mut self,
        expected: &[SelectedQueuedExitSystemTask],
    ) {
        let mut observed = 0usize;
        self.remove_signals_where(
            |signal| SelectedQueuedExitSystemTask::from_signal(signal).is_some(),
            |signal| {
                let task = SelectedQueuedExitSystemTask::from_signal(&signal)
                    .expect("system-task preflight selected one signal");
                assert_eq!(
                    expected.get(observed),
                    Some(&task),
                    "selected exit commits the exact queued system-task order"
                );
                observed += 1;
            },
        );
        assert_eq!(
            observed,
            expected.len(),
            "selected exit removes every queued system task exactly once"
        );
    }

    /// Remove the exact preflighted liveness requests into prepared replies.
    pub(crate) fn commit_selected_exit_process_liveness(
        &mut self,
        expected: usize,
        replies: &mut Vec<crate::PreparedResidentSignalDelivery>,
    ) {
        let initial = replies.len();
        assert!(
            replies.capacity().saturating_sub(initial) >= expected,
            "selected exit preallocates the exact liveness reply capacity"
        );
        self.remove_signals_where(
            |signal| liveness_reply_slots(signal) != 0,
            |signal| {
                let reply = match signal {
                    Signal::ProcessSuspensionRequest {
                        reply, tag_reply, ..
                    } => {
                        if let Some(tag) = tag_reply {
                            replies.push(tag);
                        }
                        reply
                    }
                    Signal::GroupLeaderRequest { reply, .. }
                    | Signal::ProcessBooleanQuery { reply, .. }
                    | Signal::ProcessFlagRequest { reply, .. }
                    | Signal::ResetSeqTrace { reply }
                    | Signal::NativeInfoRequest { reply }
                    | Signal::InternalSystemTask { reply, .. } => reply,
                    _ => unreachable!("liveness_reply_slots selected only reply-carrying requests"),
                };
                replies.push(reply);
            },
        );
        assert_eq!(
            replies.len() - initial,
            expected,
            "selected exit removes every preflighted liveness request exactly once"
        );
    }

    /// Remove the exact preflighted introspection requests into their
    /// default-`undefined` stable caller replies.
    pub(crate) fn commit_selected_exit_introspect(
        &mut self,
        expected: usize,
        retired: &mut Vec<RetiredSelectedIntrospectRequest>,
    ) {
        let initial = retired.len();
        assert!(
            retired.capacity().saturating_sub(initial) >= expected,
            "selected exit preallocates the exact introspection retirement capacity"
        );
        self.remove_signals_where(
            |signal| matches!(signal, Signal::IntrospectRequest { .. }),
            |signal| {
                let Signal::IntrospectRequest {
                    items,
                    reply,
                    observe_self_as_running: _,
                } = signal
                else {
                    unreachable!("introspection preflight selected its exact request")
                };
                retired.push(RetiredSelectedIntrospectRequest::new(reply, items));
            },
        );
        assert_eq!(
            retired.len() - initial,
            expected,
            "selected exit removes every preflighted introspection request exactly once"
        );
    }

    // -- internal helpers ---------------------------------------------------

    /// Fetch the already normalized owner prefix into the private queue.
    /// The required resident prefix owner excludes later Arrival fronts while
    /// its captured intake is being installed. This moves no roots or cursor.
    #[doc(hidden)]
    pub fn fetch_normalized_receive_prefix(&mut self) {
        let bypass = self.begin_normalized_receive_fetch();
        self.finish_normalized_receive_fetch(bypass);
    }

    /// Normalize the installed part of one captured cohort without exposing it.
    /// The existing resident owner retains whether the prior middle was empty.
    #[doc(hidden)]
    pub fn begin_normalized_receive_fetch(&mut self) -> bool {
        let bypass = !self.has_middle_receive_entries();
        self.receive_private_end = self.entries.len();
        self.priority_receive_private_end = self.priority_messages.len();
        bypass
    }

    /// Complete the whole cohort before choosing OTP's message-only bypass.
    #[doc(hidden)]
    pub fn finish_normalized_receive_fetch(&mut self, bypass: bool) {
        let control = self.entries.iter().take(self.receive_private_end).skip(self.receive_inner_end)
            .any(|entry| matches!(entry, InboxEntry::Signal(signal) if Self::is_receive_control(signal)));
        if bypass && !control {
            self.receive_inner_end = self.receive_private_end;
            self.priority_receive_inner_end = self.priority_receive_private_end;
        }
    }

    fn is_receive_control(signal: &Signal) -> bool {
        !matches!(
            signal,
            Signal::DeferredMessage { .. }
                | Signal::ImplicitReceiveMarker { .. }
                | Signal::LiteralReleaseContinuation
                | Signal::MessageQueueDataConversionContinuation
        )
    }

    /// Whether fetched middle work exists even when it contains only messages.
    #[doc(hidden)]
    pub fn has_middle_receive_entries(&self) -> bool {
        self.receive_inner_end < self.receive_private_end
            || self.priority_receive_inner_end < self.priority_receive_private_end
    }

    /// Handler return moves exactly the ordinary message prelude before its
    /// next unhandled control into inner. It never admits the later outer tail.
    #[doc(hidden)]
    pub fn promote_handled_receive_prefix(&mut self) {
        let next = self.entries.iter().enumerate().take(self.receive_private_end).skip(self.receive_inner_end)
            .find(|(_, entry)| matches!(entry, InboxEntry::Signal(signal) if Self::is_receive_control(signal)))
            .map_or(self.receive_private_end, |(index, _)| index);
        self.receive_inner_end = next;
        if next == self.receive_private_end {
            self.priority_receive_inner_end = self.priority_receive_private_end;
        }
    }

    /// Logical self inspection traverses only inner, independently of save.
    #[doc(hidden)]
    pub fn inner_message_count(&self) -> usize {
        self.priority_messages
            .iter()
            .take(self.priority_receive_inner_end)
            .chain(self.entries.iter().take(self.receive_inner_end))
            .filter(|entry| matches!(entry, InboxEntry::Message { .. }))
            .count()
    }

    /// Pin an inner message payload without changing the complete GC inventory.
    #[doc(hidden)]
    pub fn visit_inner_message_words(&self, mut visit: impl FnMut(ExecutionWord)) {
        for entry in self
            .priority_messages
            .iter()
            .take(self.priority_receive_inner_end)
            .chain(self.entries.iter().take(self.receive_inner_end))
        {
            if let InboxEntry::Message { term, .. } = entry {
                visit(*term);
            }
        }
    }

    /// Only logically inner deferred data can be materialized for a self view.
    #[doc(hidden)]
    pub fn has_inner_deferred_message(&self) -> bool {
        self.entries.iter().take(self.receive_inner_end)
            .any(|entry| matches!(entry, InboxEntry::Signal(signal) if matches!(signal.as_ref(), Signal::DeferredMessage { .. })))
    }

    /// Capture the append positions for one guarded Arrival front. This
    /// transient coordinate is consumed before the same owner releases its loan.
    #[doc(hidden)]
    pub fn receive_append_positions(&self) -> (usize, usize) {
        (self.entries.len(), self.priority_messages.len())
    }

    /// Fetch only the seat published by that captured Arrival front. A direct
    /// outer suffix can already occupy the tail, so insert this older front at
    /// the private end instead of fetching that suffix with a length snapshot.
    #[doc(hidden)]
    pub fn fetch_published_receive_front(&mut self, before: (usize, usize)) {
        let ordinary = self
            .entries
            .len()
            .checked_sub(before.0)
            .expect("front publication preserves prior ordinary seats");
        let priority = self
            .priority_messages
            .len()
            .checked_sub(before.1)
            .expect("front publication preserves prior priority seats");
        assert!(
            ordinary + priority <= 1,
            "one guarded Arrival front publishes at most one Inbox seat"
        );
        if ordinary == 1 {
            let index = self.receive_private_end;
            assert!(index <= before.0);
            let entry = self
                .entries
                .pop_back()
                .expect("the original front appended one seat");
            let marker: Option<[u32; 3]> = match &entry {
                InboxEntry::Signal(signal) => match signal.as_ref() {
                    Signal::ImplicitReceiveMarker { reference } => Some(
                        reference
                            .ids()
                            .try_into()
                            .expect("the marker retains its canonical reference"),
                    ),
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            };
            let signal = matches!(entry, InboxEntry::Signal(_));
            self.adjust_any_signal_floor_for_removal(self.entries.len());
            self.entries.insert(index, entry);
            if signal {
                self.any_signal_floor
                    .set(self.any_signal_floor.get().min(index));
            }
            self.adjust_native_request_cleanup_for_insertion(index);
            if index < self.save_ptr {
                self.save_ptr += 1;
            }
            if index < self.signal_floor {
                self.signal_floor += 1;
            }
            if signal {
                self.signal_floor = self.signal_floor.min(index);
            }
            if let Some(table) = self.recv_markers.as_mut() {
                for slot in &mut table.slots {
                    if !matches!(slot.state, RecvMarkerState::Free)
                        && index < slot.ordinary_watermark
                    {
                        slot.ordinary_watermark += 1;
                    }
                }
            }
            self.receive_private_end += 1;
            if let Some(reference) = marker
                && let Some(slot) = self.recv_markers.as_mut().and_then(|table| {
                    table.slots.iter_mut().find(|slot| {
                        matches!(slot.state, RecvMarkerState::RequiredReady { ref_words } if ref_words == reference)
                    })
                })
            {
                slot.ordinary_watermark = index + 1;
                slot.priority_watermark = self.priority_receive_private_end;
            }
        } else if priority == 1 {
            let index = self.priority_receive_private_end;
            assert!(index <= before.1);
            let entry = self
                .priority_messages
                .pop_back()
                .expect("the original front appended one seat");
            self.priority_messages.insert(index, entry);
            if index < self.priority_save_ptr {
                self.priority_save_ptr += 1;
            }
            self.adjust_markers_for_priority_insertion(index);
            self.priority_receive_private_end += 1;
        }
        self.debug_assert_signal_floor();
    }

    /// The ordinary BEAM cursor cannot pass an unprocessed private signal.
    /// Native scanners retain their independent whole-Inbox selection law.
    fn first_private_receive_message(&self) -> Option<usize> {
        let index = self.save_ptr;
        (index < self.receive_inner_end
            && matches!(self.entries.get(index), Some(InboxEntry::Message { .. })))
        .then_some(index)
    }

    /// Whether the existing BEAM save cursor has a private message to inspect.
    /// Native mailbox scans retain their independent whole-inbox contract.
    #[doc(hidden)]
    pub fn has_private_receive_candidate(&self) -> bool {
        self.priority_save_ptr < self.priority_receive_inner_end
            || self.first_private_receive_message().is_some()
    }

    /// Whether the fetched ordinary prefix still contains a signal to fold.
    #[doc(hidden)]
    pub fn has_private_receive_signal(&self) -> bool {
        self.signal_count != 0
            && self
                .entries
                .iter()
                .take(self.receive_private_end)
                .skip(self.signal_floor)
                .any(|entry| matches!(entry, InboxEntry::Signal(_)))
    }

    /// Whether the next owner-service signal belongs to the fetched prefix.
    #[doc(hidden)]
    pub fn next_signal_is_private(&self, encode_fenced: bool) -> bool {
        self.entries.iter().enumerate().skip(self.signal_floor)
            .find(|(_, entry)| matches!(entry, InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced)))
            .is_some_and(|(index, _)| index < self.receive_private_end)
    }

    /// Self inspection may settle inner data bookkeeping, never a middle
    /// control merely to reach a later deferred payload.
    #[doc(hidden)]
    pub fn next_signal_is_inner_data(&self, encode_fenced: bool) -> bool {
        self.entries.iter().enumerate().skip(self.signal_floor)
            .find(|(_, entry)| matches!(entry, InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced)))
            .is_some_and(|(index, entry)| index < self.receive_inner_end
                && matches!(entry, InboxEntry::Signal(signal) if !Self::is_receive_control(signal)))
    }

    /// Unfinished construction inside the fetched prefix, independently of
    /// later outer placeholders held by the same Process builder map.
    #[doc(hidden)]
    pub fn has_private_deferred_message(&self) -> bool {
        self.signal_count != 0 && self.entries.iter().take(self.receive_private_end)
            .any(|entry| matches!(entry, InboxEntry::Signal(signal) if matches!(signal.as_ref(), Signal::DeferredMessage { .. })))
    }

    /// Actual control service fetches its incoming prefix for free. Data
    /// construction and an implicit receive marker alone do not select it.
    #[doc(hidden)]
    pub fn next_signal_fetches_outer_prefix(&self, encode_fenced: bool) -> bool {
        self.first_signal_from_floor(encode_fenced)
            .is_some_and(|signal| {
                !matches!(
                    signal,
                    Signal::ImplicitReceiveMarker { .. }
                        | Signal::DeferredMessage { .. }
                        | Signal::ResidentSignalFold { .. }
                        | Signal::LiteralReleaseContinuation
                        | Signal::MessageQueueDataConversionContinuation
                )
            })
    }

    /// Scan ordinary messages without crossing an unfinished arrival placeholder.
    #[inline]
    fn first_message_index_from(&self, start: usize) -> Option<usize> {
        for index in start..self.entries.len() {
            match &self.entries[index] {
                InboxEntry::Message { .. } => return Some(index),
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::DeferredMessage { .. }) =>
                {
                    return None;
                }
                InboxEntry::Signal(_) => {}
            }
        }
        None
    }

    /// Preserve the unresolved coordinate when a receive exhausts its visible prefix.
    fn ordinary_receive_scan_end(&self, start: usize) -> usize {
        (start..self.entries.len()).find(|&index| matches!(
            &self.entries[index],
            InboxEntry::Signal(signal) if matches!(signal.as_ref(), Signal::DeferredMessage { .. })
        )).unwrap_or(self.entries.len())
    }

    #[inline]
    fn remove_message_counts(&mut self, count: usize, gc_roots: usize) {
        self.message_counts.remove(count, gc_roots);
    }

    // -- message side -------------------------------------------------------

    /// Reset queued sequential-trace tokens while retaining message and
    /// monitor-down ownership. Removed live labels leave the root inventory.
    pub fn clear_message_tokens(&mut self) {
        let mut removed_roots = 0;
        for entry in self
            .entries
            .iter_mut()
            .chain(self.priority_messages.iter_mut())
        {
            match entry {
                InboxEntry::Message { token, .. } => {
                    removed_roots += token.reset_seq_trace();
                }
                InboxEntry::Signal(signal) => match signal.as_mut() {
                    Signal::AliasMsg { token, .. } => {
                        token.reset_seq_trace();
                    }
                    Signal::Exit { trace_token, .. } => {
                        *trace_token = None;
                    }
                    Signal::DeferredMessage {
                        publication: Some(message),
                        ..
                    } => {
                        message.token.reset_seq_trace();
                    }
                    _ => {}
                },
            }
        }
        self.remove_message_counts(0, removed_roots);
    }

    /// Retire only tokens invalidated by the exact VM generation service.
    pub(crate) fn clear_stale_seq_trace_tokens(&mut self) {
        let mut removed_roots = 0;
        for entry in self
            .entries
            .iter_mut()
            .chain(self.priority_messages.iter_mut())
        {
            match entry {
                InboxEntry::Message { token, .. } => removed_roots += token.reset_stale_seq_trace(),
                InboxEntry::Signal(signal) => Self::clear_stale_signal_token(signal),
            }
        }
        self.remove_message_counts(0, removed_roots);
    }

    fn clear_stale_signal_token(signal: &mut Signal) {
        match signal {
            Signal::AliasMsg { token, .. } => {
                token.reset_stale_seq_trace();
            }
            Signal::DeferredMessage {
                publication: Some(message),
                ..
            } => {
                message.token.reset_stale_seq_trace();
            }
            Signal::Exit { trace_token, .. }
                if trace_token
                    .as_ref()
                    .is_some_and(|token| !token.is_current()) =>
            {
                *trace_token = None;
            }
            _ => {}
        }
    }

    /// Number of queued messages (excludes signals).
    pub fn message_len(&self) -> usize {
        self.message_counts.message_len()
    }

    /// Exact resident payload and live-label counts without exposing entries.
    pub(crate) fn resident_root_counts(&self) -> (usize, usize) {
        let pending = self
            .same_owner_arrivals
            .iter()
            .filter(|slot| slot.payload.is_some())
            .count();
        let payloads = self
            .message_counts
            .message_len()
            .checked_sub(self.deferred_message_count)
            .expect("every deferred payload retains one logical message")
            .checked_add(pending)
            .expect("resident inbox pending payload count overflowed");
        let roots = self
            .message_counts
            .gc_root_count()
            .checked_add(pending)
            .expect("resident inbox pending root count overflowed");
        let labels = roots
            .checked_sub(payloads)
            .expect("resident inbox roots include every message payload");
        (payloads, labels)
    }

    /// Count the payload roots whose committed mailbox mode keeps them on heap.
    #[doc(hidden)]
    pub fn resident_on_heap_payload_root_count(&self) -> usize {
        let same_owner = self
            .same_owner_arrivals
            .iter()
            .filter(|slot| slot.payload.is_some() && slot.data_mode == InboxMessageDataMode::OnHeap)
            .count();
        let queued = self
            .priority_messages
            .iter()
            .chain(self.entries.iter())
            .filter(|entry| {
                matches!(
                    entry,
                    InboxEntry::Message {
                        data_mode: InboxMessageDataMode::OnHeap,
                        ..
                    }
                )
            })
            .count();
        queued
            .checked_add(same_owner)
            .expect("on-heap inbox payload count overflowed")
    }

    /// Capture the last accepted publication in each message lane.
    ///
    /// The release signal keeps this fixed snapshot while it waits in the
    /// Inbox, so messages published later cannot join its unread prefix. The
    /// sequence is the original Inbox publication epoch. Comparing sequences
    /// includes every deferred part materialized from the same accepted
    /// publication without manufacturing a one-past epoch at exhaustion.
    #[doc(hidden)]
    pub fn literal_release_message_frontier(
        &self,
    ) -> [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3] {
        use dreamvm_term::{RegionSetLiteralMessageLane as Lane, RegionSetLiteralMessageOrdinal};

        let mut latest: [Option<RegionSetLiteralMessageOrdinal>; 3] = [None; 3];
        self.visit_message_root_cohorts(|lane, ordinal, _, _, _| {
            let lane = match lane {
                Lane::SameOwner => 0,
                Lane::Priority => 1,
                Lane::Ordinary => 2,
            };
            if latest[lane].is_none_or(|prior| {
                ordinal.sequence() > prior.sequence()
                    || (ordinal.sequence() == prior.sequence() && ordinal.part() > prior.part())
            }) {
                latest[lane] = Some(ordinal);
            }
        });
        // Same-owner slots receive their ordinal before their payload reaches
        // this visitor, so include an in-flight completion in this prefix.
        let same_owner_latest = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.same_owner_latest_live_ordinal)
            .or_else(|| {
                self.same_owner_arrivals
                    .iter()
                    .filter(|arrival| arrival.payload.is_some())
                    .map(SameOwnerInboxArrivalSlot::ordinal)
                    .max()
            });
        if let Some(sequence) = same_owner_latest {
            latest[0] = Some(RegionSetLiteralMessageOrdinal::new(sequence, 0));
        }

        // A publication-converted deferred signal already owns a message in
        // its original lane and epoch while its resident builder is pending.
        // Include that epoch now so later materialization cannot fall outside
        // the original release prefix.
        for entry in &self.entries {
            let InboxEntry::Signal(signal) = entry else {
                continue;
            };
            let pending_message = match signal.as_ref() {
                Signal::DeferredMessage {
                    publication: Some(message),
                    ..
                } => Some((
                    if message.priority { 1 } else { 2 },
                    RegionSetLiteralMessageOrdinal::new(message.epoch.get(), u32::MAX),
                )),
                _ => None,
            };
            let Some((lane, ordinal)) = pending_message else {
                continue;
            };
            if latest[lane].is_none_or(|prior| {
                ordinal.sequence() > prior.sequence()
                    || (ordinal.sequence() == prior.sequence() && ordinal.part() > prior.part())
            }) {
                latest[lane] = Some(ordinal);
            }
        }
        latest
    }

    /// Capture message-lane and original alias-signal cutoffs when a queue
    /// conversion marker is accepted. A priority alias folds before a later
    /// marker even though its converted message receives a new lane epoch.
    #[doc(hidden)]
    pub fn message_queue_data_conversion_acceptance_frontier(
        &self,
    ) -> [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3] {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let table = self
            .recv_markers
            .as_ref()
            .expect("conversion acceptance follows receive-cache preadmission");
        let mut priority = table.priority_latest_live_message_ordinal;
        for entry in &self.entries {
            let ordinal = match entry {
                InboxEntry::Signal(signal) => match signal.as_ref() {
                    Signal::AliasMsg {
                        priority: true,
                        publication_epoch: Some(epoch),
                        ..
                    } => Some(RegionSetLiteralMessageOrdinal::new(epoch.get(), 0)),
                    Signal::DeferredMessage {
                        publication: Some(message),
                        ..
                    } if message.priority => Some(RegionSetLiteralMessageOrdinal::new(
                        message.epoch.get(),
                        u32::MAX,
                    )),
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            };
            if let Some(ordinal) = ordinal {
                priority = Some(priority.map_or(ordinal, |prior| prior.max(ordinal)));
            }
        }
        [
            table
                .same_owner_latest_live_ordinal
                .map(|ordinal| RegionSetLiteralMessageOrdinal::new(ordinal, 0)),
            priority,
            // Ordinary messages remain in the marker's physical Inbox suffix.
            None,
        ]
    }

    /// Whether the original literal-release signal has a live OTP message
    /// queue successor for this handler slice.
    ///
    /// Ordinary messages following the retained slot are counted directly.
    /// Priority and same-owner lanes use the source frontier captured when the
    /// release signal was accepted, so later arrivals remain successors even
    /// though their storage is separate from `entries`.
    fn literal_release_continuation_index(&self) -> Option<usize> {
        self.entries.iter().position(|entry| {
            matches!(entry, InboxEntry::Signal(signal)
                if matches!(signal.as_ref(), Signal::LiteralReleaseContinuation))
        })
    }

    fn message_queue_data_conversion_continuation_index(&self) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .skip(self.signal_floor)
            .find_map(|(index, entry)| {
                matches!(entry, InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::MessageQueueDataConversionContinuation))
                .then_some(index)
            })
    }

    fn refresh_priority_latest_live_message_ordinal(&mut self) {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let mut previous_sequence = None;
        let mut next_part = 0u32;
        let mut latest = None;
        for entry in &self.priority_messages {
            let InboxEntry::Message {
                publication_epoch,
                source_signal_epoch,
                ..
            } = entry
            else {
                unreachable!("the priority lane contains only mailbox messages")
            };
            let lane_ordinal = if let Some(epoch) = publication_epoch {
                previous_sequence = Some(epoch.get());
                next_part = 1;
                RegionSetLiteralMessageOrdinal::new(epoch.get(), 0)
            } else {
                let sequence = previous_sequence.unwrap_or(0);
                let part = next_part;
                next_part = next_part.saturating_add(1);
                RegionSetLiteralMessageOrdinal::new(sequence, part)
            };
            let ordinal = (*source_signal_epoch).map_or(lane_ordinal, |epoch| {
                RegionSetLiteralMessageOrdinal::new(epoch.get(), 0)
            });
            latest = Some(
                latest.map_or(ordinal, |prior: RegionSetLiteralMessageOrdinal| {
                    prior.max(ordinal)
                }),
            );
        }
        if let Some(table) = self.recv_markers.as_mut() {
            table.priority_latest_live_message_ordinal = latest;
        }
    }

    fn record_priority_message_order(&mut self, epoch: Option<NonZeroU64>) {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        if self.recv_markers.is_none() {
            return;
        }
        let Some(epoch) = epoch else {
            // Epoch-less rows are only produced by a split deferred message or
            // test fixtures. Recompute their exact part ordinal at publication.
            self.refresh_priority_latest_live_message_ordinal();
            return;
        };
        let ordinal = RegionSetLiteralMessageOrdinal::new(epoch.get(), 0);
        if self
            .recv_markers
            .as_ref()
            .is_some_and(|table| table.priority_latest_live_message_ordinal.is_none())
            && self.priority_messages.len() > 1
        {
            // An ordinary marker owner can be admitted without scanning the
            // existing mailbox. If its first priority update carries an
            // older alias source epoch, seed from the committed lane once.
            self.refresh_priority_latest_live_message_ordinal();
            return;
        }
        let table = self
            .recv_markers
            .as_mut()
            .expect("the priority frontier cache has an admitted marker owner");
        table.priority_latest_live_message_ordinal = Some(
            table
                .priority_latest_live_message_ordinal
                .map_or(ordinal, |prior| prior.max(ordinal)),
        );
    }

    fn priority_message_epoch(entry: &InboxEntry) -> Option<NonZeroU64> {
        let InboxEntry::Message {
            publication_epoch,
            source_signal_epoch,
            ..
        } = entry
        else {
            unreachable!("the priority lane contains only mailbox messages")
        };
        (*source_signal_epoch).or(*publication_epoch)
    }

    fn retire_priority_message_order(&mut self, entry: &InboxEntry) {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let Some(table) = self.recv_markers.as_ref() else {
            return;
        };

        let InboxEntry::Message {
            publication_epoch,
            source_signal_epoch,
            ..
        } = entry
        else {
            unreachable!("the priority lane contains only mailbox messages")
        };
        let Some(epoch) = (*source_signal_epoch).or(*publication_epoch) else {
            self.refresh_priority_latest_live_message_ordinal();
            return;
        };
        if table.priority_latest_live_message_ordinal
            == Some(RegionSetLiteralMessageOrdinal::new(epoch.get(), 0))
        {
            self.refresh_priority_latest_live_message_ordinal();
        }
    }

    fn refresh_same_owner_latest_live_ordinal(&mut self) {
        let latest = self
            .same_owner_arrivals
            .iter()
            .filter(|arrival| arrival.payload.is_some())
            .map(SameOwnerInboxArrivalSlot::ordinal)
            .max();
        if let Some(table) = self.recv_markers.as_mut() {
            table.same_owner_latest_live_ordinal = latest;
        }
    }

    #[doc(hidden)]
    pub(crate) fn literal_release_has_following_otp_entry(
        &self,
        frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    ) -> bool {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let Some(anchor) = self.literal_release_continuation_index() else {
            panic!("the pending literal-release task retains its Inbox continuation slot");
        };

        if self
            .entries
            .iter()
            .skip(anchor + 1)
            .any(|entry| match entry {
                InboxEntry::Message { .. } => true,
                InboxEntry::Signal(signal) => {
                    matches!(signal.as_ref(), Signal::DeferredMessage { .. })
                        || signal.is_otp_message_queue_entry()
                }
            })
        {
            return true;
        }

        let after_frontier = |lane: usize, ordinal: RegionSetLiteralMessageOrdinal| {
            frontier[lane].is_none_or(|cutoff| ordinal.sequence() > cutoff.sequence())
        };
        let same_owner_latest = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.same_owner_latest_live_ordinal)
            .or_else(|| {
                self.same_owner_arrivals
                    .iter()
                    .filter(|arrival| arrival.payload.is_some())
                    .map(SameOwnerInboxArrivalSlot::ordinal)
                    .max()
            });
        if same_owner_latest.is_some_and(|ordinal| {
            after_frontier(0, RegionSetLiteralMessageOrdinal::new(ordinal, 0))
        }) {
            return true;
        }

        let priority_latest = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.priority_latest_live_message_ordinal)
            .or_else(|| self.latest_priority_message_ordinal());
        priority_latest.is_some_and(|ordinal| after_frontier(1, ordinal))
    }

    /// Whether the queue conversion marker has an OTP queue entry after its
    /// original position. Separate message lanes use the cutoff captured when
    /// the marker was accepted, while the ordinary Inbox lane uses the live
    /// physical suffix after the retained signal.
    #[doc(hidden)]
    pub(crate) fn message_queue_data_conversion_has_following_otp_entry(
        &self,
        acceptance_frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    ) -> bool {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let Some(anchor) = self.message_queue_data_conversion_continuation_index() else {
            panic!("the pending queue conversion retains its original Inbox marker");
        };
        if self
            .entries
            .iter()
            .skip(anchor + 1)
            .any(|entry| match entry {
                InboxEntry::Message { .. } => true,
                InboxEntry::Signal(signal) => {
                    matches!(signal.as_ref(), Signal::DeferredMessage { .. })
                        || signal.is_otp_message_queue_entry()
                }
            })
        {
            return true;
        }

        let after_acceptance = |lane: usize, ordinal: RegionSetLiteralMessageOrdinal| {
            acceptance_frontier[lane].is_none_or(|cutoff| {
                ordinal.sequence() > cutoff.sequence()
                    || (ordinal.sequence() == cutoff.sequence() && ordinal.part() > cutoff.part())
            })
        };
        if self
            .recv_markers
            .as_ref()
            .and_then(|table| table.same_owner_latest_live_ordinal)
            .is_some_and(|ordinal| {
                after_acceptance(0, RegionSetLiteralMessageOrdinal::new(ordinal, 0))
            })
        {
            return true;
        }

        self.recv_markers
            .as_ref()
            .and_then(|table| table.priority_latest_live_message_ordinal)
            .is_some_and(|ordinal| after_acceptance(1, ordinal))
    }

    fn latest_priority_message_ordinal(
        &self,
    ) -> Option<dreamvm_term::RegionSetLiteralMessageOrdinal> {
        use dreamvm_term::RegionSetLiteralMessageOrdinal;

        let mut previous_sequence = None;
        let mut next_part = 0u32;
        let mut latest = None;
        for entry in &self.priority_messages {
            let InboxEntry::Message {
                publication_epoch,
                source_signal_epoch,
                ..
            } = entry
            else {
                unreachable!("the priority lane contains only mailbox messages")
            };
            let lane_ordinal = if let Some(epoch) = publication_epoch {
                previous_sequence = Some(epoch.get());
                next_part = 1;
                RegionSetLiteralMessageOrdinal::new(epoch.get(), 0)
            } else {
                let sequence = previous_sequence.unwrap_or(0);
                let part = next_part;
                next_part = next_part.saturating_add(1);
                RegionSetLiteralMessageOrdinal::new(sequence, part)
            };
            let ordinal = (*source_signal_epoch).map_or(lane_ordinal, |epoch| {
                RegionSetLiteralMessageOrdinal::new(epoch.get(), 0)
            });
            latest = Some(
                latest.map_or(ordinal, |prior: RegionSetLiteralMessageOrdinal| {
                    prior.max(ordinal)
                }),
            );
        }
        latest
    }

    /// Retire the continuation marker after the unread-message and semantic
    /// GC-need check commit, before the request enters Major or Old copy.
    #[doc(hidden)]
    pub(crate) fn retire_literal_release_continuation(&mut self) {
        let Some(index) = self.literal_release_continuation_index() else {
            panic!("the completed literal-release check retains its Inbox continuation slot");
        };
        let entry = self.remove_entry(index);
        assert!(
            matches!(entry, InboxEntry::Signal(signal)
                if matches!(signal.as_ref(), Signal::LiteralReleaseContinuation)),
            "the literal-release continuation retains its original signal slot"
        );
        self.signal_count = self
            .signal_count
            .checked_sub(1)
            .expect("the retained continuation remains in the signal count");
    }

    /// Visit exact message root coordinates and semantic attached extents in
    /// their append-only source lanes. Lane ordinals remain stable when later
    /// priority messages arrive ahead of the ordinary lane.
    #[doc(hidden)]
    pub fn visit_message_root_cohorts(
        &self,
        mut visit: impl FnMut(
            dreamvm_term::RegionSetLiteralMessageLane,
            dreamvm_term::RegionSetLiteralMessageOrdinal,
            usize,
            Option<usize>,
            usize,
        ),
    ) {
        self.visit_message_root_cohorts_with_data_mode(
            |lane, ordinal, payload, label, fragment_words, _, _| {
                visit(lane, ordinal, payload, label, fragment_words);
            },
        );
    }

    /// Visit exact message roots, attached extents and the placement committed
    /// for each message. This is the shared source for frozen conversion work;
    /// ordinary root-cohort callers keep the smaller callback above.
    #[doc(hidden)]
    pub fn visit_message_root_cohorts_with_data_mode(
        &self,
        mut visit: impl FnMut(
            dreamvm_term::RegionSetLiteralMessageLane,
            dreamvm_term::RegionSetLiteralMessageOrdinal,
            usize,
            Option<usize>,
            usize,
            InboxMessageDataMode,
            bool,
        ),
    ) {
        let mut payloads = 0usize;
        let mut labels = 0usize;
        for (slot_index, arrival) in self.same_owner_arrivals.iter().enumerate() {
            if arrival.payload.is_some() {
                visit(
                    dreamvm_term::RegionSetLiteralMessageLane::SameOwner,
                    dreamvm_term::RegionSetLiteralMessageOrdinal::new(arrival.ordinal(), 0),
                    payloads,
                    None,
                    usize::try_from(self.same_owner_arrival_fragment_words_at(slot_index))
                        .unwrap_or(usize::MAX),
                    arrival.data_mode,
                    arrival.is_installed(),
                );
                payloads += 1;
            }
        }
        for (lane, entries) in [
            (
                dreamvm_term::RegionSetLiteralMessageLane::Priority,
                &self.priority_messages,
            ),
            (
                dreamvm_term::RegionSetLiteralMessageLane::Ordinary,
                &self.entries,
            ),
        ] {
            let mut previous_sequence = None;
            let mut next_part = 0u32;
            for entry in entries {
                match entry {
                    InboxEntry::Message {
                        token,
                        publication_epoch,
                        fragment_words,
                        data_mode,
                        ..
                    } => {
                        let sequence = publication_epoch
                            .map_or_else(|| previous_sequence.unwrap_or(0), NonZeroU64::get);
                        let part = if publication_epoch.is_some() {
                            previous_sequence = Some(sequence);
                            next_part = 1;
                            0
                        } else {
                            let part = next_part;
                            next_part = next_part.saturating_add(1);
                            part
                        };
                        let label = token.live_label().map(|_| {
                            let label = labels;
                            labels += 1;
                            label
                        });
                        visit(
                            lane,
                            dreamvm_term::RegionSetLiteralMessageOrdinal::new(sequence, part),
                            payloads,
                            label,
                            usize::try_from(*fragment_words).unwrap_or(usize::MAX),
                            *data_mode,
                            true,
                        );
                        payloads += 1;
                    }
                    InboxEntry::Signal(_) => {
                        previous_sequence = None;
                        next_part = 0;
                    }
                }
            }
        }
        assert_eq!(
            (payloads, labels),
            self.resident_root_counts(),
            "message cohorts retain the original complete root category counts"
        );
    }

    /// Return the earliest unprocessed row in the frozen three-lane prefix.
    /// The service advances across already-OffHeap rows as well as copied rows,
    /// so an active conversion scans each original lane prefix once.
    #[doc(hidden)]
    pub fn next_message_queue_conversion_candidate(
        &self,
        frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
        cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    ) -> Option<InboxMessageConversionCandidate> {
        self.next_message_queue_conversion_candidate_from_positions(frontier, cursors, [0; 3])
    }

    /// Select from ephemeral row hints. Before reusing a hint, the method
    /// validates the row immediately before it against the stable cursor and
    /// reseeks from the lane start if a removal or insertion invalidated it.
    #[doc(hidden)]
    pub fn next_message_queue_conversion_candidate_from_positions(
        &self,
        frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
        cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
        positions: [usize; 3],
    ) -> Option<InboxMessageConversionCandidate> {
        use dreamvm_term::{RegionSetLiteralMessageLane as Lane, RegionSetLiteralMessageOrdinal};

        fn lane_index(lane: Lane) -> usize {
            match lane {
                Lane::SameOwner => 0,
                Lane::Priority => 1,
                Lane::Ordinary => 2,
            }
        }

        fn after(
            candidate: RegionSetLiteralMessageOrdinal,
            prior: RegionSetLiteralMessageOrdinal,
        ) -> bool {
            candidate.sequence() > prior.sequence()
                || (candidate.sequence() == prior.sequence() && candidate.part() > prior.part())
        }

        fn within(
            candidate: RegionSetLiteralMessageOrdinal,
            cutoff: RegionSetLiteralMessageOrdinal,
        ) -> bool {
            candidate.sequence() < cutoff.sequence()
                || (candidate.sequence() == cutoff.sequence() && candidate.part() <= cutoff.part())
        }

        fn row_matches(
            entries: &VecDeque<InboxEntry>,
            row_index: usize,
            ordinal: RegionSetLiteralMessageOrdinal,
        ) -> bool {
            if ordinal.part() == 0 {
                return matches!(
                    entries.get(row_index),
                    Some(InboxEntry::Message {
                        publication_epoch: Some(epoch),
                        ..
                    }) if epoch.get() == ordinal.sequence()
                ) || (ordinal.sequence() == 0
                    && matches!(
                        entries.get(row_index),
                        Some(InboxEntry::Message {
                            publication_epoch: None,
                            ..
                        })
                    ));
            }
            let Ok(part) = usize::try_from(ordinal.part()) else {
                return false;
            };
            let Some(base) = row_index.checked_sub(part) else {
                return false;
            };
            let base_matches = if ordinal.sequence() == 0 {
                matches!(
                    entries.get(base),
                    Some(InboxEntry::Message {
                        publication_epoch: None,
                        ..
                    })
                ) && (base == 0 || matches!(entries.get(base - 1), Some(InboxEntry::Signal(_))))
            } else {
                matches!(
                    entries.get(base),
                    Some(InboxEntry::Message {
                        publication_epoch: Some(epoch),
                        ..
                    }) if epoch.get() == ordinal.sequence()
                )
            };
            base_matches
                && matches!(
                    entries.get(row_index),
                    Some(InboxEntry::Message {
                        publication_epoch: None,
                        ..
                    })
                )
        }

        let mut scan_positions = positions;
        let mut next_positions = scan_positions;
        if scan_positions[0] != usize::MAX
            && let Some(cutoff) = frontier[0]
        {
            for row_index in scan_positions[0].min(self.same_owner_arrivals.len())
                ..self.same_owner_arrivals.len()
            {
                let arrival = &self.same_owner_arrivals[row_index];
                if arrival.payload.is_none() {
                    continue;
                }
                let ordinal = RegionSetLiteralMessageOrdinal::new(arrival.ordinal(), 0);
                if !within(ordinal, cutoff) {
                    continue;
                }
                next_positions[0] = row_index;
                return Some(InboxMessageConversionCandidate {
                    lane: Lane::SameOwner,
                    ordinal,
                    row_index,
                    next_lane_positions: next_positions,
                    data_mode: arrival.data_mode,
                    installed: arrival.is_installed(),
                });
            }
        }
        if scan_positions[0] != usize::MAX {
            next_positions[0] = usize::MAX;
        }

        for (lane, lane_entries) in [
            (Lane::Priority, &self.priority_messages),
            (Lane::Ordinary, &self.entries),
        ] {
            let lane_index = lane_index(lane);
            if scan_positions[lane_index] == usize::MAX {
                continue;
            }
            if let Some(cursor) = cursors[lane_index] {
                let valid = scan_positions[lane_index] != 0
                    && row_matches(
                        lane_entries,
                        scan_positions[lane_index].saturating_sub(1),
                        cursor,
                    );
                if !valid {
                    scan_positions[lane_index] = 0;
                    next_positions[lane_index] = 0;
                }
            } else {
                scan_positions[lane_index] = 0;
                next_positions[lane_index] = 0;
            }
            let Some(cutoff) = frontier[lane_index] else {
                next_positions[lane_index] = usize::MAX;
                continue;
            };
            let start = scan_positions[lane_index].min(lane_entries.len());
            let mut previous = if start == 0 {
                None
            } else {
                cursors[lane_index]
            };
            let mut next_part = previous
                .and_then(|ordinal| ordinal.part().checked_add(1))
                .unwrap_or(0);
            for (row_index, entry) in lane_entries.iter().enumerate().skip(start) {
                let (publication_epoch, data_mode) = match entry {
                    InboxEntry::Message {
                        publication_epoch,
                        data_mode,
                        ..
                    } => (publication_epoch, *data_mode),
                    InboxEntry::Signal(_) => {
                        previous = None;
                        next_part = 0;
                        continue;
                    }
                };
                let sequence = publication_epoch.map_or_else(
                    || previous.map_or(0, RegionSetLiteralMessageOrdinal::sequence),
                    NonZeroU64::get,
                );
                let part = if publication_epoch.is_some() {
                    previous = Some(RegionSetLiteralMessageOrdinal::new(sequence, 0));
                    next_part = 1;
                    0
                } else {
                    let part = next_part;
                    let Some(after_part) = part.checked_add(1) else {
                        next_positions[lane_index] = usize::MAX;
                        break;
                    };
                    next_part = after_part;
                    previous = Some(RegionSetLiteralMessageOrdinal::new(sequence, part));
                    part
                };
                let ordinal = RegionSetLiteralMessageOrdinal::new(sequence, part);
                if !within(ordinal, cutoff) {
                    continue;
                }
                if cursors[lane_index].is_some_and(|cursor| !after(ordinal, cursor)) {
                    continue;
                }
                next_positions[lane_index] = row_index;
                return Some(InboxMessageConversionCandidate {
                    lane,
                    ordinal,
                    row_index,
                    next_lane_positions: next_positions,
                    data_mode,
                    installed: true,
                });
            }
            if next_positions[lane_index] == scan_positions[lane_index] {
                next_positions[lane_index] = usize::MAX;
            }
        }
        None
    }

    /// Resolve global root ordinals only for the complete-root growth path.
    /// Fitting copies use the candidate's lane identity and row hint directly.
    #[doc(hidden)]
    pub fn message_queue_conversion_root_ordinals(
        &self,
        candidate: InboxMessageConversionCandidate,
    ) -> Option<(usize, Option<usize>)> {
        let mut result = None;
        self.visit_message_root_cohorts_with_data_mode(
            |lane, ordinal, payload, label, _, mode, installed| {
                if lane == candidate.lane
                    && ordinal == candidate.ordinal
                    && mode == InboxMessageDataMode::OnHeap
                    && installed
                {
                    result = Some((payload, label));
                }
            },
        );
        result
    }

    pub(crate) fn same_owner_arrival_is_unconverted_on_heap_prefix(
        &self,
        arrival: &SameOwnerInboxArrival,
        frontier: Option<dreamvm_term::RegionSetLiteralMessageOrdinal>,
    ) -> bool {
        let Some(frontier) = frontier else {
            return false;
        };
        if self.same_owner_arrival_payload(arrival).is_none() {
            return false;
        }
        let Some(slot) = self.same_owner_arrivals.get(arrival.slot) else {
            return false;
        };
        slot.data_mode == InboxMessageDataMode::OnHeap
            && dreamvm_term::RegionSetLiteralMessageOrdinal::new(slot.ordinal(), 0).sequence()
                <= frontier.sequence()
    }

    /// Borrow the installed on-heap source and its exact carrier row for one
    /// previously selected conversion candidate. Root indices and stable
    /// lane identity are revalidated in the same traversal that lends the
    /// mutable roots, so a stale scan cannot rewrite another message.
    #[doc(hidden)]
    pub fn prepare_message_queue_data_conversion_candidate(
        &mut self,
        candidate: InboxMessageConversionCandidate,
    ) -> Option<PreparedInboxMessageQueueDataConversion<'_>> {
        use dreamvm_term::{
            RegionSetLiteralMessageLane as Lane, RegionSetLiteralMessageOrdinal as Ordinal,
        };

        if !candidate.installed || candidate.data_mode != InboxMessageDataMode::OnHeap {
            return None;
        }
        let Inbox {
            same_owner_arrivals,
            priority_messages,
            entries,
            fragment_state,
            ..
        } = self;

        match candidate.lane {
            Lane::SameOwner => {
                let arrival = same_owner_arrivals.get_mut(candidate.row_index)?;
                let installed = arrival.is_installed();
                let ordinal = Ordinal::new(arrival.ordinal(), 0);
                if ordinal != candidate.ordinal
                    || !installed
                    || arrival.data_mode != InboxMessageDataMode::OnHeap
                {
                    return None;
                }
                let payload = arrival.payload.as_mut()?;
                let source_payload = *payload;
                Some(PreparedInboxMessageQueueDataConversion {
                    source_payload,
                    source_label: None,
                    payload,
                    label: None,
                    fragment_span: &mut arrival.fragment_span,
                    fragment_words: &mut arrival.fragment_words,
                    data_mode: &mut arrival.data_mode,
                    fragment_state,
                    _thread_bound: core::marker::PhantomData,
                })
            }
            Lane::Priority | Lane::Ordinary => {
                let lane_entries = if candidate.lane == Lane::Priority {
                    priority_messages
                } else {
                    entries
                };
                if candidate.ordinal.part() != 0 {
                    let base = candidate
                        .row_index
                        .checked_sub(usize::try_from(candidate.ordinal.part()).ok()?)?;
                    let sequence = candidate.ordinal.sequence();
                    let is_original = if sequence == 0 {
                        matches!(
                            lane_entries.get(base),
                            Some(InboxEntry::Message {
                                publication_epoch: None,
                                ..
                            })
                        ) && (base == 0
                            || matches!(lane_entries.get(base - 1), Some(InboxEntry::Signal(_))))
                    } else {
                        matches!(
                            lane_entries.get(base),
                            Some(InboxEntry::Message {
                                publication_epoch: Some(epoch),
                                ..
                            }) if epoch.get() == sequence
                        )
                    };
                    if !is_original {
                        return None;
                    }
                }
                let InboxEntry::Message {
                    term,
                    token,
                    publication_epoch,
                    fragment_span,
                    fragment_words,
                    data_mode,
                    ..
                } = lane_entries.get_mut(candidate.row_index)?
                else {
                    return None;
                };
                let valid_epoch = if candidate.ordinal.part() == 0 {
                    if candidate.ordinal.sequence() == 0 {
                        publication_epoch.is_none()
                    } else {
                        publication_epoch
                            .is_some_and(|epoch| epoch.get() == candidate.ordinal.sequence())
                    }
                } else {
                    publication_epoch.is_none()
                };
                if !valid_epoch || *data_mode != InboxMessageDataMode::OnHeap {
                    return None;
                }
                let source_payload = *term;
                let label = token.live_label_mut();
                let source_label = label.as_deref().copied();
                Some(PreparedInboxMessageQueueDataConversion {
                    source_payload,
                    source_label,
                    payload: term,
                    label,
                    fragment_span,
                    fragment_words,
                    data_mode,
                    fragment_state,
                    _thread_bound: core::marker::PhantomData,
                })
            }
        }
    }

    /// Count every resident signal root by its exact inbox role.
    ///
    /// Signals are cold relative to messages, so the immutable inventory walk
    /// follows the accepted signal set instead of retaining a second mutable
    /// category ledger beside the signal queue.
    pub(crate) fn resident_signal_root_counts(&self, mut count: impl FnMut(InboxRootKind)) {
        for signal in self.signal_iter() {
            signal.execution_root_count(|kind| count(inbox_signal_root_kind(kind)));
        }
    }

    /// Messages visible in this process's resident inbox.
    ///
    /// This counts only entries already folded into the inbox. Callers which
    /// need accepted but not yet folded arrivals must combine this value with
    /// the process's arrival-owner claim under its exact lease.
    pub fn pending_message_len(&self) -> usize {
        self.message_len()
    }

    /// Whether the inbox holds no messages (signals may still be queued).
    pub fn message_is_empty(&self) -> bool {
        self.message_len() == 0
    }

    /// Whether the current receive has a message left to scan.
    ///
    /// This differs from [`Self::message_is_empty`]: a selective receive may
    /// be parked with older messages still in the inbox after rejecting every
    /// one of them. A message appended after that scan sits at or beyond the
    /// save pointer and makes this return `true`; the rejected prefix does not.
    pub fn has_unscanned_message(&self) -> bool {
        if self.priority_save_ptr < self.priority_messages.len() {
            return true;
        }
        self.first_message_index_from(self.save_ptr).is_some()
    }

    fn receive_generation(
        &self,
    ) -> Result<core::num::NonZeroU64, ResidentReceiveCandidateRejection> {
        self.removals
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
            .ok_or(ResidentReceiveCandidateRejection::GenerationExhausted)
    }

    fn bump_receive_generation(&mut self) -> Result<(), ResidentReceiveCandidateRejection> {
        self.removals = self
            .removals
            .checked_add(1)
            .ok_or(ResidentReceiveCandidateRejection::GenerationExhausted)?;
        Ok(())
    }

    /// Start an independent selected native-mailbox scan.
    #[doc(hidden)]
    pub(crate) fn resident_mailbox_await_cursor(
        &self,
    ) -> Result<ResidentMailboxAwaitCursor, ResidentReceiveCandidateRejection> {
        Ok(ResidentMailboxAwaitCursor {
            priority: 0,
            ordinary: 0,
            generation: self.receive_generation()?,
        })
    }

    /// Admit the cold receive-table owner for one future request cleanup.
    ///
    /// This reserves the table independently of its fixed marker slots so an
    /// empty Inbox and a table with all required markers both have capacity.
    /// Call before publishing the request alias or monitor.
    ///
    /// # Errors
    ///
    /// Returns an error if storage for the receive table cannot be reserved.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "admission reports only whether the existing receive table can be reserved"
    )]
    pub fn try_reserve_native_request_cleanup_frontier(&mut self) -> Result<(), ()> {
        if self.recv_markers.is_none() {
            self.recv_markers = Some(RecvMarkerTableBox::try_new()?);
        }
        Ok(())
    }

    /// Freeze already published ordinary mail for one owner-managed request
    /// cleanup. Retrying admission preserves the original cutoff. Deferred
    /// payload placeholders already in this prefix retain their positions.
    ///
    /// # Panics
    ///
    /// Panics if receive-table storage was not admitted before publication.
    #[doc(hidden)]
    pub fn begin_native_request_cleanup(&mut self) -> bool {
        let table = self
            .recv_markers
            .as_ref()
            .expect("request cleanup receive-table storage was admitted before publication");
        if table.native_request_cleanup_end.is_some() {
            return false;
        }
        // Place the already normalized suffix behind the same owner fetch
        // frontier. Later Arrival fronts insert at or beyond this cutoff;
        // they cannot be moved into the old cleanup prefix.
        self.fetch_normalized_receive_prefix();
        self.recv_markers
            .as_mut()
            .expect("admitted request cleanup storage remains installed")
            .native_request_cleanup_end = Some(self.entries.len());
        true
    }

    /// Release the finite prefix after its matching replies have passed
    /// through ordinary receive and trace settlement.
    #[doc(hidden)]
    pub fn finish_native_request_cleanup(&mut self) {
        if let Some(table) = self.recv_markers.as_mut() {
            table.native_request_cleanup_end = None;
        }
    }

    /// An accepted payload in the cleanup prefix still needs its original
    /// deferred publication. Absence of a visible match is not completion
    /// while such a placeholder remains.
    #[doc(hidden)]
    pub fn native_request_cleanup_has_deferred(&self) -> bool {
        self.recv_markers
            .as_ref()
            .and_then(|table| table.native_request_cleanup_end)
            .is_some_and(|end| {
                self.entries.iter().take(end).any(|entry| {
                    matches!(
                        entry,
                        InboxEntry::Signal(signal)
                            if matches!(signal.as_ref(), Signal::DeferredMessage { .. })
                    )
                })
            })
    }

    /// Scan only the frozen ordinary prefix. Priority mail is never selected
    /// by request retirement, even when it carries a correlated tag.
    pub(crate) fn next_native_request_cleanup_candidate(
        &self,
        cursor: &mut ResidentMailboxAwaitCursor,
    ) -> Result<Option<ResidentMailboxAwaitCandidate>, ResidentReceiveCandidateRejection> {
        let Some(end) = self
            .recv_markers
            .as_ref()
            .and_then(|table| table.native_request_cleanup_end)
        else {
            return Err(ResidentReceiveCandidateRejection::Stale);
        };
        let generation = self.receive_generation()?;
        if cursor.generation != generation {
            cursor.ordinary = 0;
            cursor.generation = generation;
        }
        for index in cursor.ordinary..end {
            match &self.entries[index] {
                InboxEntry::Message { .. } => {
                    let candidate = ResidentMailboxAwaitCandidate {
                        lane: ResidentReceiveLane::Ordinary,
                        index,
                        generation,
                    };
                    self.validate_resident_mailbox_await_candidate(&candidate)?;
                    return Ok(Some(candidate));
                }
                InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::DeferredMessage { .. }) =>
                {
                    cursor.ordinary = index;
                    return Ok(None);
                }
                InboxEntry::Signal(_) => {}
            }
        }
        cursor.ordinary = end;
        Ok(None)
    }

    /// Select the next message for one independent native-mailbox scan.
    ///
    /// Priority messages always precede ordinary messages. Neither BEAM save
    /// pointer participates in selection or changes as a side effect.
    pub(crate) fn next_resident_mailbox_await_candidate(
        &self,
        cursor: &mut ResidentMailboxAwaitCursor,
    ) -> Result<Option<ResidentMailboxAwaitCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        if cursor.generation != generation {
            cursor.priority = 0;
            cursor.ordinary = 0;
            cursor.generation = generation;
        }
        if cursor.priority < self.priority_messages.len() {
            let candidate = ResidentMailboxAwaitCandidate {
                lane: ResidentReceiveLane::Priority,
                index: cursor.priority,
                generation,
            };
            self.validate_resident_mailbox_await_candidate(&candidate)?;
            return Ok(Some(candidate));
        }
        let Some(index) = self.first_message_index_from(cursor.ordinary) else {
            cursor.ordinary = self.ordinary_receive_scan_end(cursor.ordinary);
            return Ok(None);
        };
        let candidate = ResidentMailboxAwaitCandidate {
            lane: ResidentReceiveLane::Ordinary,
            index,
            generation,
        };
        self.validate_resident_mailbox_await_candidate(&candidate)?;
        Ok(Some(candidate))
    }

    /// Advance only the independent native-mailbox scan cursor.
    pub(crate) fn advance_resident_mailbox_await_candidate(
        &self,
        cursor: &mut ResidentMailboxAwaitCursor,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        self.validate_resident_mailbox_await_candidate(candidate)?;
        match candidate.lane {
            ResidentReceiveLane::Priority => cursor.priority = candidate.index + 1,
            ResidentReceiveLane::Ordinary => cursor.ordinary = candidate.index + 1,
        }
        Ok(())
    }

    /// Lend one independently selected native-mailbox candidate without moving
    /// either payload or sequential-trace label.
    pub(crate) fn with_resident_mailbox_await_candidate_words<R>(
        &self,
        candidate: &ResidentMailboxAwaitCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_mailbox_await_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated mailbox-await candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Move one matched payload into its process-owned await slot and leave a
    /// nil placeholder at the exact mailbox coordinate.
    pub(crate) fn claim_resident_mailbox_await_candidate(
        &mut self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<ExecutionWord, ResidentReceiveCandidateRejection> {
        self.validate_resident_mailbox_await_candidate(candidate)?;
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get_mut(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get_mut(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        let InboxEntry::Message { term, .. } = entry else {
            return Err(ResidentReceiveCandidateRejection::Stale);
        };
        Ok(std::mem::replace(
            term,
            dreamvm_term::execution_word_proof().nil(),
        ))
    }

    /// Remove one matched native-fiber ref candidate after its payload and
    /// live trace label have become owned. Claim and commit are adjacent, so
    /// no allocation or scheduler yield can expose the temporary nil root.
    pub(crate) fn commit_resident_native_ref_candidate(
        &mut self,
        candidate: ResidentMailboxAwaitCandidate,
    ) -> Result<ResidentInboxMsgToken, ResidentReceiveCandidateRejection> {
        let _source = self.claim_resident_mailbox_await_candidate(&candidate)?;
        Ok(self.commit_resident_mailbox_await_candidate(candidate))
    }

    /// Commit one exact native-mailbox removal without resetting bytecode
    /// receive state.
    pub(crate) fn commit_resident_mailbox_await_candidate(
        &mut self,
        candidate: ResidentMailboxAwaitCandidate,
    ) -> ResidentInboxMsgToken {
        let entry = self
            .validate_resident_mailbox_await_candidate(&candidate)
            .expect("a prepared native-mailbox candidate remains exact through commit");
        let InboxEntry::Message { term, .. } = entry else {
            unreachable!("a validated native-mailbox candidate remains a message")
        };
        assert_eq!(
            *term,
            dreamvm_term::execution_word_proof().nil(),
            "a claimed native-mailbox coordinate retains its nil placeholder"
        );
        let removed = match candidate.lane {
            ResidentReceiveLane::Priority => {
                let removed = self
                    .priority_messages
                    .remove(candidate.index)
                    .expect("the prepared priority await candidate remains installed");
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prepared priority await candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                if candidate.index < self.priority_save_ptr {
                    self.priority_save_ptr -= 1;
                }
                self.adjust_receive_for_priority_removal(candidate.index);
                removed
            }
            ResidentReceiveLane::Ordinary => {
                let removed = self
                    .entries
                    .remove(candidate.index)
                    .expect("the prepared ordinary await candidate remains installed");
                self.adjust_any_signal_floor_for_removal(candidate.index);
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prepared ordinary await candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                if candidate.index < self.save_ptr {
                    self.save_ptr -= 1;
                }
                if candidate.index < self.signal_floor {
                    self.signal_floor -= 1;
                }
                self.adjust_receive_for_ordinary_removal(candidate.index);
                removed
            }
        };
        if matches!(candidate.lane, ResidentReceiveLane::Priority) {
            self.retire_priority_message_order(&removed);
        }
        self.bump_receive_generation()
            .expect("a prepared mailbox-await generation remains advanceable");
        let InboxEntry::Message {
            token,
            data_mode,
            fragment_words,
            fragment_span,
            ..
        } = removed
        else {
            unreachable!("the committed mailbox-await candidate remains a message")
        };
        self.add_received_fragment_words(fragment_words);
        let has_fragment_span = fragment_span.is_some();
        self.retain_matched_fragment(
            fragment_span,
            usize::try_from(fragment_words).unwrap_or(usize::MAX),
        );
        self.remove_queued_fragment_words(fragment_words, data_mode, has_fragment_span);
        token
    }

    /// Install the exact selected receive candidate into an already-reserved
    /// interpreter root slot.
    ///
    /// The mailbox retains its payload root. Copying the word into `target`
    /// makes that register the second declared resident root while the returned
    /// scalar candidate is active. No payload or label is returned to the
    /// caller, and this operation never changes either selective cursor.
    #[doc(hidden)]
    pub fn install_current_resident_receive_candidate(
        &self,
        target: &mut ExecutionWord,
    ) -> Result<Option<ResidentReceiveCandidate>, ResidentReceiveCandidateRejection> {
        let Some(candidate) = self.current_beam_receive_candidate()? else {
            return Ok(None);
        };
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => &self.priority_messages[candidate.index],
            ResidentReceiveLane::Ordinary => &self.entries[candidate.index],
        };
        let InboxEntry::Message { term, .. } = entry else {
            unreachable!("a selected private receive coordinate identifies one message")
        };
        *target = *term;
        Ok(Some(candidate))
    }

    pub(crate) fn current_resident_receive_candidate(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Result<ResidentReceiveCandidate, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let (lane, index) = if self.priority_save_ptr < self.priority_messages.len() {
            (ResidentReceiveLane::Priority, self.priority_save_ptr)
        } else {
            (
                ResidentReceiveLane::Ordinary,
                self.first_message_index_from(self.save_ptr)
                    .ok_or(ResidentReceiveCandidateRejection::Stale)?,
            )
        };
        let candidate = ResidentReceiveCandidate {
            lane,
            index,
            generation,
            role: ResidentReceiveCandidateRole::NativeScan,
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(candidate)
    }

    /// Return the exact current selected receive coordinate without lending
    /// its payload.
    ///
    /// This is the process-private half of the BEAM-fiber receive terminal.
    /// The complete scheduler root inventory immediately consumes the scalar
    /// coordinate through `ProcessTermContext`; no mailbox word or label may
    /// cross the process boundary.
    pub(crate) fn next_resident_receive_candidate(
        &self,
    ) -> Result<Option<ResidentReceiveCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        let (lane, index) = if self.priority_save_ptr < self.priority_messages.len() {
            (ResidentReceiveLane::Priority, self.priority_save_ptr)
        } else {
            let Some(index) = self.first_message_index_from(self.save_ptr) else {
                return Ok(None);
            };
            (ResidentReceiveLane::Ordinary, index)
        };
        let candidate = ResidentReceiveCandidate {
            lane,
            index,
            generation,
            role: ResidentReceiveCandidateRole::NativeScan,
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(Some(candidate))
    }

    /// Qualify the current BEAM save cursor without exposing its payload.
    /// The interpreter uses this only after an implicit receive has changed
    /// that cursor, before its original terminal resumes.
    #[doc(hidden)]
    pub fn current_beam_receive_candidate(
        &self,
    ) -> Result<Option<ResidentReceiveCandidate>, ResidentReceiveCandidateRejection> {
        let generation = self.receive_generation()?;
        let (lane, index) = if self.priority_save_ptr < self.priority_receive_inner_end {
            (ResidentReceiveLane::Priority, self.priority_save_ptr)
        } else {
            let Some(index) = self.first_private_receive_message() else {
                return Ok(None);
            };
            (ResidentReceiveLane::Ordinary, index)
        };
        let candidate = ResidentReceiveCandidate {
            lane,
            index,
            generation,
            role: ResidentReceiveCandidateRole::BeamMatch,
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(Some(candidate))
    }

    /// Validate the original seat before its required self-signal Service.
    #[doc(hidden)]
    pub fn validate_receive_candidate_before_self_signal_drain(
        &self,
        candidate: &ResidentReceiveCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        self.validate_resident_receive_candidate(candidate)
            .map(|_| ())
    }

    /// Requalify that same seat after the required signal prefix settles.
    ///
    /// LoopRec drains signals before selecting. During this Service only tail
    /// arrivals and their original signal placeholders may change the inbox;
    /// neither can remove or precede the original selected message. Priority
    /// publication may reset its scan pointer, so restore the held priority
    /// seat rather than nominating a different message. The scheduler retains
    /// the original task and forbids all other mailbox consumers throughout.
    #[doc(hidden)]
    pub fn refresh_receive_candidate_after_self_signal_drain(
        &mut self,
        candidate: &mut ResidentReceiveCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        if candidate.role != ResidentReceiveCandidateRole::BeamMatch {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get(candidate.index),
        };
        if !matches!(entry, Some(InboxEntry::Message { .. })) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        if candidate.lane == ResidentReceiveLane::Ordinary
            && self.first_message_index_from(self.save_ptr) != Some(candidate.index)
        {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let generation = self.receive_generation()?;
        if candidate.lane == ResidentReceiveLane::Priority {
            self.priority_save_ptr = candidate.index;
        }
        candidate.generation = generation;
        self.validate_resident_receive_candidate(candidate)
            .map(|_| ())
    }

    /// Advance past one exact selected receive candidate without allocating.
    #[doc(hidden)]
    pub fn advance_resident_receive_candidate(
        &mut self,
        candidate: &ResidentReceiveCandidate,
    ) -> Result<(), ResidentReceiveCandidateRejection> {
        self.validate_resident_receive_candidate(candidate)?;
        match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_save_ptr = candidate.index + 1,
            ResidentReceiveLane::Ordinary => self.save_ptr = candidate.index + 1,
        }
        Ok(())
    }

    /// Lend the exact current payload and optional live label without removal.
    ///
    /// The callback is used only by the scheduler's complete running-root
    /// transaction. The scalar candidate selects and validates the mailbox
    /// payload directly, so later writes to the interpreter's match register
    /// cannot redirect removal. The callback may form one same-backing owned
    /// cohort, but it cannot retain a borrow of the inbox or mutate the
    /// candidate.
    #[doc(hidden)]
    pub(crate) fn with_resident_receive_candidate_words<R>(
        &self,
        candidate: &ResidentReceiveCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_receive_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated receive candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Lend one exact fiber candidate only to the process-owned purpose
    /// terminal.
    ///
    /// The mailbox entry remains part of the complete process inventory
    /// throughout this higher-ranked call, and only the scalar coordinate
    /// survives it.
    pub(crate) fn with_resident_fiber_receive_candidate_words<R>(
        &self,
        candidate: &ResidentReceiveCandidate,
        lend: impl FnOnce(ExecutionWord, Option<(ExecutionWord, ResidentSeqTraceMetadata)>) -> R,
    ) -> Result<R, ResidentReceiveCandidateRejection> {
        let entry = self.validate_resident_receive_candidate(candidate)?;
        let InboxEntry::Message { term, token, .. } = entry else {
            unreachable!("a validated fiber receive candidate remains a message")
        };
        Ok(lend(*term, token.live_trace_parts()))
    }

    /// Commit one prevalidated selected receive removal.
    ///
    /// The scheduler calls this only after trace publication has settled. The
    /// active task barrier excludes every competing mailbox mutation, so a
    /// validation failure is a framework invariant rather than a retryable
    /// state. Removal, cursor reset, packed accounting, and generation advance
    /// are allocation-free.
    #[doc(hidden)]
    pub fn commit_resident_receive_candidate(
        &mut self,
        candidate: ResidentReceiveCandidate,
    ) -> ResidentInboxMsgToken {
        self.validate_resident_receive_candidate(&candidate)
            .expect("a prevalidated selected receive candidate remains exact through commit");
        let removed = match candidate.lane {
            ResidentReceiveLane::Priority => {
                let removed = self
                    .priority_messages
                    .remove(candidate.index)
                    .expect("the prevalidated priority candidate remains installed");
                let InboxEntry::Message { token, .. } = &removed else {
                    unreachable!("the prevalidated priority candidate remains a message")
                };
                self.remove_message_counts(1, message_gc_root_count(token));
                self.adjust_receive_for_priority_removal(candidate.index);
                removed
            }
            ResidentReceiveLane::Ordinary => {
                let removed = self
                    .entries
                    .remove(candidate.index)
                    .expect("the prevalidated ordinary candidate remains installed");
                self.adjust_any_signal_floor_for_removal(candidate.index);
                self.adjust_receive_for_ordinary_removal(candidate.index);
                removed
            }
        };
        if let InboxEntry::Message { token, .. } = &removed
            && matches!(candidate.lane, ResidentReceiveLane::Ordinary)
        {
            self.remove_message_counts(1, message_gc_root_count(token));
        }
        if matches!(candidate.lane, ResidentReceiveLane::Priority) {
            self.retire_priority_message_order(&removed);
        }
        if matches!(candidate.lane, ResidentReceiveLane::Ordinary)
            && candidate.index < self.signal_floor
        {
            self.signal_floor -= 1;
        }
        self.bump_receive_generation()
            .expect("a prevalidated receive generation remains advanceable");
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        let InboxEntry::Message {
            token,
            data_mode,
            fragment_words,
            fragment_span,
            ..
        } = removed
        else {
            unreachable!("the committed receive candidate remains a message")
        };
        self.add_received_fragment_words(fragment_words);
        let has_fragment_span = fragment_span.is_some();
        self.retain_matched_fragment(
            fragment_span,
            usize::try_from(fragment_words).unwrap_or(usize::MAX),
        );
        self.remove_queued_fragment_words(fragment_words, data_mode, has_fragment_span);
        token.into_seq_trace_token()
    }

    /// The current selective-receive save-pointer position (a physical index
    /// into the entry deque). Primarily for testing / diagnostics.
    pub fn save_ptr(&self) -> usize {
        self.save_ptr
    }

    /// Total number of entries (messages AND signals) currently in the unified
    /// arrival-ordered deque.
    pub fn entry_count(&self) -> usize {
        self.entries.len() + self.priority_messages.len()
    }

    /// Monotone receive-coordinate generation since this inbox was created.
    /// An independent mailbox-await snapshots this so removals or newly visible
    /// messages below its watermark force a conservative re-scan.
    pub fn removals(&self) -> u64 {
        self.removals
    }

    /// Advance the save pointer past the current candidate message.
    ///
    /// Called by `loop_rec_end` when the candidate did not match. The pointer
    /// moves to just past the current message (skipping any intervening signal
    /// entries), so the next `loop_rec` sees the following message.
    pub fn advance_save(&mut self) {
        if self.priority_save_ptr < self.priority_messages.len() {
            self.priority_save_ptr += 1;
            return;
        }
        self.save_ptr = match self.first_message_index_from(self.save_ptr) {
            Some(i) => i + 1,
            None => self.ordinary_receive_scan_end(self.save_ptr),
        };
    }

    /// Reset the save pointer to the head of the queue (post-timeout rescan).
    pub fn reset_save(&mut self) {
        {
            self.priority_save_ptr = 0;
        }
        self.save_ptr = 0;
    }

    // -- selective receive marker optimization (OTP parity) ----------------

    /// Capture the active receive markers for one priority-message term scan.
    ///
    /// This returns a fixed-size stack value. A new priority queue starts with
    /// no markers observed, even if an earlier queue was emptied since the
    /// markers were reserved.
    #[doc(hidden)]
    pub fn prepare_priority_message_marker_scan(&self) -> InboxPriorityMessageMarkerScan {
        let clear_existing = self.priority_messages.is_empty();
        let mut markers = [None; RECV_MARKER_BLOCK_SIZE];
        if let Some(table) = &self.recv_markers {
            for (index, slot) in table.slots.iter().enumerate() {
                let reference = match slot.state {
                    RecvMarkerState::Bound { ref_words }
                    | RecvMarkerState::RequiredPending { ref_words }
                    | RecvMarkerState::RequiredReady { ref_words } => Some(ref_words),
                    RecvMarkerState::Free | RecvMarkerState::Reserved { .. } => None,
                };
                if let Some(reference) = reference {
                    markers[index] = Some((reference, slot.in_priority_queue && !clear_existing));
                }
            }
        }
        InboxPriorityMessageMarkerScan {
            markers,
            clear_existing,
            matched: 0,
        }
    }

    /// Commit the marker matches after a priority message has been installed.
    ///
    /// Returns OTP's insertion work: one unit for the insertion and four for
    /// each newly encountered active receive marker.
    #[doc(hidden)]
    pub fn commit_priority_message_marker_scan(
        &mut self,
        scan: InboxPriorityMessageMarkerScan,
    ) -> u64 {
        if scan.clear_existing {
            for slot in self
                .recv_markers
                .iter_mut()
                .flat_map(|table| table.slots.iter_mut())
            {
                slot.in_priority_queue = false;
            }
        }
        if let Some(table) = self.recv_markers.as_mut() {
            for (index, slot) in table.slots.iter_mut().enumerate() {
                if scan.matched & (1 << index) == 0 {
                    continue;
                }
                let current_reference = match slot.state {
                    RecvMarkerState::Bound { ref_words }
                    | RecvMarkerState::RequiredPending { ref_words }
                    | RecvMarkerState::RequiredReady { ref_words } => Some(ref_words),
                    RecvMarkerState::Free | RecvMarkerState::Reserved { .. } => None,
                };
                assert_eq!(
                    current_reference,
                    scan.markers[index].map(|(reference, _)| reference),
                    "receive-marker state cannot change during one message installation"
                );
                slot.in_priority_queue = true;
            }
        } else {
            assert_eq!(scan.matched, 0);
        }
        1 + 4 * u64::from(scan.matched.count_ones())
    }

    /// Reserve a receive marker slot at current queue watermarks.
    ///
    /// Fast path: returns `None` if both queues are currently empty, allowing
    /// the caller to store `undefined` without allocating a slot.
    /// Otherwise returns `Some(token)` identifying the reserved slot.
    pub fn reserve_recv_marker(&mut self) -> Option<i64> {
        if self.entries.is_empty() && self.priority_messages.is_empty() {
            return None;
        }
        self.reserve_recv_marker_slot()
    }

    fn reserve_recv_marker_slot(&mut self) -> Option<i64> {
        if self.recv_markers.is_none() {
            self.recv_markers = Some(RecvMarkerTableBox::try_new().ok()?);
        }
        let recv_markers = self.recv_markers.as_mut()?;
        let slot_idx = if let Some(idx) = recv_markers
            .slots
            .iter()
            .position(|slot| slot.state == RecvMarkerState::Free)
        {
            idx
        } else {
            recv_markers
                .slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| {
                    !matches!(
                        slot.state,
                        RecvMarkerState::RequiredPending { .. }
                            | RecvMarkerState::RequiredReady { .. }
                    )
                })
                .min_by_key(|(_, slot)| slot.alloc_order)
                .map(|(idx, _)| idx)?
        };

        recv_markers.next_token = recv_markers.next_token.wrapping_add(1);
        if recv_markers.next_token <= 0 {
            recv_markers.next_token = 1;
        }
        let token = recv_markers.next_token;

        recv_markers.next_alloc_order = recv_markers.next_alloc_order.wrapping_add(1);
        let alloc_order = recv_markers.next_alloc_order;

        recv_markers.slots[slot_idx] = RecvMarkerSlot {
            state: RecvMarkerState::Reserved { token },
            ordinary_watermark: self.entries.len(),
            priority_watermark: self.priority_messages.len(),
            in_priority_queue: false,
            alloc_order,
        };

        Some(token)
    }

    /// Reserve the existing marker owner for one implicit reply receive.
    ///
    /// Required bindings cannot be evicted by compiler marker reservations.
    /// Refusal occurs before the target request becomes visible.
    #[doc(hidden)]
    pub fn reserve_required_recv_marker(&mut self, ref_words: [u32; 3]) -> bool {
        let Some(token) = self.reserve_recv_marker_slot() else {
            return false;
        };
        self.bind_recv_marker(token, Some(ref_words));
        let table = self
            .recv_markers
            .as_mut()
            .expect("reservation retains its table");
        let slot = table.slots.iter_mut().find(|slot| {
            matches!(slot.state, RecvMarkerState::Bound { ref_words: words } if words == ref_words)
        }).expect("a fresh implicit reference retains its exact binding");
        slot.state = RecvMarkerState::RequiredPending { ref_words };
        true
    }

    pub(super) fn record_required_recv_marker(&mut self, ref_words: [u32; 3]) {
        let Some(table) = self.recv_markers.as_mut() else {
            return;
        };
        let Some(slot) = table.slots.iter_mut().find(|slot| {
            matches!(slot.state, RecvMarkerState::RequiredPending { ref_words: words } if words == ref_words)
        }) else { return; };
        // Capture this marker's installed position, not a later fold's tail.
        slot.ordinary_watermark = self.entries.len();
        slot.priority_watermark = self.priority_messages.len();
        slot.state = RecvMarkerState::RequiredReady { ref_words };
    }

    /// Apply only the exact still-live implicit marker, then release its slot.
    /// A marker canceled before target admission is inert when it later folds.
    #[doc(hidden)]
    pub fn apply_required_recv_marker(&mut self, ref_words: [u32; 3]) -> bool {
        let Some(table) = self.recv_markers.as_mut() else {
            return false;
        };
        let Some(slot) = table.slots.iter_mut().find(|slot| {
            matches!(slot.state, RecvMarkerState::RequiredReady { ref_words: words } if words == ref_words)
        }) else { return false; };
        self.save_ptr = slot.ordinary_watermark.min(self.entries.len());
        self.priority_save_ptr = slot.priority_watermark.min(self.priority_messages.len());
        self.receive_private_end = self.receive_private_end.max(self.save_ptr);
        self.priority_receive_private_end = self
            .priority_receive_private_end
            .max(self.priority_save_ptr);
        *slot = RecvMarkerSlot::default();
        true
    }

    /// Bind a reserved receive marker token to an internal reference identity.
    ///
    /// If `ref_words` is `Some(words)`, the slot transitions to `Bound`.
    /// Any other slot bound to the same reference is cleared.
    /// If `ref_words` is `None`, the matching reservation is cleared.
    pub fn bind_recv_marker(&mut self, token: i64, ref_words: Option<[u32; 3]>) {
        let Some(recv_markers) = self.recv_markers.as_mut() else {
            return;
        };
        let Some(slot_idx) = recv_markers.slots.iter().position(
            |slot| matches!(slot.state, RecvMarkerState::Reserved { token: t } if t == token),
        ) else {
            return;
        };

        if let Some(words) = ref_words {
            for (idx, other) in recv_markers.slots.iter_mut().enumerate() {
                if idx != slot_idx
                    && matches!(other.state, RecvMarkerState::Bound { ref_words: w } if w == words)
                {
                    *other = RecvMarkerSlot::default();
                }
            }
            recv_markers.slots[slot_idx].state = RecvMarkerState::Bound { ref_words: words };
        } else {
            recv_markers.slots[slot_idx] = RecvMarkerSlot::default();
        }
    }

    /// Activate a bound receive marker, positioning save pointers to watermarks.
    ///
    /// Returns `true` if a matching bound marker was found and applied.
    /// Otherwise resets save pointers to 0 and returns `false`.
    pub fn use_recv_marker(&mut self, ref_words: Option<[u32; 3]>) -> bool {
        if let Some(words) = ref_words
            && let Some(recv_markers) = self.recv_markers.as_ref()
            && let Some(slot) = recv_markers.slots.iter().find(
                |slot| matches!(slot.state, RecvMarkerState::Bound { ref_words: w } if w == words),
            )
        {
            self.save_ptr = slot.ordinary_watermark.min(self.entries.len());
            self.priority_save_ptr = slot.priority_watermark.min(self.priority_messages.len());
            return true;
        }
        self.reset_save();
        false
    }

    /// Clear receive marker slots matching the given reference words or reserved token.
    pub fn clear_recv_marker(&mut self, ref_words: Option<[u32; 3]>, token: Option<i64>) {
        let Some(recv_markers) = self.recv_markers.as_mut() else {
            return;
        };
        if let Some(words) = ref_words {
            for slot in &mut recv_markers.slots {
                if matches!(slot.state,
                    RecvMarkerState::Bound { ref_words: w }
                    | RecvMarkerState::RequiredPending { ref_words: w }
                    | RecvMarkerState::RequiredReady { ref_words: w } if w == words)
                {
                    *slot = RecvMarkerSlot::default();
                }
            }
        }
        if let Some(tok) = token {
            for slot in &mut recv_markers.slots {
                if matches!(slot.state, RecvMarkerState::Reserved { token: t } if t == tok) {
                    *slot = RecvMarkerSlot::default();
                }
            }
        }
    }

    fn adjust_receive_for_ordinary_removal(&mut self, index: usize) {
        if let Some(end) = self
            .recv_markers
            .as_mut()
            .and_then(|table| table.native_request_cleanup_end.as_mut())
        {
            *end = end.saturating_sub(usize::from(index < *end));
        }
        self.receive_private_end = self
            .receive_private_end
            .saturating_sub(usize::from(index < self.receive_private_end));
        self.receive_inner_end = self
            .receive_inner_end
            .saturating_sub(usize::from(index < self.receive_inner_end));
        let Some(recv_markers) = self.recv_markers.as_mut() else {
            return;
        };
        for slot in &mut recv_markers.slots {
            if !matches!(slot.state, RecvMarkerState::Free) && index < slot.ordinary_watermark {
                slot.ordinary_watermark -= 1;
            }
        }
    }

    fn adjust_receive_for_priority_removal(&mut self, index: usize) {
        self.priority_receive_private_end = self
            .priority_receive_private_end
            .saturating_sub(usize::from(index < self.priority_receive_private_end));
        self.priority_receive_inner_end = self
            .priority_receive_inner_end
            .saturating_sub(usize::from(index < self.priority_receive_inner_end));
        let Some(recv_markers) = self.recv_markers.as_mut() else {
            return;
        };
        for slot in &mut recv_markers.slots {
            if !matches!(slot.state, RecvMarkerState::Free) && index < slot.priority_watermark {
                slot.priority_watermark -= 1;
            }
        }
    }

    fn adjust_receive_for_ordinary_insertion(&mut self, index: usize) {
        self.adjust_native_request_cleanup_for_insertion(index);
        if index < self.receive_inner_end {
            self.receive_inner_end += 1;
        }
        if index < self.receive_private_end {
            self.receive_private_end += 1;
        }
        let Some(recv_markers) = self.recv_markers.as_mut() else {
            return;
        };
        for slot in &mut recv_markers.slots {
            let precedes_boundary = if matches!(slot.state, RecvMarkerState::RequiredReady { .. }) {
                index < slot.ordinary_watermark
            } else {
                index <= slot.ordinary_watermark
            };
            if !matches!(slot.state, RecvMarkerState::Free) && precedes_boundary {
                slot.ordinary_watermark += 1;
            }
        }
    }

    fn adjust_native_request_cleanup_for_insertion(&mut self, index: usize) {
        if let Some(end) = self
            .recv_markers
            .as_mut()
            .and_then(|table| table.native_request_cleanup_end.as_mut())
            && index < *end
        {
            *end += 1;
        }
    }

    fn adjust_markers_for_priority_insertion(&mut self, index: usize) {
        let Some(table) = self.recv_markers.as_mut() else {
            return;
        };
        for slot in &mut table.slots {
            if !matches!(slot.state, RecvMarkerState::Free) && index < slot.priority_watermark {
                slot.priority_watermark += 1;
            }
        }
    }

    /// Visit every resident message word and live sequential-trace label.
    ///
    /// Every visible or pending copied message contributes one payload slot;
    /// a live token contributes one additional label slot. Signals contribute their live
    /// execution roots. The callback is higher-ranked at the caller and no
    /// word reference can be retained beyond the enumeration.
    ///
    /// # Panics
    ///
    /// Panics if the packed root count has drifted from the complete entry
    /// traversal.
    #[doc(hidden)]
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(InboxRootKind, &'roots mut ExecutionWord),
    ) -> InboxFragmentRootAuthority<'roots> {
        self.visit_roots_and_literal_message_carriers_mut(visit, |_| {})
    }

    /// Visit every Inbox message root and its mutable fragment carrier in one
    /// traversal. The carrier callback includes empty fragment seats so a
    /// literal-release copy can attach its first receipt to the original
    /// message even when the incoming copy created no Fragment span.
    #[doc(hidden)]
    pub fn visit_roots_and_literal_message_carriers_mut<'roots>(
        &'roots mut self,
        mut visit_root: impl FnMut(InboxRootKind, &'roots mut ExecutionWord),
        mut visit_carrier: impl FnMut(InboxLiteralMessageCarrier<'roots>),
    ) -> InboxFragmentRootAuthority<'roots> {
        let queued_fragment_spans = self.literal_area_fragment_span_counts().0;
        let admitted_fragment_spans = self
            .fragment_state
            .as_ref()
            .map_or(0, |state| state.queued_fragment_span_count);
        debug_assert_eq!(
            queued_fragment_spans, admitted_fragment_spans,
            "the preadmitted matched-fragment capacity tracks every queued attachment"
        );
        assert!(
            self.fragment_state.is_some() || queued_fragment_spans == 0,
            "every source span retains its fragment accounting owner"
        );
        let mut expected_signal_roots = 0usize;
        self.resident_signal_root_counts(|_| {
            expected_signal_roots = expected_signal_roots
                .checked_add(1)
                .expect("resident signal root count overflowed");
        });
        let Self {
            seq_trace_generation,
            publication_identity,
            entries,
            same_owner_arrivals,
            priority_messages,
            save_ptr,
            priority_save_ptr,
            receive_private_end,
            priority_receive_private_end,
            receive_inner_end,
            priority_receive_inner_end,
            message_counts,
            deferred_message_count,
            signal_count,
            signal_floor,
            any_signal_floor,
            removals,
            fragment_state,
            recv_markers,
        } = self;
        let _: &mut Option<crate::SeqTraceResetGeneration> = seq_trace_generation;
        let _: &mut InboxPublicationIdentity = publication_identity;
        let _: &mut VecDeque<InboxEntry> = entries;
        let _: &mut VecDeque<InboxEntry> = priority_messages;
        let _: &mut usize = save_ptr;
        let _: &mut usize = priority_save_ptr;
        let _: &mut usize = receive_private_end;
        let _: &mut usize = priority_receive_private_end;
        let _: &mut usize = receive_inner_end;
        let _: &mut usize = priority_receive_inner_end;
        let _: &mut InboxMessageCounts = message_counts;
        let _: &mut usize = deferred_message_count;
        let _: &mut usize = signal_count;
        let _: &mut usize = signal_floor;
        let _: &mut Cell<usize> = any_signal_floor;
        let _: &mut u64 = removals;
        let _: &mut Option<RecvMarkerTableBox> = recv_markers;
        let _: &mut Option<InboxFragmentStateBox> = fragment_state;
        let _: fn(&Signal) = Signal::assert_detached_root_contract;
        let mut visited_roots = 0usize;
        let mut pending_roots = 0usize;
        let mut payloads = 0usize;
        let mut labels = 0usize;
        let mut signal_ordinal = 0usize;
        let mut alias_payloads = 0usize;
        let mut alias_labels = 0usize;
        let mut signal_labels = 0usize;
        for slot in same_owner_arrivals {
            let ordinal = dreamvm_term::RegionSetLiteralMessageOrdinal::new(slot.ordinal(), 0);
            if let Some(payload) = &mut slot.payload {
                visit_root(InboxRootKind::Message, payload);
                visited_roots += 1;
                pending_roots += 1;
                visit_carrier(InboxLiteralMessageCarrier::Message {
                    lane: dreamvm_term::RegionSetLiteralMessageLane::SameOwner,
                    ordinal,
                    payload_root_index: payloads,
                    label_root_index: None,
                    fragment_span: &mut slot.fragment_span,
                    fragment_words: &mut slot.fragment_words,
                    data_mode: slot.data_mode,
                });
                payloads += 1;
            }
        }
        for (lane, lane_entries) in [
            (
                dreamvm_term::RegionSetLiteralMessageLane::Priority,
                priority_messages,
            ),
            (dreamvm_term::RegionSetLiteralMessageLane::Ordinary, entries),
        ] {
            let mut previous_sequence = None;
            let mut next_part = 0u32;
            for entry in lane_entries {
                match entry {
                    InboxEntry::Message {
                        term,
                        token,
                        publication_epoch,
                        fragment_words,
                        fragment_span,
                        data_mode,
                        ..
                    } => {
                        visit_root(InboxRootKind::Message, term);
                        visited_roots += 1;
                        let label_root = if let Some(label) = token.live_label_mut() {
                            visit_root(InboxRootKind::SeqTraceLabel, label);
                            visited_roots += 1;
                            let root = labels;
                            labels += 1;
                            Some(root)
                        } else {
                            None
                        };
                        let sequence = publication_epoch
                            .map_or_else(|| previous_sequence.unwrap_or(0), NonZeroU64::get);
                        let part = if publication_epoch.is_some() {
                            previous_sequence = Some(sequence);
                            next_part = 1;
                            0
                        } else {
                            let part = next_part;
                            next_part = next_part.saturating_add(1);
                            part
                        };
                        visit_carrier(InboxLiteralMessageCarrier::Message {
                            lane,
                            ordinal: dreamvm_term::RegionSetLiteralMessageOrdinal::new(
                                sequence, part,
                            ),
                            payload_root_index: payloads,
                            label_root_index: label_root,
                            fragment_span,
                            fragment_words,
                            data_mode: *data_mode,
                        });
                        payloads += 1;
                    }
                    InboxEntry::Signal(signal) => {
                        previous_sequence = None;
                        next_part = 0;
                        match signal.as_mut() {
                            Signal::AliasMsg {
                                msg,
                                token,
                                message_data,
                                ..
                            } => {
                                let payload_root_index = alias_payloads;
                                alias_payloads += 1;
                                visit_root(InboxRootKind::SignalAliasMessage, msg.word_mut());
                                visited_roots += 1;
                                let label_root_index = match token {
                                    ResidentInboxMsgToken::Token(token) => {
                                        let label_root_index = alias_labels;
                                        alias_labels += 1;
                                        token.metadata.retain_scalar_contract();
                                        visit_root(
                                            InboxRootKind::SignalAliasSeqTraceLabel,
                                            &mut token.label,
                                        );
                                        visited_roots += 1;
                                        Some(label_root_index)
                                    }
                                    ResidentInboxMsgToken::Undefined
                                    | ResidentInboxMsgToken::Nil
                                    | ResidentInboxMsgToken::MonitorDown(_) => None,
                                };
                                visit_carrier(InboxLiteralMessageCarrier::AliasSignal {
                                    signal_ordinal,
                                    payload_root_index,
                                    label_root_index,
                                    fragment_span: &mut message_data.fragment_span,
                                    fragment_words: &mut message_data.fragment_words,
                                    data_mode: message_data.data_mode,
                                });
                            }
                            Signal::DeferredMessage {
                                id,
                                publication: Some(message),
                            } => {
                                let label_root_index =
                                    message.token.live_label_mut().map(|label| {
                                        let label_root_index = signal_labels;
                                        signal_labels += 1;
                                        visit_root(InboxRootKind::SignalSeqTraceLabel, label);
                                        visited_roots += 1;
                                        label_root_index
                                    });
                                visit_carrier(InboxLiteralMessageCarrier::DeferredSignal {
                                    signal_ordinal,
                                    deferred_id: *id,
                                    payload_root_index: None,
                                    label_root_index,
                                    fragment_span: &mut message.message_data.fragment_span,
                                    fragment_words: &mut message.message_data.fragment_words,
                                    data_mode: message.message_data.data_mode,
                                });
                            }
                            signal => signal.visit_execution_roots_mut(|kind, slot| {
                                visit_root(inbox_signal_root_kind(kind), slot);
                                if kind == SignalExecutionRootKind::SeqTraceLabel {
                                    signal_labels += 1;
                                }
                                visited_roots += 1;
                            }),
                        }
                        signal_ordinal += 1;
                    }
                }
            }
        }
        if let Some(state) = fragment_state.as_ref() {
            for fragment in state.matched_fragments.iter().rev() {
                visit_carrier(InboxLiteralMessageCarrier::MatchedFragment {
                    semantic_words: fragment.semantic_words,
                });
            }
        }
        assert_eq!(
            message_counts
                .gc_root_count()
                .checked_add(expected_signal_roots)
                .and_then(|roots| roots.checked_add(pending_roots))
                .expect("resident inbox root count overflowed"),
            visited_roots,
            "resident inbox root census drifted from the complete execution-word visitor"
        );
        let (
            fragment_state_slot,
            matched_fragments,
            queued_fragment_words,
            queued_on_heap_fragment_words,
            queued_fragment_span_count,
        ) = match fragment_state {
            Some(state) => {
                let state: &mut InboxFragmentState = state;
                (
                    None,
                    Some(&mut state.matched_fragments),
                    Some(&mut state.queued_fragment_words),
                    Some(&mut state.queued_on_heap_fragment_words),
                    Some(&mut state.queued_fragment_span_count),
                )
            }
            None => (Some(fragment_state), None, None, None, None),
        };
        InboxFragmentRootAuthority {
            fragment_state_slot,
            matched_fragments,
            queued_fragment_words,
            queued_on_heap_fragment_words,
            queued_fragment_span_count,
            queued_fragment_spans,
        }
    }

    pub(crate) fn try_reserve_next_matched_fragment_slot_with_pending(
        &mut self,
        pending_fragment_spans: usize,
    ) -> Result<(), ()> {
        let additional = self
            .fragment_state
            .as_ref()
            .map_or(0, |state| state.queued_fragment_span_count)
            .checked_add(pending_fragment_spans)
            .ok_or(())?
            .checked_add(1)
            .ok_or(())?;
        let state = Self::ensure_fragment_state(&mut self.fragment_state)?;
        state
            .matched_fragments
            .try_reserve(additional)
            .map_err(|_| ())
    }

    /// Re-admit one fragment span and its exact word totals when a retained
    /// signal-fold carrier is published back into the Inbox. The span was
    /// counted before the signal moved into its holder, but other arrivals
    /// may have changed the aggregate while it was held.
    pub(crate) fn try_reserve_signal_fold_fragment_return(
        &mut self,
        fragment_words: u32,
        data_mode: InboxMessageDataMode,
        pending_fragment_spans: usize,
        materializes_message: bool,
    ) -> Result<(), ()> {
        let state = Self::ensure_fragment_state(&mut self.fragment_state)?;
        state
            .queued_fragment_words
            .checked_add(fragment_words)
            .ok_or(())?;
        if materializes_message && data_mode == InboxMessageDataMode::OnHeap {
            state
                .queued_on_heap_fragment_words
                .checked_add(fragment_words)
                .ok_or(())?;
        }
        let additional = state
            .queued_fragment_span_count
            .checked_add(pending_fragment_spans)
            .ok_or(())?;
        state
            .matched_fragments
            .try_reserve(additional)
            .map_err(|_| ())
    }

    /// Count exact queued and matched attached-fragment holders before a
    /// mutable root walk reserves its span projection.
    #[doc(hidden)]
    pub fn literal_area_fragment_span_counts(&self) -> (usize, usize) {
        let queued_same_owner = self
            .same_owner_arrivals
            .iter()
            .filter(|slot| {
                slot.is_installed() && (slot.fragment_words != 0 || slot.fragment_span.is_some())
            })
            .count();
        let queued = self
            .priority_messages
            .iter()
            .chain(self.entries.iter())
            .filter(|entry| {
                matches!(
                    entry,
                    InboxEntry::Message {
                        fragment_words,
                        fragment_span,
                        ..
                    } if *fragment_words != 0 || fragment_span.is_some()
                )
            })
            .count()
            .checked_add(
                self.priority_messages
                    .iter()
                    .chain(self.entries.iter())
                    .filter(|entry| match entry {
                        InboxEntry::Signal(signal) => match signal.as_ref() {
                            Signal::AliasMsg { message_data, .. } => {
                                message_data.fragment_words != 0
                                    || message_data.fragment_span.is_some()
                            }
                            Signal::DeferredMessage {
                                publication: Some(message),
                                ..
                            } => {
                                message.message_data.fragment_words != 0
                                    || message.message_data.fragment_span.is_some()
                            }
                            _ => false,
                        },
                        InboxEntry::Message { .. } => false,
                    })
                    .count(),
            )
            .expect("signal and message fragment counts fit the inbox length")
            .checked_add(queued_same_owner)
            .expect("queued fragment-span count overflowed");
        (
            queued,
            self.fragment_state
                .as_ref()
                .map_or(0, |state| state.matched_fragments.len()),
        )
    }

    /// Whether a delivered selected monitor `DOWN` remains in either mailbox
    /// lane for this exact reference.
    #[doc(hidden)]
    pub fn has_delivered_monitor_down(&self, monitor_ref: &Ref) -> bool {
        self.priority_messages
            .iter()
            .chain(self.entries.iter())
            .any(|entry| {
                matches!(
                    entry,
                    InboxEntry::Message { token, .. }
                        if token.monitor_down_ref() == Some(monitor_ref)
                )
            })
    }

    /// Remove the first delivered selected monitor `DOWN` for one exact ref.
    ///
    /// Priority messages are searched first because they precede the ordinary
    /// lane in receive order. A successful removal rewinds both selective
    /// receive cursors and updates the packed message/root counts, priority
    /// population, signal floor, and removal generation without allocating.
    /// A wrong ref returns `false` without changing any inbox byte.
    #[doc(hidden)]
    pub fn remove_delivered_monitor_down(&mut self, monitor_ref: &Ref) -> bool {
        if let Some(index) = self.priority_messages.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Message { token, .. }
                    if token.monitor_down_ref() == Some(monitor_ref)
            )
        }) {
            let removed = self
                .priority_messages
                .remove(index)
                .expect("the matching priority DOWN remains installed");
            self.retire_priority_message_order(&removed);
            let InboxEntry::Message {
                token,
                data_mode,
                fragment_words,
                fragment_span,
                ..
            } = removed
            else {
                unreachable!("the matching priority DOWN remains a message")
            };
            self.remove_queued_fragment_words(fragment_words, data_mode, fragment_span.is_some());
            self.remove_message_counts(1, message_gc_root_count(&token));
            self.bump_receive_generation()
                .expect("resident inbox receive generation exhausted");
            self.priority_save_ptr = 0;
            self.save_ptr = 0;
            self.adjust_receive_for_priority_removal(index);
            return true;
        }

        let Some(index) = self.entries.iter().position(|entry| {
            matches!(
                entry,
                InboxEntry::Message { token, .. }
                    if token.monitor_down_ref() == Some(monitor_ref)
            )
        }) else {
            return false;
        };
        let removed = self.remove_entry(index);
        debug_assert!(matches!(removed, InboxEntry::Message { .. }));
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        true
    }

    /// Classify one complete selected mailbox for an allocation-free flush.
    ///
    /// The callback receives only message payload words. Signals are retained
    /// without inspection. Every decision and retained-entry seat is reserved
    /// before this method returns, so a later heap transaction can commit the
    /// exact rewrite without allocation or semantic projection.
    #[doc(hidden)]
    pub fn prepare_resident_message_flush<E>(
        &self,
        mut remove: impl FnMut(ExecutionWord) -> Result<bool, E>,
    ) -> Result<PreparedResidentMessageFlush, ResidentMessageFlushPreparationFailure<E>> {
        let mut priority_remove = Vec::new();
        priority_remove
            .try_reserve_exact(self.priority_messages.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut ordinary_remove = Vec::new();
        ordinary_remove
            .try_reserve_exact(self.entries.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut priority_kept = VecDeque::new();
        priority_kept
            .try_reserve_exact(self.priority_messages.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;
        let mut ordinary_kept = VecDeque::new();
        ordinary_kept
            .try_reserve_exact(self.entries.len())
            .map_err(|_| ResidentMessageFlushPreparationFailure::Capacity)?;

        let mut removed = 0usize;
        for entry in &self.priority_messages {
            let decision = match entry {
                InboxEntry::Message { term, .. } => {
                    remove(*term).map_err(ResidentMessageFlushPreparationFailure::Classify)?
                }
                InboxEntry::Signal(_) => {
                    unreachable!("the selected priority lane contains only messages")
                }
            };
            removed += usize::from(decision);
            priority_remove.push(decision);
        }
        for entry in &self.entries {
            let decision = match entry {
                InboxEntry::Message { term, .. } => {
                    remove(*term).map_err(ResidentMessageFlushPreparationFailure::Classify)?
                }
                InboxEntry::Signal(_) => false,
            };
            removed += usize::from(decision);
            ordinary_remove.push(decision);
        }
        let removed = u64::try_from(removed)
            .map_err(|_| ResidentMessageFlushPreparationFailure::GenerationExhausted)?;
        let final_removals = self
            .removals
            .checked_add(removed)
            .ok_or(ResidentMessageFlushPreparationFailure::GenerationExhausted)?;
        Ok(PreparedResidentMessageFlush {
            priority_remove: priority_remove.into_boxed_slice(),
            ordinary_remove: ordinary_remove.into_boxed_slice(),
            priority_kept,
            ordinary_kept,
            final_removals,
        })
    }

    /// Commit one fully classified selected mailbox flush.
    ///
    /// No allocation, term read, or failure remains. Kept messages and every
    /// signal preserve their relative lane order, while all receive cursors
    /// restart at the queue head exactly as OTP's zero-time flush receive does.
    #[doc(hidden)]
    pub fn commit_resident_message_flush(
        &mut self,
        mut prepared: PreparedResidentMessageFlush,
    ) -> usize {
        assert_eq!(
            prepared.priority_remove.len(),
            self.priority_messages.len(),
            "a prepared priority flush retains the exact mailbox generation"
        );
        assert_eq!(
            prepared.ordinary_remove.len(),
            self.entries.len(),
            "a prepared ordinary flush retains the exact mailbox generation"
        );
        let mut removed = 0usize;
        for (entry, remove) in std::mem::take(&mut self.priority_messages)
            .into_iter()
            .zip(prepared.priority_remove)
        {
            if remove {
                let InboxEntry::Message {
                    token,
                    data_mode,
                    fragment_words,
                    fragment_span,
                    ..
                } = entry
                else {
                    unreachable!("the selected priority lane contains only messages")
                };
                self.remove_queued_fragment_words(
                    fragment_words,
                    data_mode,
                    fragment_span.is_some(),
                );
                self.remove_message_counts(1, message_gc_root_count(&token));
                self.adjust_receive_for_priority_removal(prepared.priority_kept.len());
                removed += 1;
            } else {
                prepared.priority_kept.push_back(entry);
            }
        }

        let mut first_signal = None;
        self.any_signal_floor.set(0);
        for (entry, remove) in std::mem::take(&mut self.entries)
            .into_iter()
            .zip(prepared.ordinary_remove)
        {
            if remove {
                let InboxEntry::Message {
                    token,
                    data_mode,
                    fragment_words,
                    fragment_span,
                    ..
                } = entry
                else {
                    unreachable!("a selected flush never removes a signal")
                };
                self.remove_queued_fragment_words(
                    fragment_words,
                    data_mode,
                    fragment_span.is_some(),
                );
                self.remove_message_counts(1, message_gc_root_count(&token));
                self.adjust_receive_for_ordinary_removal(prepared.ordinary_kept.len());
                removed += 1;
            } else {
                if matches!(entry, InboxEntry::Signal(_)) {
                    first_signal.get_or_insert(prepared.ordinary_kept.len());
                }
                prepared.ordinary_kept.push_back(entry);
            }
        }
        self.priority_messages = prepared.priority_kept;
        self.entries = prepared.ordinary_kept;
        self.refresh_priority_latest_live_message_ordinal();
        self.priority_save_ptr = 0;
        self.save_ptr = 0;
        self.signal_floor = first_signal.unwrap_or(self.entries.len());
        self.removals = prepared.final_removals;
        removed
    }

    // -- token introspection (seq_trace) -----------------------------------

    // -- signal side --------------------------------------------------------

    /// Enqueue every signal in original arrival order, including direct kill.
    /// A kill prevents execution but cannot overtake earlier relationship
    /// effects from its sender. This method does not transform the signal's
    /// payload; the caller prepares it before enqueue.
    pub fn push_signal(&mut self, signal: Signal) {
        self.push_signal_with_pending_fragment_spans(signal, 0);
    }

    pub(crate) fn push_signal_with_pending_fragment_spans(
        &mut self,
        mut signal: Signal,
        pending_fragment_spans: usize,
    ) {
        if Self::queued_signal_fragment_state(&signal).is_some() {
            self.try_reserve_next_matched_fragment_slot_with_pending(pending_fragment_spans)
                .expect("an attached signal admits its future matched-fragment slot");
        }
        self.add_queued_signal_fragment_words(&signal);
        self.capture_literal_release_frontier(&mut signal);
        self.entries.push_back(InboxEntry::Signal(Box::new(signal)));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(self.entries.len() - 1));
        self.signal_count += 1;
    }

    /// Reserve the exact Inbox position used by one queue-mode conversion.
    #[doc(hidden)]
    pub(crate) fn try_prepare_message_queue_data_conversion_marker(
        &mut self,
    ) -> Result<PreparedMessageQueueDataConversionMarker, ()> {
        let next_signal_count = self.signal_count.checked_add(1).ok_or(())?;
        if self.recv_markers.is_none() {
            self.recv_markers = Some(RecvMarkerTableBox::try_new()?);
        }
        self.refresh_same_owner_latest_live_ordinal();
        self.refresh_priority_latest_live_message_ordinal();
        self.entries.try_reserve(1).map_err(|_| ())?;
        Ok(PreparedMessageQueueDataConversionMarker {
            signal: Box::new(Signal::MessageQueueDataConversionContinuation),
            next_signal_count,
        })
    }

    /// Publish the marker into the preadmitted Inbox tail.
    #[doc(hidden)]
    pub(crate) fn commit_message_queue_data_conversion_marker(
        &mut self,
        mut marker: PreparedMessageQueueDataConversionMarker,
    ) {
        assert!(
            self.entries.len() < self.entries.capacity(),
            "the queue-mode continuation retains its preadmitted Inbox seat"
        );
        self.capture_literal_release_frontier(marker.signal.as_mut());
        self.entries.push_back(InboxEntry::Signal(marker.signal));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(self.entries.len() - 1));
        self.signal_count = marker.next_signal_count;
    }

    /// Whether this conversion's original ordered marker is the next selected
    /// signal. An earlier deferred message builder must finish before it.
    #[doc(hidden)]
    pub(crate) fn message_queue_data_conversion_marker_is_ready(
        &self,
        encode_fenced: bool,
    ) -> bool {
        let Some((marker_index, signal)) = self
            .entries
            .iter()
            .enumerate()
            .skip(self.signal_floor)
            .find_map(|(index, entry)| match entry {
                InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => {
                    Some((index, signal.as_ref()))
                }
                _ => None,
            })
        else {
            return false;
        };
        // Entries before the first unconsumed signal cannot hold deferred
        // builders, so only inspect the live signal-bearing prefix.
        matches!(signal, Signal::MessageQueueDataConversionContinuation)
            && !self
                .entries
                .iter()
                .skip(self.signal_floor)
                .take(marker_index - self.signal_floor)
                .any(|entry| {
                    matches!(entry, InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::DeferredMessage { .. }))
                })
    }

    /// Remove the conversion marker after completion or latest-mode
    /// cancellation. It remains in its original signal position while work is
    /// sliced, so following controls cannot pass it.
    #[doc(hidden)]
    pub(crate) fn retire_message_queue_data_conversion_marker(&mut self) {
        assert!(self.try_retire_message_queue_data_conversion_marker());
    }

    /// Retire either the queued record or its installed continuation on exit.
    pub(crate) fn try_retire_message_queue_data_conversion_marker(&mut self) -> bool {
        let index = self
            .entries
            .iter()
            .position(|entry| {
                matches!(entry, InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::MessageQueueDataConversionContinuation | Signal::MessageQueueDataConversion(_)))
            });
        let Some(index) = index else {
            return false;
        };
        let marker = self.remove_entry(index);
        assert!(
            matches!(marker, InboxEntry::Signal(signal)
                if matches!(signal.as_ref(), Signal::MessageQueueDataConversionContinuation | Signal::MessageQueueDataConversion(_))),
            "the queue-mode conversion retires its original marker"
        );
        self.signal_count = self
            .signal_count
            .checked_sub(1)
            .expect("the queue-mode continuation remains in the signal count");
        true
    }

    pub(crate) fn capture_literal_release_frontier(&mut self, signal: &mut Signal) {
        if let Signal::MessageQueueDataConversion(request) = signal {
            self.refresh_same_owner_latest_live_ordinal();
            self.refresh_priority_latest_live_message_ordinal();
            request.acceptance_frontier = self.message_queue_data_conversion_acceptance_frontier();
        }
        if let Signal::LiteralRelease { frontier, .. } = signal
            && frontier.is_none()
        {
            self.refresh_same_owner_latest_live_ordinal();
            self.refresh_priority_latest_live_message_ordinal();
            *frontier = Some(self.literal_release_message_frontier());
        }
    }

    /// Remove the entry at physical index `i`, keeping the message-scan save
    /// pointer pinned to the same logical position.
    ///
    /// The save pointer is a physical index into `entries`. Removing an entry
    /// strictly before it shifts every following entry (the message it points
    /// at) down by one, so the pointer must decrement to keep addressing the
    /// same message. Removing an entry at or after the save pointer leaves it
    /// untouched. This is what lets a signal be drained from the middle of the
    /// deque without stranding the save pointer past a yet-to-be-scanned
    /// message -- the failure mode the two-container split could never hit
    /// (signals lived in a separate queue, so draining one never disturbed the
    /// mailbox save pointer).
    fn remove_entry(&mut self, i: usize) -> InboxEntry {
        let entry = self.entries.remove(i).expect("index in-bounds");
        self.adjust_any_signal_floor_for_removal(i);

        if let InboxEntry::Message {
            token,
            data_mode,
            fragment_words,
            fragment_span,
            ..
        } = &entry
        {
            self.remove_queued_fragment_words(*fragment_words, *data_mode, fragment_span.is_some());
            self.remove_message_counts(1, message_gc_root_count(token));
        } else if let InboxEntry::Signal(signal) = &entry {
            self.remove_queued_signal_fragment_words(signal);
        }
        if matches!(&entry, InboxEntry::Signal(signal) if matches!(signal.as_ref(),
            Signal::DeferredMessage { publication: Some(_), .. }))
        {
            self.deferred_message_count = self
                .deferred_message_count
                .checked_sub(1)
                .expect("a removed deferred message retains its payload deficit");
            self.remove_message_counts(1, 0);
        }
        // Bump the receive generation so a live mailbox-await watermark (a
        // physical index this shift-adjust does NOT reach) knows to re-scan.
        self.bump_receive_generation()
            .expect("resident inbox receive generation exhausted");

        if i < self.save_ptr {
            self.save_ptr -= 1;
        }
        if i < self.signal_floor {
            self.signal_floor -= 1;
        }
        self.adjust_receive_for_ordinary_removal(i);

        entry
    }

    fn adjust_any_signal_floor_for_removal(&self, index: usize) {
        let floor = self.any_signal_floor.get();
        if index < floor {
            self.any_signal_floor.set(floor - 1);
        }
    }

    /// Constant-time bound check for [`Self::signal_floor`]. The mixed mutation
    /// law reconciles the signal-free prefix. Rewalking that entire prefix on
    /// each scanner would make debug execution quadratic in mailbox size.
    #[inline]
    fn debug_assert_signal_floor(&self) {
        #[cfg(debug_assertions)]
        {
            let floor = self.any_signal_floor.get();
            debug_assert!(floor <= self.entries.len());
            debug_assert!(
                self.entries
                    .iter()
                    .take(floor.min(64))
                    .all(|entry| matches!(entry, InboxEntry::Message { .. }))
            );
        }
        debug_assert!(
            self.signal_floor <= self.entries.len(),
            "signal_floor {} exceeds entries len {}",
            self.signal_floor,
            self.entries.len()
        );
    }

    /// Dequeue the first signal in arrival order. Returns `None` when no
    /// signal is pending.
    ///
    /// Removing the signal from its arrival slot preserves the relative order
    /// of the surrounding messages and remaining signals.
    pub fn next_signal(&mut self, encode_fenced: bool) -> Option<Signal> {
        if self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let mut first_signal = None;
        let i = (self.signal_floor..self.entries.len()).find(|&i| match &self.entries[i] {
            InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => true,
            InboxEntry::Signal(_) => {
                first_signal.get_or_insert(i);
                false
            }
            InboxEntry::Message { .. } => false,
        })?;
        // Everything before `first_signal.unwrap_or(i)` is messages; the
        // removal shifts nothing below `i`, so that prefix is the new floor
        // (remove_entry's `i < floor` adjust does not fire -- floor <= i).
        self.signal_floor = first_signal.unwrap_or(i);
        if matches!(self.entries.get(i), Some(InboxEntry::Signal(signal))
            if matches!(signal.as_ref(), Signal::LiteralReleaseContinuation
                | Signal::MessageQueueDataConversionContinuation))
        {
            return None;
        }
        match self.remove_entry(i) {
            InboxEntry::Signal(sig) => {
                self.signal_count -= 1;
                Some(*sig)
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Whether the next selected non-message signal opens the OTP raw-count
    /// receipt. The owner uses this read-only probe to admit the cold receipt
    /// before removing the signal or committing its effect.
    #[doc(hidden)]
    #[must_use]
    pub fn next_signal_needs_otp_count_receipt(&self, encode_fenced: bool) -> bool {
        self.first_signal_from_floor(encode_fenced)
            .is_some_and(|signal| signal.otp_selected_outer_count_units() != 0)
    }

    /// Return the exact queued system-task kind for preadmitting its existing
    /// task holder before the ordered signal is removed.
    #[doc(hidden)]
    #[must_use]
    pub fn next_signal_selected_system_task_kind(
        &self,
        encode_fenced: bool,
    ) -> Option<crate::SystemTaskKind> {
        match self.first_signal_from_floor(encode_fenced)? {
            Signal::SystemTask { kind, .. } => Some(kind.clone()),
            _ => None,
        }
    }

    /// Pop the next high-priority signal (a direct kill), if any.
    ///
    /// Consume kill only when it is the next signal. Earlier relationship
    /// effects retain their arrival order. The ordinary removal adjusts the
    /// receive position; kill never converts to a mailbox message.
    pub fn pop_high_prio_signal(&mut self, encode_fenced: bool) -> Option<Signal> {
        if self.front_has_high_priority_signal(encode_fenced) {
            self.next_signal(encode_fenced)
        } else {
            None
        }
    }

    /// Whether the next queued signal is a direct kill.
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        self.front_has_high_priority_signal(false)
    }

    #[doc(hidden)]
    pub fn front_has_high_priority_signal(&self, encode_fenced: bool) -> bool {
        self.first_signal_from_floor(encode_fenced)
            .is_some_and(is_high_priority)
    }

    /// Whether a direct kill is queued anywhere in the original signal order.
    /// This vetoes bytecode and trap resumption, without granting permission to
    /// consume kill before earlier signal effects.
    #[doc(hidden)]
    pub fn has_pending_direct_kill(&self) -> bool {
        self.signal_iter().any(is_high_priority)
    }

    /// Whether the arrival-ordered signal lane retains selected system work.
    #[doc(hidden)]
    pub fn has_system_task_signal(&self) -> bool {
        self.signal_iter().any(|signal| {
            matches!(
                signal,
                Signal::SystemTask { .. }
                    | Signal::InternalSystemTask { .. }
                    | Signal::LiteralRelease { .. }
                    | Signal::LiteralReleaseContinuation
                    | Signal::MessageQueueDataConversionContinuation
                    | Signal::MessageQueueDataConversion(_)
            )
        })
    }

    /// Remove the first arrival-ordered signal, returning its physical index
    /// and exact owned signal.
    ///
    /// This removal leaves the save pointer unchanged. The caller either
    /// restores that signal with [`Self::restore_signal_in_place`] or settles
    /// the removed slot with [`Self::discard_signal_slot`]. Term-bearing
    /// conversion uses the separate rooted resident signal-fold transaction.
    ///
    /// # Panics
    ///
    /// Never in practice: `i` is produced by scanning `self.entries` for a
    /// `Signal` entry immediately above, so the `remove` at `i` is always
    /// in-bounds and always yields `InboxEntry::Signal`.
    pub fn take_next_queued_signal(&mut self, encode_fenced: bool) -> Option<(usize, Signal)> {
        if self.signal_count == 0 {
            // No signal can be found in the arrival queue.
            return None;
        }
        self.debug_assert_signal_floor();
        let mut first_signal = None;
        let i = (self.signal_floor..self.entries.len()).find(|&i| match &self.entries[i] {
            InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => true,
            InboxEntry::Signal(_) => {
                first_signal.get_or_insert(i);
                false
            }
            InboxEntry::Message { .. } => false,
        })?;
        // `first_signal.unwrap_or(i)` becomes the new floor: the prefix stays
        // signal-free after the plain remove (which shifts only entries AFTER
        // `i`). The in-place conversion that usually follows advances it one
        // further past the message it inserts when no earlier signal was skipped.
        // An earlier accepted data builder retains its physical position.
        self.signal_floor = first_signal.unwrap_or(i);
        if matches!(self.entries.get(i), Some(InboxEntry::Signal(signal))
            if matches!(signal.as_ref(), Signal::LiteralReleaseContinuation
                | Signal::MessageQueueDataConversionContinuation))
        {
            return None;
        }
        self.adjust_any_signal_floor_for_removal(i);
        match self.entries.remove(i).expect("index in-bounds") {
            InboxEntry::Signal(sig) => {
                self.remove_queued_signal_fragment_words(&sig);
                self.signal_count -= 1;
                Some((i, *sig))
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// The first signal at or after `signal_floor`, ignoring the priority lane.
    fn first_signal_from_floor(&self, encode_fenced: bool) -> Option<&Signal> {
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => {
                    Some(&**signal)
                }
                InboxEntry::Signal(_) => None,
                InboxEntry::Message { .. } => None,
            })
    }

    /// The next drainable ordinary signal. A direct kill ahead of it, or an
    /// empty signal queue, yields `None`.
    fn front_signal(&self, encode_fenced: bool) -> Option<&Signal> {
        if self.front_has_high_priority_signal(encode_fenced) || self.signal_count == 0 {
            return None;
        }
        self.first_signal_from_floor(encode_fenced)
    }

    fn front_signal_mut(&mut self, encode_fenced: bool) -> Option<&mut Signal> {
        if self.front_has_high_priority_signal(encode_fenced) || self.signal_count == 0 {
            return None;
        }
        self.entries
            .iter_mut()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => {
                    Some(signal.as_mut())
                }
                InboxEntry::Signal(_) => None,
                InboxEntry::Message { .. } => None,
            })
    }

    /// Accepted data builders do not block later control signals or codec work.
    #[doc(hidden)]
    pub fn has_pending_control_signals(&self) -> bool {
        self.first_signal_from_floor(true).is_some()
    }

    /// Whether the next drainable ordinary signal is an introspection request.
    ///
    /// A direct kill at the signal front makes
    /// this return false. The selected owner uses this immutable probe while
    /// the boxed request still occupies its exact arrival slot, then reserves
    /// every pending-holder destination before calling
    /// [`Self::take_next_selected_introspect_request`].
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_introspect_request(&self, encode_fenced: bool) -> bool {
        matches!(
            self.front_signal(encode_fenced),
            Some(Signal::IntrospectRequest { .. })
        )
    }

    /// Inspect only the original front signal before reserving its mutation.
    #[doc(hidden)]
    pub fn next_signal_process_flag_depth(&self, encode_fenced: bool) -> Option<Option<usize>> {
        match self.first_signal_from_floor(encode_fenced)? {
            Signal::ProcessFlagRequest { save_calls, .. } => Some(*save_calls),
            _ => None,
        }
    }

    /// Whether the next serviceable signal requires the actor's MAIN boundary.
    /// The request and its immutable source remain at the original arrival seat.
    #[doc(hidden)]
    pub fn next_signal_is_selected_trace_change(&self, encode_fenced: bool) -> bool {
        matches!(
            self.front_signal(encode_fenced),
            Some(Signal::SelectedTraceChange { .. })
        )
    }

    fn next_selected_trace_change_mut(
        &mut self,
        encode_fenced: bool,
    ) -> Option<&mut crate::SelectedTraceChangeRequest> {
        match self.front_signal_mut(encode_fenced)? {
            Signal::SelectedTraceChange { request } => Some(request),
            _ => None,
        }
    }

    /// Withdraw the exact original boxed trace request for final Port-home publication.
    /// No replacement box or arrival seat is allocated. The original physical
    /// slot is restored on ingress refusal or settled only after accepted transfer.
    ///
    /// # Panics
    /// Panics if the qualified front arrival is no longer a signal.
    #[doc(hidden)]
    pub fn take_selected_trace_change_home_source(
        &mut self,
        encode_fenced: bool,
    ) -> Option<(usize, Box<Signal>)> {
        if !self.next_signal_is_selected_trace_change(encode_fenced) {
            return None;
        }
        let mut first_signal = None;
        let index =
            (self.signal_floor..self.entries.len()).find(|&index| match &self.entries[index] {
                InboxEntry::Signal(signal) if is_selected_signal_front(signal, encode_fenced) => {
                    true
                }
                InboxEntry::Signal(_) => {
                    first_signal.get_or_insert(index);
                    false
                }
                InboxEntry::Message { .. } => false,
            })?;
        self.signal_floor = first_signal.unwrap_or(index);
        let InboxEntry::Signal(source) = self.entries.remove(index).expect("exact front arrival")
        else {
            unreachable!("qualified trace request is the original signal");
        };
        self.adjust_any_signal_floor_for_removal(index);
        self.signal_count -= 1;
        Some((index, source))
    }

    /// Restore the same boxed request to its unchanged original arrival slot.
    ///
    /// # Panics
    /// Panics if the service releases the original slot's conserved capacity.
    #[doc(hidden)]
    pub fn restore_selected_trace_change_home_source(&mut self, index: usize, source: Box<Signal>) {
        assert!(matches!(&*source, Signal::SelectedTraceChange { .. }));
        assert!(
            self.entries.len() < self.entries.capacity(),
            "original arrival capacity remains admitted"
        );
        self.entries.insert(index, InboxEntry::Signal(source));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(index));
        self.signal_count += 1;
        self.signal_floor = self.signal_floor.min(index);
    }

    /// Settle the accepted original transfer with the normal receive generation law.
    ///
    /// # Panics
    /// Panics if the canonical receive generation is exhausted.
    #[doc(hidden)]
    pub fn commit_selected_trace_change_home_slot(&mut self, index: usize) {
        self.discard_signal_slot(index);
    }

    /// Withdraw only the front request's word-free probe for guard-free service.
    /// Its request, completion producer and arrival coordinate remain in place.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the exact transfer keeps request, code cohort and probe ownership separate"
    )]
    pub fn take_next_selected_trace_change_probe(
        &mut self,
        encode_fenced: bool,
    ) -> Option<(
        dreamvm_error::YieldingTrace4Request,
        Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        Option<Box<crate::SelectedTraceChangeProbe>>,
    )> {
        let request = self.next_selected_trace_change_mut(encode_fenced)?;
        Some((
            request.request.clone(),
            request.admission.clone(),
            request.probe.take(),
        ))
    }

    /// Restore one probe to the same arrival-positioned request after service.
    ///
    /// # Panics
    ///
    /// Panics if the owner replaces its front request or already owns a probe
    /// during a synchronous guard-free service invocation.
    #[doc(hidden)]
    pub fn restore_next_selected_trace_change_probe(
        &mut self,
        encode_fenced: bool,
        probe: Option<Box<crate::SelectedTraceChangeProbe>>,
    ) {
        let request = self
            .next_selected_trace_change_mut(encode_fenced)
            .expect("the target service retains its exact trace-change front");
        assert!(request.probe.is_none(), "one request owns one probe");
        request.probe = probe;
    }

    /// Consume the preclassified request after every pending holder reserves.
    ///
    /// No allocation or user destructor occurs between removal and return.
    /// The vacated signal slot is settled before the move-only request leaves
    /// the inbox, preserving the receive save pointer and message cutoff.
    #[doc(hidden)]
    pub fn take_next_selected_introspect_request(
        &mut self,
        encode_fenced: bool,
    ) -> Option<crate::PendingIntrospect> {
        if !self.next_signal_is_selected_introspect_request(encode_fenced) {
            return None;
        }
        let (index, signal) = self
            .take_next_queued_signal(encode_fenced)
            .expect("the immutable request probe retains its exact signal slot");
        let Signal::IntrospectRequest {
            items,
            reply,
            observe_self_as_running,
        } = signal
        else {
            unreachable!("the immutable request probe retains its exact variant")
        };
        self.discard_signal_slot(index);
        Some(crate::PendingIntrospect {
            items,
            reply,
            observed_status: observe_self_as_running.then_some(crate::ProcessStatus::Running),
        })
    }

    /// Whether the next drainable signal is one internal selected system task.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_is_selected_internal_system_task(&self, encode_fenced: bool) -> bool {
        matches!(
            self.front_signal(encode_fenced),
            Some(
                Signal::InternalSystemTask { .. }
                    | Signal::LiteralRelease { .. }
                    | Signal::MessageQueueDataConversion(_)
            )
        )
    }

    /// Whether the ordered queue-mode conversion marker is the selected signal.
    #[must_use]
    #[doc(hidden)]
    pub(crate) fn next_signal_is_selected_message_queue_conversion(
        &self,
        encode_fenced: bool,
    ) -> bool {
        self.message_queue_data_conversion_marker_is_ready(encode_fenced)
    }

    /// Describe the next selected incoming-monitor storage requirement.
    ///
    /// The signal remains in its exact arrival slot while the process reserves
    /// cold target-side monitor state. A direct kill at the front keeps precedence and
    /// therefore makes this probe return `None`.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_monitor_has_registered_name(
        &self,
        encode_fenced: bool,
    ) -> Option<bool> {
        match self.front_signal(encode_fenced)? {
            Signal::Monitor {
                registered_name, ..
            } => Some(registered_name.is_some()),
            _ => None,
        }
    }

    /// Whether the exact selected scalar front removes an incoming monitor.
    #[doc(hidden)]
    pub(crate) fn next_signal_is_selected_demonitor(&self, encode_fenced: bool) -> bool {
        matches!(
            self.front_signal(encode_fenced),
            Some(Signal::Demonitor { .. })
        )
    }

    /// Whether the complete control queue contains one scalar relationship.
    /// Message entries do not require a scan to establish the control count.
    #[doc(hidden)]
    pub fn has_single_selected_scalar_relationship(&self) -> bool {
        self.signal_count == 1
            && matches!(
                self.first_signal_from_floor(false),
                Some(Signal::Monitor { .. } | Signal::Demonitor { .. })
            )
    }

    /// Borrow the identity of one ordinary resident alias-message control.
    /// Other controls, retained folds and priority messages stay unselected.
    #[must_use]
    #[doc(hidden)]
    pub fn single_selected_alias_reference(&self) -> Option<&Ref> {
        if self.signal_count != 1 {
            return None;
        }
        match self.first_signal_from_floor(false)? {
            Signal::AliasMsg {
                alias,
                priority: false,
                ..
            } => Some(alias),
            _ => None,
        }
    }

    /// Snapshot the next link identity and inherited sessions without consuming it.
    #[doc(hidden)]
    pub fn next_signal_selected_link_source(
        &self,
        encode_fenced: bool,
    ) -> Result<
        Option<(
            dreamvm_term::Pid,
            Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
        )>,
        dreamvm_trace::registry::SelectedTraceePublicationRejection,
    > {
        match self.front_signal(encode_fenced) {
            Some(Signal::Link {
                from,
                trace_inheritance,
            }) => Ok(Some((
                from.clone(),
                trace_inheritance
                    .as_ref()
                    .map(dreamvm_trace::registry::SelectedLinkTraceInheritance::try_clone)
                    .transpose()?,
            ))),
            _ => Ok(None),
        }
    }

    /// Snapshot an unlink's exact acknowledgement identity before mutation.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_unlink_source(
        &self,
        encode_fenced: bool,
    ) -> Option<(dreamvm_term::Pid, u64)> {
        match self.front_signal(encode_fenced)? {
            Signal::Unlink { from, id } => Some((from.clone(), *id)),
            _ => None,
        }
    }

    /// Whether the next ordinary signal needs the selected owner signal fold.
    ///
    /// The signal stays in place. A direct kill remains ahead of this lane and
    /// therefore prevents admission until the owner has applied it.
    #[must_use]
    pub(crate) fn next_signal_is_resident_fold_candidate(&self, encode_fenced: bool) -> bool {
        matches!(
            self.front_signal(encode_fenced),
            Some(
                Signal::Exit { .. }
                    | Signal::PortExit { .. }
                    | Signal::Down { .. }
                    | Signal::TimeOffsetChange { .. }
                    | Signal::AliasMsg { .. }
                    | Signal::ProcessSuspensionRequest { .. }
            )
        )
    }

    /// Return the generation of the next ordinary signal-fold placeholder.
    pub(crate) fn next_resident_signal_fold_placeholder(
        &self,
        encode_fenced: bool,
    ) -> Option<core::num::NonZeroU64> {
        match self.front_signal(encode_fenced)? {
            Signal::ResidentSignalFold { generation } => Some(*generation),
            _ => None,
        }
    }

    /// Move the next preclassified signal into its process-owned holder.
    ///
    /// The rootless marker replaces the signal inside the existing box, so
    /// this transfer allocates nothing and leaves message/signal counts and
    /// physical positions unchanged. Fragment custody moves to the fold owner.
    pub(crate) fn install_resident_signal_fold_placeholder(
        &mut self,
        encode_fenced: bool,
        generation: core::num::NonZeroU64,
    ) -> Option<Signal> {
        if !self.next_signal_is_resident_fold_candidate(encode_fenced) {
            return None;
        }
        let signal = self
            .front_signal_mut(encode_fenced)
            .expect("the immutable fold probe retains the first ordinary signal");
        let signal = std::mem::replace(signal, Signal::ResidentSignalFold { generation });
        self.remove_queued_signal_fragment_words(&signal);
        Some(signal)
    }

    /// Restore one cancelled signal fold at its exact arrival position.
    #[allow(
        clippy::result_large_err,
        reason = "a stale placeholder returns the original signal for caller-controlled retirement"
    )]
    pub(crate) fn restore_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
        signal: Signal,
    ) -> Result<(), Signal> {
        let fragment_state = Self::queued_signal_fragment_state(&signal);
        self.debug_assert_signal_floor();
        let mut entries = self.entries.iter_mut().skip(self.signal_floor);
        let Some(slot) = entries.find_map(|entry| match entry {
            InboxEntry::Signal(slot)
                if matches!(
                    slot.as_ref(),
                    Signal::ResidentSignalFold {
                        generation: installed
                    } if *installed == generation
                ) =>
            {
                Some(slot)
            }
            InboxEntry::Signal(_) | InboxEntry::Message { .. } => None,
        }) else {
            return Err(signal);
        };
        let placeholder = std::mem::replace(slot.as_mut(), signal);
        assert!(matches!(
            placeholder,
            Signal::ResidentSignalFold {
                generation: installed
            } if installed == generation
        ));
        if let Some((words, _)) = fragment_state {
            self.add_queued_fragment_span(words);
        }
        Ok(())
    }

    /// Consume the preclassified internal task after holder reservation.
    #[doc(hidden)]
    pub fn take_next_selected_internal_system_task(
        &mut self,
        encode_fenced: bool,
    ) -> Option<crate::PendingInternalSystemTask> {
        if !self.next_signal_is_selected_internal_system_task(encode_fenced) {
            return None;
        }
        let literal_release = matches!(
            self.front_signal(encode_fenced),
            Some(Signal::LiteralRelease { .. })
        );
        let conversion = matches!(
            self.front_signal(encode_fenced),
            Some(Signal::MessageQueueDataConversion(_))
        );
        let (index, signal) = if literal_release || conversion {
            self.debug_assert_signal_floor();
            let mut first_signal = None;
            let index = (self.signal_floor..self.entries.len()).find(|&index| {
                match &self.entries[index] {
                    InboxEntry::Signal(signal)
                        if is_selected_signal_front(signal, encode_fenced) =>
                    {
                        true
                    }
                    InboxEntry::Signal(_) => {
                        first_signal.get_or_insert(index);
                        false
                    }
                    InboxEntry::Message { .. } => false,
                }
            })?;
            self.signal_floor = first_signal.unwrap_or(index);
            let InboxEntry::Signal(slot) = &mut self.entries[index] else {
                unreachable!("the literal release probe retains its signal slot");
            };
            let continuation = if conversion {
                Signal::MessageQueueDataConversionContinuation
            } else {
                Signal::LiteralReleaseContinuation
            };
            let signal = std::mem::replace(slot.as_mut(), continuation);
            (index, signal)
        } else {
            self.take_next_queued_signal(encode_fenced)
                .expect("the internal system-task probe retains its exact signal slot")
        };
        let task = match signal {
            Signal::InternalSystemTask { kind, reply } => {
                crate::PendingInternalSystemTask::CodeCheck(crate::PendingInternalSystemCodeCheck {
                    kind,
                    reply,
                    public_predecessors: usize::MAX,
                })
            }
            Signal::MessageQueueDataConversion(request) => {
                crate::PendingInternalSystemTask::MessageQueueDataConversion(request)
            }
            Signal::LiteralRelease {
                area,
                kind,
                frontier,
                completion,
            } => crate::PendingInternalSystemTask::LiteralRelease(
                crate::PendingPersistentLiteralRelease {
                    source: area,
                    kind,
                    completion,
                    unread_frontier: frontier.expect(
                        "the receiver stamps a release source boundary when the signal publishes",
                    ),
                    dependency: if kind == crate::RuntimeLiteralReleaseKind::PersistentTerm {
                        crate::PersistentLiteralReleaseDependency::Uncaptured
                    } else {
                        crate::PersistentLiteralReleaseDependency::Ready
                    },
                    native_phase: crate::PersistentLiteralReleaseNativePhase::Major,
                    public_predecessors: usize::MAX,
                    unread_cursors: [None; 3],
                    unread_slice_messages: 0,
                    unread_slice_raw_units: 1,
                    unread_slice_raw_limit: None,
                    unread_slice_open: true,
                    unread_partial: None,
                    unread_gc_need: None,
                    unread_gc_need_deferred_once: false,
                    release_gc_reductions: None,
                    unread_started: false,
                },
            ),
            _ => unreachable!("the internal system-task probe retains its exact variant"),
        };
        if !literal_release && !conversion {
            self.discard_signal_slot(index);
        }
        Some(task)
    }

    /// Take the next arrival-ordered signal only when it is a deferred-message
    /// placeholder and no high-priority signal is pending.
    ///
    /// Native/taskless owners use this narrow probe before their ordinary
    /// signal fold. It leaves every other signal untouched so lifecycle work
    /// ahead of the placeholder retains its established drain semantics.
    ///
    /// # Panics
    ///
    /// Never in practice: `index` is produced by scanning `self.entries` for
    /// a `Signal` entry, and is re-read and removed at that same `index`
    /// before anything else can mutate the deque, so both the read and the
    /// `remove` always see `InboxEntry::Signal`.
    pub fn take_next_deferred_message_signal(&mut self) -> Option<(usize, u64)> {
        let (index, _) = self.next_deferred_message_signal()?;
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("position matched a Signal")
        };
        let Signal::DeferredMessage {
            id,
            publication: None,
        } = signal.as_ref()
        else {
            return None;
        };
        let id = *id;
        self.signal_floor = index;
        let InboxEntry::Signal(_) = self.entries.remove(index).expect("index in-bounds") else {
            unreachable!("position matched a Signal")
        };
        self.adjust_any_signal_floor_for_removal(index);
        self.signal_count -= 1;
        Some((index, id))
    }

    /// Restore a signal that yielded while being handled to the exact slot it
    /// occupied before [`Self::take_next_queued_signal`] removed it.
    pub fn restore_signal_in_place(&mut self, index: usize, signal: Signal) {
        let fragment_state = Self::queued_signal_fragment_state(&signal);
        self.entries
            .insert(index, InboxEntry::Signal(Box::new(signal)));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(index));
        if let Some((words, _)) = fragment_state {
            self.add_queued_fragment_span(words);
        }
        self.signal_count += 1;
        self.signal_floor = self.signal_floor.min(index);
    }

    /// Settle a non-converting drained signal: apply the save-pointer
    /// adjustment the [`Inbox::take_next_queued_signal`] removal deferred.
    ///
    /// A signal removed strictly before the save pointer shifts the message the
    /// pointer addresses down by one, so the pointer must follow it down to keep
    /// addressing the same message -- the invariant `Inbox::remove_entry`
    /// maintains. A signal at or after the pointer leaves it untouched. `index`
    /// is the original removal index and the save pointer is still its pre-take
    /// value (the take did not adjust it), so this reproduces `remove_entry`'s
    /// condition exactly. Settlement also invalidates independent receive
    /// coordinates, just like an ordinary entry removal.
    ///
    /// # Panics
    ///
    /// Panics if the canonical receive generation is exhausted.
    pub fn discard_signal_slot(&mut self, index: usize) {
        self.bump_receive_generation()
            .expect("resident inbox receive generation exhausted");
        if index < self.save_ptr {
            self.save_ptr -= 1;
        }
        self.adjust_receive_for_ordinary_removal(index);
    }

    /// Whether any signal is pending (either queue).
    pub fn signal_is_empty(&self) -> bool {
        debug_assert!(self.signal_count <= self.entries.len());
        self.signal_count == 0
    }

    /// Total number of pending signals across both queues.
    pub fn signal_len(&self) -> usize {
        debug_assert!(self.signal_count <= self.entries.len());
        self.signal_count
    }

    /// Signals visible in this process's resident inbox.
    ///
    /// This counts only entries already folded into the inbox. Callers which
    /// need accepted but not yet folded arrivals must combine this value with
    /// the process's arrival-owner claim under its exact lease.
    pub fn pending_signal_len(&self) -> usize {
        self.signal_count
    }

    /// O(n) ground-truth signal count over the arrival queue, the definition
    /// `signal_count` mirrors. Used by the mixed mutation reconciliation law,
    /// rather than rewalking the mailbox on each debug readiness query.
    #[cfg(test)]
    fn scan_signal_len(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, InboxEntry::Signal(_)))
            .count()
    }

    /// Inspect only controls inside the owner's already captured fetch.
    pub(crate) fn private_signal_iter(&self) -> impl Iterator<Item = &Signal> {
        self.entries
            .iter()
            .take(self.receive_private_end)
            .filter_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(signal.as_ref()),
                InboxEntry::Message { .. } => None,
            })
    }

    /// Iterate signals in original arrival order. Read-only; does not consume.
    pub fn signal_iter(&self) -> impl Iterator<Item = &Signal> {
        let entries = self.entries.iter();
        entries
            .skip(if self.signal_count == 0 {
                self.entries.len()
            } else if self.deferred_message_count != 0 {
                self.any_signal_floor.get().min(self.entries.len())
            } else {
                self.signal_floor
            })
            .filter_map(|e| match e {
                InboxEntry::Signal(s) => Some(&**s),
                InboxEntry::Message { .. } => None,
            })
    }

    // These readiness predicates reject an empty signal set before examining
    // exit semantics. The shared iterator also skips that empty set and the
    // established signal-free prefix for root census and other signal readers.
    // With signals present it filters the remaining arrival-ordered suffix;
    // messages interleaved among those signals remain part of that walk.

    /// Whether a queued exit signal would terminate the owner at its next
    /// drain, given `trap_exit`. See
    /// `signal_queue::pending_fatal_exit_over` for the decision table.
    pub fn pending_fatal_exit(
        &self,
        trap_exit: bool,
        link_is_active: impl Fn(&dreamvm_term::Pid) -> bool,
    ) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        pending_fatal_exit_over(self.signal_iter(), trap_exit, link_is_active)
    }

    /// Whether a queued exit signal would be *observed* by the owner at its
    /// next drain (terminate, or with `trap_exit` become a message).
    pub fn has_pending_observable_exit(&self, trap_exit: bool) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        has_pending_observable_exit_over(self.signal_iter(), trap_exit)
    }

    /// Whether a queued exit should interrupt an ordinary I/O trap.
    pub fn has_pending_trap_interrupt_exit(
        &self,
        trap_exit: bool,
        link_is_active: impl Fn(&dreamvm_term::Pid) -> bool,
    ) -> bool {
        if self.signal_count == 0 {
            return false;
        }
        has_pending_trap_interrupt_exit_over(self.signal_iter(), trap_exit, link_is_active)
    }

    /// Whether the ingested signal FIFO contains ordered liveness work.
    ///
    /// Scheduler callers use this only after the selected arrival-owner claim
    /// has been folded by its resident `Action`. The scan therefore observes
    /// the same FIFO that the parked signal fold will consume.
    pub fn has_pending_process_liveness_barrier(&self) -> bool {
        self.signal_count != 0
            && self.signal_iter().any(|signal| {
                matches!(
                    signal,
                    Signal::GroupLeaderRequest { .. }
                        | Signal::ProcessBooleanQuery { .. }
                        | Signal::ProcessFlagRequest { .. }
                        | Signal::ResetSeqTrace { .. }
                        | Signal::NativeInfoRequest { .. }
                ) || matches!(
                    signal,
                    Signal::ProcessLivenessReply { .. }
                        | Signal::NativeInfoReply { .. }
                        | Signal::ProcessSuspensionReply { .. }
                )
            })
    }

    /// Whether the ingested FIFO owes a primitive Port owner grant.
    ///
    /// A process awaiting its own Port call must still serve this grant.
    /// Scheduler service consumes the original FIFO, including older signals,
    /// without resuming the parked interpreter or bypassing arrival order.
    #[doc(hidden)]
    pub fn has_pending_primitive_port_connect_grant(&self) -> bool {
        self.signal_count != 0
            && self
                .signal_iter()
                .any(|signal| matches!(signal, Signal::PrimitivePortConnectGrant { .. }))
    }

    /// Take only the ordinary reply for one retained hard-load wait.
    /// Fatal and unrelated signals keep their exact relative arrival order.
    pub(crate) fn take_hard_load_liveness_reply(
        &mut self,
        wait: &dreamvm_resources::ProcessLivenessWait,
    ) -> Option<dreamvm_resources::ProcessLivenessReplyFence> {
        let signal_end = self
            .literal_release_continuation_index()
            .unwrap_or(self.entries.len());
        let index = self.entries.iter().enumerate().take(signal_end).find_map(
            |(index, entry)| match entry {
                InboxEntry::Signal(signal) => match &**signal {
                    Signal::ProcessLivenessReply { fence } if fence.matches_wait(wait) => {
                        Some(index)
                    }
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            },
        )?;
        let InboxEntry::Signal(signal) = self.remove_entry(index) else {
            unreachable!("a matching liveness reply retains its signal slot");
        };
        self.signal_count -= 1;
        let Signal::ProcessLivenessReply { fence } = *signal else {
            unreachable!("the selected reply retains its exact wait identity");
        };
        self.debug_assert_signal_floor();
        Some(fence)
    }

    pub(crate) fn has_retained_load_code_check(
        &self,
        module: &erly_symbols::Atom,
        coordinator: &dreamvm_term::Pid,
    ) -> bool {
        let signal_end = self
            .literal_release_continuation_index()
            .unwrap_or(self.entries.len());
        self.entries.iter().take(signal_end).any(|entry| {
            matches!(entry,
                InboxEntry::Signal(signal) if matches!(signal.as_ref(),
            Signal::InternalSystemTask {
                kind: SystemTaskKind::CheckProcessCode { module: requested },
                reply,
            } if requested.atom() == module && reply.destination_pid() == coordinator))
        })
    }

    /// Select only the internal CPC reply owed to a retained load coordinator.
    /// Fatal and relationship signals retain their original relative order.
    pub(crate) fn take_retained_load_code_check(
        &mut self,
        module: &erly_symbols::Atom,
        coordinator: &dreamvm_term::Pid,
    ) -> Option<crate::PreparedResidentSignalDelivery> {
        let signal_end = self
            .literal_release_continuation_index()
            .unwrap_or(self.entries.len());
        let index = self
            .entries
            .iter()
            .take(signal_end)
            .position(|entry| match entry {
                InboxEntry::Signal(signal) => matches!(&**signal,
                Signal::InternalSystemTask {
                    kind: SystemTaskKind::CheckProcessCode { module: requested },
                    reply,
                } if requested.atom() == module && reply.destination_pid() == coordinator),
                InboxEntry::Message { .. } => false,
            })?;
        let InboxEntry::Signal(signal) = self.remove_entry(index) else {
            unreachable!("the retained control request keeps its original slot");
        };
        self.signal_count -= 1;
        let Signal::InternalSystemTask { reply, .. } = *signal else {
            unreachable!("the retained control request keeps its original kind");
        };
        self.debug_assert_signal_floor();
        Some(reply)
    }

    /// Remove the terminal DOWN or all queued persistent CHANGE signals for
    /// this reference. Published messages use the original loaded flush loop.
    pub fn flush_down_signal(&mut self, target_ref: &Ref) {
        self.debug_assert_signal_floor();
        let mut index = self.signal_floor;
        while index < self.entries.len() {
            if matches!(self.entries.get(index), Some(InboxEntry::Signal(signal))
                if matches!(signal.as_ref(), Signal::LiteralReleaseContinuation
                    | Signal::MessageQueueDataConversionContinuation))
            {
                break;
            }
            let (matches, persistent) = match &self.entries[index] {
                InboxEntry::Signal(signal) => match &**signal {
                    Signal::Down { ref_id, .. } => (ref_id == target_ref, false),
                    Signal::TimeOffsetChange { ref_id, .. } => (ref_id == target_ref, true),
                    _ => (false, false),
                },
                InboxEntry::Message { .. } => (false, false),
            };
            if matches {
                self.remove_entry(index);
                self.signal_count -= 1;
                if !persistent {
                    break;
                }
            } else {
                index += 1;
            }
        }
        self.debug_assert_signal_floor();
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

/// Prepared caller replies a queued request hands to owner exit; zero for every
/// signal that carries none. The reply census, the reply order and the commit
/// all read this, so they cannot disagree about which requests are retired.
fn is_selected_signal_front(signal: &Signal, encode_fenced: bool) -> bool {
    !matches!(signal, Signal::DeferredMessage { publication, .. }
        if publication.is_some() || encode_fenced)
}

fn liveness_reply_slots(signal: &Signal) -> usize {
    match signal {
        Signal::GroupLeaderRequest { .. }
        | Signal::ProcessBooleanQuery { .. }
        | Signal::ProcessFlagRequest { .. }
        | Signal::ResetSeqTrace { .. }
        | Signal::NativeInfoRequest { .. }
        | Signal::InternalSystemTask { .. } => 1,
        Signal::ProcessSuspensionRequest { tag_reply, .. } => 1 + usize::from(tag_reply.is_some()),
        _ => 0,
    }
}

#[cfg(test)]
mod migration_tests;
#[cfg(test)]
mod recv_marker_tests;

#[cfg(test)]
mod self_signal_drain_tests;

#[cfg(test)]
mod receive_fetch_tests;

#[cfg(test)]
mod request_cleanup_tests {
    use super::*;

    fn begin_cleanup(inbox: &mut Inbox) -> bool {
        inbox
            .try_reserve_native_request_cleanup_frontier()
            .expect("request cleanup receive storage is admitted");
        inbox.begin_native_request_cleanup()
    }

    fn publish(inbox: &mut Inbox, value: i64, priority: bool) {
        let word = dreamvm_term::execution_word_proof().small(value).unwrap();
        let reservation = inbox
            .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1)
            .unwrap();
        inbox.publish_reserved_messages(reservation, Box::new([word]));
    }

    #[test]
    fn empty_inbox_admits_cleanup_storage_without_consuming_a_marker() {
        let mut inbox = Inbox::new();
        assert!(inbox.recv_markers.is_none());
        inbox
            .try_reserve_native_request_cleanup_frontier()
            .expect("the empty inbox admits its cold cleanup owner");
        let table = inbox.recv_markers.as_ref().unwrap();
        assert!(
            table
                .slots
                .iter()
                .all(|slot| slot.state == RecvMarkerState::Free)
        );
        assert!(table.native_request_cleanup_end.is_none());

        assert!(inbox.begin_native_request_cleanup());
        assert_eq!(
            inbox
                .recv_markers
                .as_ref()
                .unwrap()
                .native_request_cleanup_end,
            Some(0)
        );
        assert!(!inbox.begin_native_request_cleanup());
        inbox.finish_native_request_cleanup();
        assert!(
            inbox
                .recv_markers
                .as_ref()
                .unwrap()
                .native_request_cleanup_end
                .is_none()
        );
    }

    #[test]
    fn cleanup_frontier_does_not_consume_or_limit_required_markers() {
        let mut inbox = Inbox::new();
        for index in 0..RECV_MARKER_BLOCK_SIZE {
            assert!(inbox.reserve_required_recv_marker([index as u32, 0, 0]));
        }
        assert!(
            inbox
                .recv_markers
                .as_ref()
                .unwrap()
                .slots
                .iter()
                .all(|slot| matches!(slot.state, RecvMarkerState::RequiredPending { .. }))
        );

        inbox
            .try_reserve_native_request_cleanup_frontier()
            .expect("the cleanup frontier is independent of all marker slots");
        assert!(begin_cleanup(&mut inbox));
        assert!(
            inbox
                .recv_markers
                .as_ref()
                .unwrap()
                .slots
                .iter()
                .all(|slot| matches!(slot.state, RecvMarkerState::RequiredPending { .. }))
        );
    }

    #[test]
    fn cleanup_does_not_follow_later_ordinary_or_priority_arrivals() {
        let mut inbox = Inbox::new();
        publish(&mut inbox, 1, false);
        assert!(begin_cleanup(&mut inbox));
        publish(&mut inbox, 2, false);
        publish(&mut inbox, 3, true);
        assert!(!begin_cleanup(&mut inbox), "retry retains the first cutoff");
        let mut cursor = inbox.resident_mailbox_await_cursor().unwrap();
        let first = inbox
            .next_native_request_cleanup_candidate(&mut cursor)
            .unwrap()
            .unwrap();
        assert_eq!(first.lane, ResidentReceiveLane::Ordinary);
        assert_eq!(first.index, 0);
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &first)
            .unwrap();
        assert!(
            inbox
                .next_native_request_cleanup_candidate(&mut cursor)
                .unwrap()
                .is_none()
        );
        inbox.finish_native_request_cleanup();
        assert_eq!(
            inbox.message_len(),
            3,
            "scanning never removes unrelated mail"
        );
    }

    #[test]
    fn cleanup_cutoff_follows_removal_and_preserves_the_later_tail() {
        let mut inbox = Inbox::new();
        publish(&mut inbox, 1, false);
        publish(&mut inbox, 2, false);
        begin_cleanup(&mut inbox);
        publish(&mut inbox, 3, false);
        let mut cursor = inbox.resident_mailbox_await_cursor().unwrap();
        inbox.remove_entry(0);
        let remaining = inbox
            .next_native_request_cleanup_candidate(&mut cursor)
            .unwrap()
            .unwrap();
        assert_eq!(remaining.index, 0);
        inbox.remove_entry(0);
        assert!(
            inbox
                .next_native_request_cleanup_candidate(&mut cursor)
                .unwrap()
                .is_none()
        );
        assert_eq!(inbox.message_len(), 1);
    }

    #[test]
    fn cleanup_waits_for_an_accepted_deferred_slot_but_not_a_new_one() {
        let mut inbox = Inbox::new();
        inbox.push_signal(Signal::DeferredMessage {
            id: 1,
            publication: None,
        });
        begin_cleanup(&mut inbox);
        publish(&mut inbox, 2, false);
        assert!(inbox.native_request_cleanup_has_deferred());
        let mut cursor = inbox.resident_mailbox_await_cursor().unwrap();
        assert!(
            inbox
                .next_native_request_cleanup_candidate(&mut cursor)
                .unwrap()
                .is_none()
        );
        let (index, id) = inbox.take_next_deferred_message_signal().unwrap();
        assert_eq!(id, 1);
        inbox.restore_signal_in_place(
            index,
            Signal::DeferredMessage {
                id,
                publication: None,
            },
        );
        assert!(
            inbox.native_request_cleanup_has_deferred(),
            "retry preserves the same accepted slot"
        );
        let (index, _) = inbox.take_next_deferred_message_signal().unwrap();
        inbox.discard_signal_slot(index);
        inbox.push_signal(Signal::DeferredMessage {
            id: 3,
            publication: None,
        });
        assert!(!inbox.native_request_cleanup_has_deferred());
        assert!(
            inbox
                .next_native_request_cleanup_candidate(&mut cursor)
                .unwrap()
                .is_none()
        );
    }
}
