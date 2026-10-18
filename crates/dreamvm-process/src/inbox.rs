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

use std::collections::VecDeque;

use std::num::NonZeroU64;

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use std::sync::{Arc, Condvar, Mutex};

use dreamvm_gc::{
    ProcessRegionFragmentInstallPreparationFailure,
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
    PreparedResidentExitTraceBatch, PreparedResidentMessageBatch, PreparedResidentPortExitReason,
    PreparedResidentSendTraceBatch, PreparedResidentSeqTraceReceiveBatch,
    PreparedResidentSeqTraceSendBatch, PreparedResidentSignalBatch,
    PreparedResidentSystemTaskReplyBatch, PreparedSameOwnerInboxArrival,
    ResidentRootlessStagedFrontPreparation, ResidentStagedFrontPreparation,
    RoutedArrivalOwnerClaim, SameOwnerInboxArrival,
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
pub use publication::{
    DeferredMessagePublicationReservation, InboxMessageInsertionReservation,
    PreparedOwnerLocalAliasSignal, PreparedOwnerLocalDirectMessage,
    PreparedResidentInboxPublication, PreparedResidentSignalPublication,
    PreparedSchedulerResidentInboxPostcommitPublication, PrevalidatedResidentCallTracePublication,
    PrevalidatedResidentExitTracePublication, PrevalidatedResidentInboxPublication,
    PrevalidatedResidentSendTracePublication, PrevalidatedResidentSeqTraceReceivePublication,
    PrevalidatedResidentSeqTraceSendPublication, PrevalidatedResidentSignalPublication,
    PrevalidatedResidentStagedPublication, PrevalidatedResidentSystemTaskReplyPublication,
    ResidentInboxPublicationCreditRejection, ResidentInboxPublicationInstallFailure,
    ResidentInboxPublicationPreparationError, ResidentInboxPublicationRetry,
    ResidentRootlessStagedPublicationPreparationFailure, ResidentSignalFoldPublicationReservation,
    ResidentSignalPublicationPreparationError, ResidentStagedPublicationPreparationFailure,
    SchedulerResidentInboxPostcommitPublication,
};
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
    StagedSystemTaskKind,
};
mod trace_recipes;
#[cfg(test)]
use signal_recipes::PreparedTwoRootSignal;
use trace_recipes::{
    ResidentCallTracePlanPreparationFailure, ResidentCallTracePublicationPreparationFailure,
    ResidentCallTraceShape, ResidentExitTracePlanPreparationFailure,
    ResidentExitTracePublicationPreparationFailure, ResidentSendTracePlanPreparationFailure,
    ResidentSendTracePublicationPreparationFailure, ResidentSeqTraceEventTarget,
    ResidentSeqTraceReceivePlanPreparationFailure,
    ResidentSeqTraceReceivePublicationPreparationFailure,
    ResidentSeqTraceSendPlanPreparationFailure, ResidentSeqTraceSendPublicationPreparationFailure,
    ResidentSystemTaskReplyPlanPreparationFailure,
    ResidentSystemTaskReplyPublicationPreparationFailure, ResidentSystemTaskReplyResult,
    ResidentTraceIdentity,
};
pub use trace_recipes::{
    ResidentCallTraceRecipe, ResidentCallTraceRecipeFailure, ResidentExceptionFromTraceRecipe,
    ResidentExitTraceRecipe, ResidentExitTraceRecipeFailure, ResidentGcTraceInfo,
    ResidentPortScheduleWhere, ResidentRelationshipTraceOperation, ResidentRelationshipTraceTarget,
    ResidentSendTraceOperation, ResidentSendTraceRecipe, ResidentSendTraceRecipeFailure,
    ResidentSendTraceTarget, ResidentSeqTraceReceiveRecipe, ResidentSeqTraceReceiveRecipeFailure,
    ResidentSeqTraceSendReceiver, ResidentSeqTraceSendRecipe, ResidentSeqTraceSendRecipeFailure,
    ResidentSystemTaskReplyRecipe, ResidentSystemTaskReplyRecipeFailure, ResidentTracePortParts,
    ResidentTracePortTarget,
};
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
    },
    /// A typed control signal awaiting the receiver's next drain.
    Signal(Box<Signal>),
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

/// Scalar state of one live sequential-trace token stored beside a mailbox
/// message.
///
/// The arbitrary label is deliberately absent. The owner-scoped heap install
/// fills that label into the publication candidate's second word slot. This
/// metadata cannot manufacture a resident value or inspect an installed word.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceMetadata {
    generation: Option<crate::seq_trace_generation::SeqTraceGenerationStamp>,
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<dreamvm_term::Pid>,
}

/// Exact sequence-token purpose for a scheduler-owned mailbox insertion.
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageTokenPurpose {
    Preserve,
    Reset,
    Install(ResidentSeqTraceMetadata),
}

// OTP's unsigned_val strips the four immediate tag bits. The process
// retains a full Uint counter; only token publication uses make_small's
// signed sixty-bit projection.

pub(crate) const fn seq_trace_counter_from_serial(serial: i64) -> u64 {
    (serial as u64) & ((1_u64 << 60) - 1)
}

pub(crate) const fn seq_trace_serial_from_counter(counter: u64) -> i64 {
    ((counter << 4) as i64) >> 4
}

impl ResidentSeqTraceMetadata {
    /// Scalar token state not yet admitted to a counter generation.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new_unadmitted(
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<dreamvm_term::Pid>,
    ) -> Self {
        Self {
            generation: None,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        }
    }

    pub(crate) fn selected_default(
        generation: crate::SeqTraceGenerationStamp,
        sender: dreamvm_term::Pid,
        last_count: u64,
    ) -> Self {
        Self {
            generation: Some(generation),
            serial_prev: seq_trace_serial_from_counter(last_count),
            serial_curr: 0,
            send: false,
            recv: false,
            print: false,
            timestamp: false,
            monotonic_timestamp: false,
            strict_monotonic_timestamp: false,
            sender: Some(sender),
        }
    }

    /// Read one validated sequential-token flag.
    #[doc(hidden)]
    pub fn selected_flag(&self, flag: crate::SeqTraceFlag) -> bool {
        match flag {
            crate::SeqTraceFlag::Send => self.send,
            crate::SeqTraceFlag::Receive => self.recv,
            crate::SeqTraceFlag::Print => self.print,
            crate::SeqTraceFlag::Timestamp => self.timestamp,
            crate::SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp,
            crate::SeqTraceFlag::StrictMonotonicTimestamp => self.strict_monotonic_timestamp,
        }
    }

    /// Replace one validated flag on an unpublished metadata snapshot.
    #[doc(hidden)]
    pub fn selected_replace_flag(&mut self, flag: crate::SeqTraceFlag, value: bool) {
        match flag {
            crate::SeqTraceFlag::Send => self.send = value,
            crate::SeqTraceFlag::Receive => self.recv = value,
            crate::SeqTraceFlag::Print => self.print = value,
            crate::SeqTraceFlag::Timestamp => self.timestamp = value,
            crate::SeqTraceFlag::MonotonicTimestamp => self.monotonic_timestamp = value,
            crate::SeqTraceFlag::StrictMonotonicTimestamp => {
                self.strict_monotonic_timestamp = value
            }
        }
    }

    /// Preserve every independently selected flag in the whole token tuple.
    #[doc(hidden)]
    pub fn selected_flag_bits(&self) -> i64 {
        (if self.send { 1 } else { 0 })
            | (if self.recv { 2 } else { 0 })
            | (if self.print { 4 } else { 0 })
            | (if self.timestamp { 8 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                16
            } else {
                0
            })
            | (if self.monotonic_timestamp { 32 } else { 0 })
    }

    /// Read the exact signed token serials.
    #[doc(hidden)]
    pub fn selected_serial_pair(&self) -> (i64, i64) {
        (self.serial_prev, self.serial_curr)
    }

    /// Prepare the local child's synthetic reply hop from its inherited serial.
    #[doc(hidden)]
    pub fn selected_spawn_reply(&self, child: dreamvm_term::Pid) -> Self {
        let mut reply = self.clone();
        reply.serial_prev = self.serial_curr;
        reply.serial_curr = seq_trace_serial_from_counter(
            seq_trace_counter_from_serial(self.serial_curr).wrapping_add(1),
        );
        reply.sender = Some(child);
        reply
    }

    /// Join an immutable detached label to this exact stamped snapshot.
    #[doc(hidden)]
    pub fn with_owned_label(self, label: OwnedTerm) -> OwnedSeqTraceToken {
        OwnedSeqTraceToken::new(label, self)
    }

    /// Replace the direct call's validated signed sixty-bit serials.
    #[doc(hidden)]
    pub fn selected_replace_serial(&mut self, previous: i64, current: i64) {
        self.serial_prev = previous;
        self.serial_curr = current;
    }

    /// Read the token sender, using the exact current owner for a fresh token.
    #[doc(hidden)]
    pub fn selected_sender(&self, owner: &dreamvm_term::Pid) -> dreamvm_term::Pid {
        self.sender.clone().unwrap_or_else(|| owner.clone())
    }

    pub(crate) fn generation_stamp(
        &self,
    ) -> Option<crate::seq_trace_generation::SeqTraceGenerationStamp> {
        self.generation.clone()
    }

    /// Whether these token fields belong to the VM's active reset generation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.generation
            .as_ref()
            .is_none_or(|stamp| stamp.is_current())
    }

    fn admit_destination(&mut self, service: &crate::SeqTraceResetGeneration) {
        match &self.generation {
            None => self.generation = Some(service.stamp()),
            Some(stamp) if stamp.belongs_to(service) => {}
            Some(_) => self.generation = Some(service.invalid_stamp()),
        }
    }

    pub(crate) fn snapshot(token: &ResidentSeqTraceToken) -> Self {
        let Self {
            generation,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = &token.metadata;
        Self {
            generation: generation.clone(),
            serial_prev: *serial_prev,
            serial_curr: *serial_curr,
            send: *send,
            recv: *recv,
            print: *print,
            timestamp: *timestamp,
            monotonic_timestamp: *monotonic_timestamp,
            strict_monotonic_timestamp: *strict_monotonic_timestamp,
            sender: sender.clone(),
        }
    }

    pub(crate) fn retain_scalar_contract(&self) {
        let Self {
            generation,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = self;
        let _: &Option<crate::seq_trace_generation::SeqTraceGenerationStamp> = generation;
        let _: &i64 = serial_prev;
        let _: &i64 = serial_curr;
        let _: &bool = send;
        let _: &bool = recv;
        let _: &bool = print;
        let _: &bool = timestamp;
        let _: &bool = monotonic_timestamp;
        let _: &bool = strict_monotonic_timestamp;
        let _: &Option<dreamvm_term::Pid> = sender;
    }

    /// Serial installed in the receiver's process-local trace counters.
    pub(crate) const fn arriving_serial(&self) -> u64 {
        seq_trace_counter_from_serial(self.serial_curr)
    }

    fn into_wire_parts(self, owner: dreamvm_term::Pid) -> (i64, i64, dreamvm_term::Pid, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (
            flags,
            self.serial_curr,
            self.sender.unwrap_or(owner),
            self.serial_prev,
        )
    }

    fn into_receive_event_parts(self) -> (i64, i64, Option<dreamvm_term::Pid>, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (flags, self.serial_curr, self.sender, self.serial_prev)
    }

    pub(crate) fn selected_introspect_parts(
        &self,
        owner: dreamvm_term::Pid,
    ) -> (i64, i64, dreamvm_term::Pid, i64) {
        let ts_bits = (if self.timestamp { 0x08 } else { 0 })
            | (if self.strict_monotonic_timestamp {
                0x10
            } else {
                0
            })
            | (if self.monotonic_timestamp { 0x20 } else { 0 });
        let flags = (if self.send { 0x01 } else { 0 })
            | (if self.recv { 0x02 } else { 0 })
            | (if self.print { 0x04 } else { 0 })
            | ts_bits;
        (
            flags,
            self.serial_curr,
            self.sender.clone().unwrap_or(owner),
            self.serial_prev,
        )
    }
}

/// Move-only selected sequential-trace token awaiting wire conversion.
///
/// The arbitrary label remains an owned term. Distribution consumes it beside
/// these scalar fields and builds the canonical five-tuple at the connection;
/// no source resident tuple or legacy term is manufactured.
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedSeqTraceToken {
    label: OwnedTerm,
    metadata: ResidentSeqTraceMetadata,
}

impl OwnedSeqTraceToken {
    /// Whether the token belongs to its VM's active reset generation.
    #[doc(hidden)]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.metadata.is_current()
    }

    /// Retain the exact scalar stamp for a derived sequential event.
    #[doc(hidden)]
    pub fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.metadata.generation_stamp()
    }

    pub(crate) fn new(label: OwnedTerm, metadata: ResidentSeqTraceMetadata) -> Self {
        Self { label, metadata }
    }

    /// Build a deterministic selected wire token for cross-crate fixtures.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn fixture(
        label: OwnedTerm,
        serial_prev: i64,
        serial_curr: i64,
        sender: Option<dreamvm_term::Pid>,
        send: bool,
    ) -> Self {
        Self {
            label,
            metadata: ResidentSeqTraceMetadata {
                generation: None,
                serial_prev,
                serial_curr,
                sender,
                send,
                recv: false,
                print: false,
                timestamp: false,
                monotonic_timestamp: false,
                strict_monotonic_timestamp: false,
            },
        }
    }

    /// Consume the exact wire roles without exposing the owned label graph.
    #[doc(hidden)]
    pub fn into_wire_parts(
        self,
        owner: dreamvm_term::Pid,
    ) -> (OwnedTerm, i64, i64, dreamvm_term::Pid, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_wire_parts(owner);
        (label, flags, serial, sender, last_count)
    }

    /// Consume the exact local receive-event roles.
    ///
    /// Unlike the distribution wire form, a missing sender stays absent so
    /// the destination builder can emit OTP's `undefined` atom.
    #[doc(hidden)]
    pub fn into_receive_event_parts(self) -> (OwnedTerm, i64, i64, Option<dreamvm_term::Pid>, i64) {
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_receive_event_parts();
        (label, flags, serial, sender, last_count)
    }

    /// Consume the exact local SEND-event roles.
    ///
    /// A token prepared by the sender always carries that sender identity.
    /// Absence is returned explicitly so the provider can fail closed rather
    /// than inventing an ambient process owner.
    #[doc(hidden)]
    pub fn try_into_send_event_parts(
        self,
    ) -> Result<(OwnedTerm, i64, i64, dreamvm_term::Pid, i64), Self> {
        if self.metadata.sender.is_none() {
            return Err(self);
        }
        let Self { label, metadata } = self;
        let (flags, serial, sender, last_count) = metadata.into_receive_event_parts();
        Ok((
            label,
            flags,
            serial,
            sender.expect("the selected SEND token retained its sender"),
            last_count,
        ))
    }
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
            Some(OwnedSeqTraceToken { label, metadata }) => {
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
        let trace = token.map(|OwnedSeqTraceToken { label, metadata }| {
            roots.push(label);
            metadata
        });
        ResidentSignalPublicationRecipe {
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
            Some(OwnedSeqTraceToken { label, metadata }) => {
                roots.push(label);
                ResidentStagedSeqTrace::Live(metadata)
            }
        };
        ResidentSignalPublicationRecipe {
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
            metadata: ResidentSeqTraceMetadata::snapshot(self),
        };
        prepared.advance_for_send(sender, clock, lastcnt);
        prepared
    }

    pub(crate) fn advance_for_send(&mut self, sender: dreamvm_term::Pid, clock: u64, lastcnt: u64) {
        self.metadata.serial_curr = seq_trace_serial_from_counter(clock);
        self.metadata.serial_prev = seq_trace_serial_from_counter(lastcnt);
        self.metadata.sender = Some(sender);
    }

    pub(crate) fn fanout_parts(&self) -> (ExecutionWord, ResidentSeqTraceMetadata) {
        (self.label, ResidentSeqTraceMetadata::snapshot(self))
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
/// complete coordinate before changing a cursor or entry.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentReceiveCandidate {
    lane: ResidentReceiveLane,
    index: usize,
    generation: core::num::NonZeroU64,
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

    fn live_label(&self) -> Option<ExecutionWord> {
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
                .then(|| (token.label, ResidentSeqTraceMetadata::snapshot(token))),
            Self::MonitorDown(message) => message.token().live_trace_parts(),
        }
    }

    fn live_label_mut(&mut self) -> Option<&mut ExecutionWord> {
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
}

#[derive(Debug)]
enum ResidentStagedMessageSource {
    Owned(Vec<dreamvm_term::OwnedTerm>),
    SameOwner(SameOwnerInboxArrival),
}

#[derive(Debug)]
pub(crate) enum ResidentStagedSeqTrace {
    Preserve,
    Reset,
    Live(ResidentSeqTraceMetadata),
}

impl ResidentStagedMessage {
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

    /// Retain one selected timer payload for ordinary mailbox publication.
    ///
    /// Timer delivery preserves the destination process's current sequential
    /// trace token. The returned recipe therefore owns exactly one canonical
    /// payload and carries no sender-side label or token mutation.
    #[doc(hidden)]
    pub fn try_from_selected_timer_payload(
        payload: dreamvm_term::OwnedTerm,
    ) -> Result<Self, dreamvm_term::OwnedTerm> {
        Self::try_from_selected_system_payload(
            payload,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                "clock_service",
            )),
        )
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
        })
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
pub struct InboxFragmentRootAuthority {
    _private: (),
}

impl InboxFragmentRootAuthority {
    /// Retain the exhaustive inbox proof through collection.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

// ---------------------------------------------------------------------------
// ArrivalIngress and the default staging producer (ADR 0022, ADR 0043)
// ---------------------------------------------------------------------------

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
    /// At a receive boundary the drain has already removed every signal entry
    /// (drain-before-scan), so `entries` is a pure message queue there and this
    /// index addresses messages directly -- identical to the prior
    /// `Mailbox::save_ptr`. The scan helpers nonetheless skip any signal entry
    /// defensively, so the pointer stays correct even when a signal is present
    /// (e.g. a native process inspecting its inbox before draining).
    ///
    /// Invariant: `save_ptr <= entries.len()`.
    save_ptr: usize,

    /// Selected scan cursor for the independent priority-message lane.
    priority_save_ptr: usize,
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
    /// Nonrepeating receive-coordinate generation advanced by removals.
    ///
    /// Independent mailbox-await cursors and bounded native detaches retain
    /// physical indices outside the inbox's save-pointer adjustment. A
    /// committed removal conservatively invalidates those coordinates,
    /// including non-converting signals settled through `discard_signal_slot`.
    /// Reversible signal withdrawals leave this unchanged until settlement.
    removals: u64,
}

impl Inbox {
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

            message_counts: InboxMessageCounts::default(),
            signal_count: 0,
            signal_floor: 0,
            removals: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn native_receive_snapshot_for_test(
        &self,
    ) -> impl Copy + std::fmt::Debug + Eq + use<> {
        self.publication_snapshot()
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
            sink(*signal);
            self.signal_count -= 1;
            if index < self.save_ptr {
                self.save_ptr -= 1;
            }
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
                removed
            }
            ResidentReceiveLane::Ordinary => {
                let removed = self
                    .entries
                    .remove(candidate.index)
                    .expect("the prepared ordinary await candidate remains installed");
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
                removed
            }
        };
        self.bump_receive_generation()
            .expect("a prepared mailbox-await generation remains advanceable");
        let InboxEntry::Message { token, .. } = removed else {
            unreachable!("the committed mailbox-await candidate remains a message")
        };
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
        let generation = self.receive_generation()?;
        let (lane, index, entry) = if self.priority_save_ptr < self.priority_messages.len() {
            let index = self.priority_save_ptr;
            (
                ResidentReceiveLane::Priority,
                index,
                self.priority_messages
                    .get(index)
                    .expect("the selected priority receive candidate remains in bounds"),
            )
        } else {
            let Some(index) = self.first_message_index_from(self.save_ptr) else {
                return Ok(None);
            };
            (
                ResidentReceiveLane::Ordinary,
                index,
                self.entries
                    .get(index)
                    .expect("the selected ordinary receive candidate remains in bounds"),
            )
        };
        let InboxEntry::Message { term, .. } = entry else {
            unreachable!("a selected receive coordinate identifies one message")
        };
        *target = *term;
        Ok(Some(ResidentReceiveCandidate {
            lane,
            index,
            generation,
        }))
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
        };
        self.validate_resident_receive_candidate(&candidate)?;
        Ok(Some(candidate))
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
                removed
            }
            ResidentReceiveLane::Ordinary => self
                .entries
                .remove(candidate.index)
                .expect("the prevalidated ordinary candidate remains installed"),
        };
        if let InboxEntry::Message { token, .. } = &removed
            && matches!(candidate.lane, ResidentReceiveLane::Ordinary)
        {
            self.remove_message_counts(1, message_gc_root_count(token));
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
        let InboxEntry::Message { token, .. } = removed else {
            unreachable!("the committed receive candidate remains a message")
        };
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

    /// Monotone removal generation since this inbox was created. An independent
    /// mailbox-await snapshots this so a removal below its watermark forces a
    /// conservative full re-scan.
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
        mut visit: impl FnMut(InboxRootKind, &'roots mut ExecutionWord),
    ) -> InboxFragmentRootAuthority {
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
            message_counts,
            signal_count,
            signal_floor,
            removals,
        } = self;
        let _: &mut Option<crate::SeqTraceResetGeneration> = seq_trace_generation;
        let _: &mut InboxPublicationIdentity = publication_identity;
        let _: &mut VecDeque<InboxEntry> = entries;
        let _: &mut VecDeque<InboxEntry> = priority_messages;
        let _: &mut usize = save_ptr;
        let _: &mut usize = priority_save_ptr;
        let _: &mut InboxMessageCounts = message_counts;
        let _: &mut usize = signal_count;
        let _: &mut usize = signal_floor;
        let _: &mut u64 = removals;
        let _: fn(&Signal) = Signal::assert_detached_root_contract;
        let mut visited_roots = 0usize;
        let mut pending_roots = 0usize;
        for slot in same_owner_arrivals {
            if let Some(payload) = &mut slot.payload {
                visit(InboxRootKind::Message, payload);
                visited_roots += 1;
                pending_roots += 1;
            }
        }
        for entry in priority_messages.iter_mut().chain(entries.iter_mut()) {
            match entry {
                InboxEntry::Message { term, token, .. } => {
                    visit(InboxRootKind::Message, term);
                    visited_roots += 1;
                    if let Some(label) = token.live_label_mut() {
                        visit(InboxRootKind::SeqTraceLabel, label);
                        visited_roots += 1;
                    }
                }
                InboxEntry::Signal(signal) => {
                    signal.visit_execution_roots_mut(|kind, slot| {
                        visit(inbox_signal_root_kind(kind), slot);
                        visited_roots += 1;
                    });
                }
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
        InboxFragmentRootAuthority { _private: () }
    }

    /// Whether a delivered selected monitor `DOWN` remains in either mailbox
    /// lane for this exact reference.
    pub(crate) fn has_delivered_monitor_down(&self, monitor_ref: &Ref) -> bool {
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
    pub(crate) fn remove_delivered_monitor_down(&mut self, monitor_ref: &Ref) -> bool {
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
            let InboxEntry::Message { token, .. } = removed else {
                unreachable!("the matching priority DOWN remains a message")
            };
            self.remove_message_counts(1, message_gc_root_count(&token));
            self.bump_receive_generation()
                .expect("resident inbox receive generation exhausted");
            self.priority_save_ptr = 0;
            self.save_ptr = 0;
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
                let InboxEntry::Message { token, .. } = entry else {
                    unreachable!("the selected priority lane contains only messages")
                };
                self.remove_message_counts(1, message_gc_root_count(&token));
                removed += 1;
            } else {
                prepared.priority_kept.push_back(entry);
            }
        }

        let mut first_signal = None;
        for (entry, remove) in std::mem::take(&mut self.entries)
            .into_iter()
            .zip(prepared.ordinary_remove)
        {
            if remove {
                let InboxEntry::Message { token, .. } = entry else {
                    unreachable!("a selected flush never removes a signal")
                };
                self.remove_message_counts(1, message_gc_root_count(&token));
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
        self.entries.push_back(InboxEntry::Signal(Box::new(signal)));
        self.signal_count += 1;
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

        if let InboxEntry::Message { token, .. } = &entry {
            self.remove_message_counts(1, message_gc_root_count(token));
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

        entry
    }

    /// Constant-time bound check for [`Self::signal_floor`]. The mixed mutation
    /// law reconciles the signal-free prefix. Rewalking that entire prefix on
    /// each scanner would make debug execution quadratic in mailbox size.
    #[inline]
    fn debug_assert_signal_floor(&self) {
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
    pub fn next_signal(&mut self) -> Option<Signal> {
        if self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let i = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        // Everything before `i` is messages; the removal shifts nothing below
        // it, so `i` is the new floor (remove_entry's `i < floor` adjust does
        // not fire -- floor <= i).
        self.signal_floor = i;
        match self.remove_entry(i) {
            InboxEntry::Signal(sig) => {
                self.signal_count -= 1;
                Some(*sig)
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// Pop the next high-priority signal (a direct kill), if any.
    ///
    /// Consume kill only when it is the next signal. Earlier relationship
    /// effects retain their arrival order. The ordinary removal adjusts the
    /// receive position; kill never converts to a mailbox message.
    pub fn pop_high_prio_signal(&mut self) -> Option<Signal> {
        if self.has_high_priority_signal() {
            self.next_signal()
        } else {
            None
        }
    }

    /// Whether the next queued signal is a direct kill.
    #[doc(hidden)]
    pub fn has_high_priority_signal(&self) -> bool {
        self.signal_iter().next().is_some_and(is_high_priority)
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
                Signal::SystemTask { .. } | Signal::InternalSystemTask { .. }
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
    pub fn take_next_queued_signal(&mut self) -> Option<(usize, Signal)> {
        if self.signal_count == 0 {
            // No signal can be found in the arrival queue.
            return None;
        }
        self.debug_assert_signal_floor();
        let i = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        // `i` becomes the new floor: the prefix stays signal-free after the
        // plain remove (which shifts only entries AFTER `i`). The in-place
        // conversion that usually follows advances it one further past the
        // message it inserts.
        self.signal_floor = i;
        match self.entries.remove(i).expect("index in-bounds") {
            InboxEntry::Signal(sig) => {
                self.signal_count -= 1;
                Some((i, *sig))
            }
            InboxEntry::Message { .. } => unreachable!("position matched a Signal"),
        }
    }

    /// The first signal at or after `signal_floor`, ignoring the priority lane.
    fn first_signal_from_floor(&self) -> Option<&Signal> {
        self.entries
            .iter()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(&**signal),
                InboxEntry::Message { .. } => None,
            })
    }

    /// The next drainable ordinary signal. A direct kill ahead of it, or an
    /// empty signal queue, yields `None`.
    fn front_signal(&self) -> Option<&Signal> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.first_signal_from_floor()
    }

    fn front_signal_mut(&mut self) -> Option<&mut Signal> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.entries
            .iter_mut()
            .skip(self.signal_floor)
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(signal.as_mut()),
                InboxEntry::Message { .. } => None,
            })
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
    pub fn next_signal_is_selected_introspect_request(&self) -> bool {
        matches!(self.front_signal(), Some(Signal::IntrospectRequest { .. }))
    }

    /// Inspect only the original front signal before reserving its mutation.
    #[doc(hidden)]
    pub fn next_signal_process_flag_depth(&self) -> Option<Option<usize>> {
        match self.first_signal_from_floor()? {
            Signal::ProcessFlagRequest { save_calls, .. } => Some(*save_calls),
            _ => None,
        }
    }

    /// Whether the next serviceable signal requires the actor's MAIN boundary.
    /// The request and its immutable source remain at the original arrival seat.
    #[doc(hidden)]
    pub fn next_signal_is_selected_trace_change(&self) -> bool {
        matches!(
            self.front_signal(),
            Some(Signal::SelectedTraceChange { .. })
        )
    }

    fn next_selected_trace_change_mut(&mut self) -> Option<&mut crate::SelectedTraceChangeRequest> {
        match self.front_signal_mut()? {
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
    pub fn take_selected_trace_change_home_source(&mut self) -> Option<(usize, Box<Signal>)> {
        if !self.next_signal_is_selected_trace_change() {
            return None;
        }
        let index = (self.signal_floor..self.entries.len())
            .find(|&index| matches!(self.entries[index], InboxEntry::Signal(_)))?;
        self.signal_floor = index;
        let InboxEntry::Signal(source) = self.entries.remove(index).expect("exact front arrival")
        else {
            unreachable!("qualified trace request is the original signal");
        };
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
    ) -> Option<(
        dreamvm_error::YieldingTrace4Request,
        Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        Option<Box<crate::SelectedTraceChangeProbe>>,
    )> {
        let request = self.next_selected_trace_change_mut()?;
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
        probe: Option<Box<crate::SelectedTraceChangeProbe>>,
    ) {
        let request = self
            .next_selected_trace_change_mut()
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
    pub fn take_next_selected_introspect_request(&mut self) -> Option<crate::PendingIntrospect> {
        if !self.next_signal_is_selected_introspect_request() {
            return None;
        }
        let (index, signal) = self
            .take_next_queued_signal()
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
    pub fn next_signal_is_selected_internal_system_task(&self) -> bool {
        matches!(self.front_signal(), Some(Signal::InternalSystemTask { .. }))
    }

    /// Describe the next selected incoming-monitor storage requirement.
    ///
    /// The signal remains in its exact arrival slot while the process reserves
    /// cold target-side monitor state. A direct kill at the front keeps precedence and
    /// therefore makes this probe return `None`.
    #[must_use]
    #[doc(hidden)]
    pub fn next_signal_selected_monitor_has_registered_name(&self) -> Option<bool> {
        match self.front_signal()? {
            Signal::Monitor {
                registered_name, ..
            } => Some(registered_name.is_some()),
            _ => None,
        }
    }

    /// Snapshot the next link identity and inherited sessions without consuming it.
    #[doc(hidden)]
    pub fn next_signal_selected_link_source(
        &self,
    ) -> Result<
        Option<(
            dreamvm_term::Pid,
            Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
        )>,
        dreamvm_trace::registry::SelectedTraceePublicationRejection,
    > {
        match self.front_signal() {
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
    pub fn next_signal_selected_unlink_source(&self) -> Option<(dreamvm_term::Pid, u64)> {
        match self.front_signal()? {
            Signal::Unlink { from, id } => Some((from.clone(), *id)),
            _ => None,
        }
    }

    /// Whether the next ordinary signal needs the selected owner signal fold.
    ///
    /// The signal stays in place. A direct kill remains ahead of this lane and
    /// therefore prevents admission until the owner has applied it.
    #[must_use]
    pub(crate) fn next_signal_is_resident_fold_candidate(&self) -> bool {
        matches!(
            self.front_signal(),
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
    pub(crate) fn next_resident_signal_fold_placeholder(&self) -> Option<core::num::NonZeroU64> {
        match self.front_signal()? {
            Signal::ResidentSignalFold { generation } => Some(*generation),
            _ => None,
        }
    }

    /// Move the next preclassified signal into its process-owned holder.
    ///
    /// The rootless marker replaces the signal inside the existing box, so
    /// this transfer allocates nothing and leaves all queue counters and
    /// physical positions unchanged.
    pub(crate) fn install_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Option<Signal> {
        if !self.next_signal_is_resident_fold_candidate() {
            return None;
        }
        let signal = self
            .front_signal_mut()
            .expect("the immutable fold probe retains the first ordinary signal");
        Some(std::mem::replace(
            signal,
            Signal::ResidentSignalFold { generation },
        ))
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
        #[cfg(not(feature = "signal-fold-floor"))]
        let mut entries = self.entries.iter_mut();
        #[cfg(feature = "signal-fold-floor")]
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
        Ok(())
    }

    /// Consume the preclassified internal task after holder reservation.
    #[doc(hidden)]
    pub fn take_next_selected_internal_system_task(
        &mut self,
    ) -> Option<(SystemTaskKind, crate::PreparedResidentSignalDelivery)> {
        if !self.next_signal_is_selected_internal_system_task() {
            return None;
        }
        let (index, signal) = self
            .take_next_queued_signal()
            .expect("the internal system-task probe retains its exact signal slot");
        let Signal::InternalSystemTask { kind, reply } = signal else {
            unreachable!("the internal system-task probe retains its exact variant")
        };
        self.discard_signal_slot(index);
        Some((kind, reply))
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
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let index = (self.signal_floor..self.entries.len())
            .find(|&i| matches!(self.entries[i], InboxEntry::Signal(_)))?;
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("position matched a Signal")
        };
        let Signal::DeferredMessage { id } = signal.as_ref() else {
            return None;
        };
        let id = *id;
        self.signal_floor = index;
        let InboxEntry::Signal(_) = self.entries.remove(index).expect("index in-bounds") else {
            unreachable!("position matched a Signal")
        };
        self.signal_count -= 1;
        Some((index, id))
    }

    /// Restore a signal that yielded while being handled to the exact slot it
    /// occupied before [`Self::take_next_queued_signal`] removed it.
    pub fn restore_signal_in_place(&mut self, index: usize, signal: Signal) {
        self.entries
            .insert(index, InboxEntry::Signal(Box::new(signal)));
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

    /// Iterate signals in original arrival order. Read-only; does not consume.
    pub fn signal_iter(&self) -> impl Iterator<Item = &Signal> {
        let entries = self.entries.iter();
        entries
            .skip(if self.signal_count == 0 {
                self.entries.len()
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
        let index = self
            .entries
            .iter()
            .enumerate()
            .find_map(|(index, entry)| match entry {
                InboxEntry::Signal(signal) => match &**signal {
                    Signal::ProcessLivenessReply { fence } if fence.matches_wait(wait) => {
                        Some(index)
                    }
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            })?;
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
        self.signal_iter().any(|signal| {
            matches!(signal,
            Signal::InternalSystemTask {
                kind: SystemTaskKind::CheckProcessCode { module: requested },
                reply,
            } if requested.atom() == module && reply.destination_pid() == coordinator)
        })
    }

    /// Select only the internal CPC reply owed to a retained load coordinator.
    /// Fatal and relationship signals retain their original relative order.
    pub(crate) fn take_retained_load_code_check(
        &mut self,
        module: &erly_symbols::Atom,
        coordinator: &dreamvm_term::Pid,
    ) -> Option<crate::PreparedResidentSignalDelivery> {
        let index = self.entries.iter().position(|entry| match entry {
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
mod migration_tests {
    use super::*;
    use crate::live_set::PublicationPhase;

    #[test]
    fn same_owner_arrival_preparation_retains_invisible_roots_and_rejects_stale_slots() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (first, first_batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("the original root slot and queue batch preadmit together");
        assert_eq!(inbox.message_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        let mut roots = 0;
        inbox
            .visit_roots_mut(|kind, word| {
                assert_eq!(kind, InboxRootKind::Message);
                assert_eq!(*word, proof.nil());
                roots += 1;
            })
            .retain();
        assert_eq!(roots, 1);
        assert!(inbox.prepare_same_owner_arrival_install(&first).is_some());
        assert!(inbox.cancel_same_owner_arrival(&first));
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        drop(first_batch);

        let (next, next_batch) = inbox
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("the original vacant slot can be reused");
        assert_eq!(first.slot, next.slot);
        assert_ne!(first.generation, next.generation);
        assert!(inbox.prepare_same_owner_arrival_install(&first).is_none());
        assert!(!inbox.cancel_same_owner_arrival(&first));

        let mut foreign = Inbox::new();
        let (foreign_first, foreign_first_batch) = foreign
            .prepare_same_owner_arrival(proof.nil(), false, from.clone())
            .expect("another Inbox admits its own root slot");
        assert!(foreign.cancel_same_owner_arrival(&foreign_first));
        drop(foreign_first_batch);
        let (foreign_id, foreign_batch) = foreign
            .prepare_same_owner_arrival(proof.nil(), false, from)
            .expect("the foreign Inbox reuses its own root slot");
        assert_eq!(next.slot, foreign_id.slot);
        assert_eq!(next.generation, foreign_id.generation);
        assert!(foreign.prepare_same_owner_arrival_install(&next).is_none());
        assert!(!foreign.cancel_same_owner_arrival(&next));
        assert!(
            inbox
                .prepare_same_owner_arrival_install(&foreign_id)
                .is_none()
        );
        assert!(inbox.cancel_same_owner_arrival(&next));
        assert!(foreign.cancel_same_owner_arrival(&foreign_id));
        drop((next_batch, foreign_batch));
    }

    #[test]
    fn owner_local_same_owner_arrival_prepares_its_final_fifo_batch_first() {
        let proof = dreamvm_term::execution_word_proof();
        let from =
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
        let mut inbox = Inbox::new();
        let (arrival, mut batch) = inbox
            .prepare_owner_local_same_owner_arrival(proof.nil(), true, from)
            .expect("the queue slot and final owner-local batch are admitted together");

        assert_eq!(inbox.message_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        assert_eq!(batch.batch.len(), 1);
        assert_eq!(
            (
                batch.messages,
                batch.signals,
                batch.high_priority_signals,
                batch.system_task_requests,
            ),
            (1, 0, 0, 0)
        );
        let StagedEntry::ResidentMessage(message) = batch
            .batch
            .pop_prepared()
            .expect("the final FIFO batch retains its one message")
        else {
            panic!("the owner-local FIFO batch contains a user message");
        };
        assert!(batch.batch.is_empty());
        assert!(matches!(
            message.source,
            ResidentStagedMessageSource::SameOwner(ref queued)
                if queued.slot == arrival.slot
                    && queued.generation == arrival.generation
                    && std::sync::Weak::ptr_eq(&queued.inbox, &arrival.inbox)
        ));
        assert!(matches!(message.token, ResidentStagedSeqTrace::Reset));
        assert!(message.priority);
        assert!(inbox.cancel_same_owner_arrival(&arrival));
        assert_eq!(inbox.resident_root_counts(), (0, 0));
    }

    #[test]
    fn selected_system_payload_preserves_the_destination_sequence_token() {
        let message = ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("sigterm")),
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        )
        .expect("one selected system payload reserves its exact role");

        assert!(matches!(message.token, ResidentStagedSeqTrace::Preserve));
        assert!(
            matches!(message.source, ResidentStagedMessageSource::Owned(ref roles) if roles.len() == 1)
        );
        assert!(!message.priority);
    }

    fn owned_cohort(terms: Vec<OwnedTerm>) -> OwnedTermCohort {
        let mut storage =
            OwnedTermCohort::reserve_exact_storage(terms.len()).expect("fixture cohort storage");
        storage.extend(terms);
        OwnedTermCohort::from_preallocated(storage).expect("fixture roles share portable backing")
    }

    fn trace_metadata() -> ResidentSeqTraceMetadata {
        ResidentSeqTraceMetadata {
            generation: None,
            serial_prev: 17,
            serial_curr: 18,
            sender: None,
            send: true,
            recv: false,
            print: false,
            timestamp: false,
            monotonic_timestamp: false,
            strict_monotonic_timestamp: false,
        }
    }

    fn link_signal(from: dreamvm_term::Pid) -> Signal {
        Signal::link(from)
    }

    fn arrival_route_fixture() -> (
        Arc<crate::PidDirectory>,
        Arc<ArrivalIngress>,
        crate::ResolvedPidRoute,
    ) {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let directory = crate::PidDirectory::new(domain, Arc::new(crate::PidGenerator::new()), 1);
        directory.enable_inbox_routes();
        let mut reservation = directory.reserve_fresh().expect("one fixture PID");
        let target = reservation.pid().clone();
        reservation
            .prepare_publication(Some(0), PublicationPhase::Active)
            .expect("one routed fixture publication");
        reservation.publish();
        let route = directory
            .resolve_route(&target)
            .expect("the active fixture route resolves");
        let ingress = route
            .open_arrival_ingress()
            .expect("the exact fixture route opens one ingress");
        (directory, ingress, route)
    }

    fn owner_local_identity_batch(from: dreamvm_term::Pid) -> PreparedOwnerLocalArrivalBatch {
        let prepared = PreparedResidentSignalBatch::try_identity(link_signal(from))
            .expect("one owner-local identity signal prepares");
        let high_priority = usize::from(prepared.is_high_priority());
        let system_task = usize::from(prepared.is_system_task_request());
        let batch = prepared
            .try_into_batch()
            .unwrap_or_else(|_| panic!("one prepared local signal retains its exact slot"));
        PreparedOwnerLocalArrivalBatch::from_batch(batch, 0, 1, high_priority, system_task)
    }

    #[test]
    fn owner_local_arrival_revalidates_target_and_coalesces_fifo_batches() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = domain.mint_pid(61, 0).expect("target fixture pid");
        let stale_target = domain.mint_pid(62, 0).expect("stale target fixture pid");
        let first = domain.mint_pid(63, 0).expect("first source fixture pid");
        let second = domain.mint_pid(64, 0).expect("second source fixture pid");

        let first_batch = owner_local_identity_batch(first.clone());
        FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
        let first_batch = match ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch) {
            Err(batch) => batch,
            Ok(_) => panic!("claim storage refusal must return the original unaccepted batch"),
        };
        assert!(
            !FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get),
            "the single reservation refusal was consumed"
        );
        let mut owner = ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch)
            .unwrap_or_else(|_| panic!("retry admits the same original owner-local batch"));
        assert_eq!(
            (owner.pending_message_len(), owner.pending_signal_len()),
            (0, 1)
        );
        owner.inspect_state(|state| {
            assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
            assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
        });

        let second_batch = owner
            .append_owner_local(&stale_target, owner_local_identity_batch(second.clone()))
            .expect_err("a stale target cannot mutate the local holder");
        owner.inspect_state(|state| {
            assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
        });
        if owner.append_owner_local(&target, second_batch).is_err() {
            panic!("the exact target coalesces behind the first batch");
        }
        assert_eq!(
            (owner.pending_message_len(), owner.pending_signal_len()),
            (0, 2)
        );

        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain
                .claim_front()
                .expect("the next local FIFO front remains");
            let entry = front
                .entry
                .take()
                .expect("the local front retains its source");
            assert_eq!(staged_identity_pid(entry), expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
    }

    #[test]
    fn owner_transfer_preserves_posted_notice_and_fifo_during_movement() {
        let (directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(81, 0).unwrap();
        let second = domain.mint_pid(82, 0).unwrap();
        let wake = ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(first.clone())).unwrap(),
            )
            .unwrap_or_else(|_| panic!("open ingress"))
            .commit()
            .unwrap();
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .unwrap();
        let fence = ingress.prepare_owner_transfer(None).unwrap();
        let (refusal, fence) = match directory.begin_owner_migration(route.clone(), 0, fence) {
            Err(refusal) => refusal,
            Ok(_) => panic!("same-home refusal returns the unchanged source fence"),
        };
        assert_eq!(refusal, crate::PidMigrationError::SameDestination);
        let mut migration = directory
            .begin_owner_migration(route.clone(), 1, fence)
            .unwrap_or_else(|_| panic!("exact fenced source"));
        let notice = notice
            .into_owner_claim_recover()
            .err()
            .expect("movement returns the original posted notice");
        assert!(
            ingress
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(second.clone())).unwrap(),
                )
                .unwrap_or_else(|_| panic!("producers remain admitted while moving"))
                .commit()
                .is_none()
        );
        migration.prepare_activation().unwrap().publish();
        migration.finish_arrival_transfer(None).unwrap();
        let current = directory.resolve_route(route.key().pid()).unwrap();
        let notice = notice
            .restamp(current)
            .unwrap_or_else(|_| panic!("same canonical ingress"));
        let owner = notice
            .into_owner_claim_recover()
            .unwrap_or_else(|_| panic!("published owner"));
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain.claim_front().unwrap();
            let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation()
            else {
                panic!("original link source");
            };
            assert_eq!(from, expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
        let state = ingress.staged.lock().unwrap();
        assert_eq!(
            (state.accepted, state.observed, state.retained_len()),
            (2, 2, 0)
        );
    }

    #[test]
    fn owner_transfer_requires_exact_claim_and_restamps_source_rollback() {
        let (directory, ingress, route) = arrival_route_fixture();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(83, 0)
            .unwrap();
        let wake = ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(from)).unwrap(),
            )
            .unwrap_or_else(|_| panic!("open ingress"))
            .commit()
            .unwrap();
        let mut owner: ArrivalOwnerClaim = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .unwrap()
            .into();
        assert!(ingress.prepare_owner_transfer(None).is_err());
        let fence = ingress.prepare_owner_transfer(Some(&owner)).unwrap();
        let mut migration = directory
            .begin_owner_migration(route.clone(), 1, fence)
            .unwrap_or_else(|_| panic!("exact fenced owner"));
        migration.prepare_source_restoration().unwrap().publish();
        assert!(migration.finish_arrival_transfer(None).is_err());
        migration.finish_arrival_transfer(Some(&mut owner)).unwrap();
        let ArrivalOwnerClaimKind::Routed(held) = owner.storage.0[0].as_ref().unwrap() else {
            panic!("retained routed owner");
        };
        assert_eq!(held.route.key().route_epoch(), migration.epoch());
        assert_eq!(held.action.route, held.route);
        let state = ingress.staged.lock().unwrap();
        assert_eq!(
            (state.accepted, state.observed, state.retained_len()),
            (1, 0, 1)
        );
        assert!(!state.owner_transfer);
    }

    #[test]
    fn arrival_ingress_claim_notice_and_owner_drain_conserve_fifo_frontiers() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(41, 0).expect("first fixture pid");
        let second = domain.mint_pid(42, 0).expect("second fixture pid");

        let first_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(first.clone()))
                .expect("the first identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the open ingress admits the first signal"),
        };
        let wake = first_commit
            .commit()
            .expect("the quiet ingress mints one wake claim");
        let second_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(second.clone()))
                .expect("the second identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the nonquiet ingress admits the second signal"),
        };
        assert!(
            second_commit.commit().is_none(),
            "one nonquiet generation publishes only one wake"
        );
        {
            let state = ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!((state.accepted, state.observed), (2, 0));
            assert_eq!((state.signals, state.retained_len()), (2, 2));
            assert!(matches!(state.wake, ArrivalWakeState::Claimed(1)));
        }

        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .expect("the exact route accepts its sole wake notice");
        let owner = notice
            .into_owner_claim()
            .expect("the posted generation becomes one owner claim");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        for expected in [first, second] {
            let mut front = drain.claim_front().expect("the next FIFO signal remains");
            let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation()
            else {
                panic!("the fixture retains one identity link")
            };
            assert_eq!(from, expected);
            front.commit();
        }
        assert!(drain.claim_front().is_none());
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (2, 2));
        assert_eq!((state.signals, state.retained_len()), (0, 0));
        assert!(matches!(state.wake, ArrivalWakeState::Quiet(1)));
        drop(state);

        // An owner may observe this empty frontier and skip idle service.
        // A later remote publisher must still post a fresh wake generation.
        let late = domain.mint_pid(43, 0).expect("late fixture pid");
        let producer = Arc::clone(&ingress);
        let signal = late.clone();
        let wake = std::thread::spawn(move || {
            producer
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(signal)).unwrap(),
                )
                .unwrap_or_else(|_| panic!("the quiet ingress remains open"))
                .commit()
                .expect("late publication rearms the quiet owner")
        })
        .join()
        .expect("remote signal producer completes");
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
            )
            .expect("the later exact route posts its wake");
        let mut drain =
            ArrivalIngress::begin_guarded_resident_drain(notice.into_owner_claim().unwrap());
        let mut front = drain.claim_front().expect("late work remains owned");
        assert!(matches!(front.take_rootless_identity_after_prevalidation(),
            Signal::Link { from, .. } if from == late));
        front.commit();
        assert!(drain.claim_front().is_none());
        let state = ingress.staged.lock().unwrap();
        assert_eq!((state.accepted, state.observed), (3, 3));
        assert!(matches!(state.wake, ArrivalWakeState::Quiet(2)));
    }

    #[test]
    fn arrival_ingress_retry_drop_and_close_retire_exact_sources() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let first = domain.mint_pid(43, 0).expect("first fixture pid");
        let second = domain.mint_pid(44, 0).expect("second fixture pid");

        let first_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(first))
                .expect("the first identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the first signal is admitted"),
        };
        let wake = first_commit
            .commit()
            .expect("the first signal mints one wake claim");
        let second_commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(second))
                .expect("the second identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the second signal is admitted"),
        };
        assert!(second_commit.commit().is_none());
        let owner = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route.clone()),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the local route claims the ingress");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        drop(
            drain
                .claim_front()
                .expect("the first FIFO front is borrowed"),
        );
        let mut owner = drain.into_owner_claim();
        {
            let state = ingress
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!((state.accepted, state.observed, state.borrowed), (2, 0, 0));
            assert_eq!(state.retained_len(), 2);
            assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
        }

        owner.seal_admission();
        let late = domain.mint_pid(45, 0).expect("late fixture pid");
        assert!(
            ingress
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(late))
                        .expect("the late identity signal prepares"),
                )
                .is_err(),
            "sealed admission returns the exact late source"
        );
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let retired = drain
            .claim_front()
            .expect("the restored first front remains exact")
            .seal_admission_and_retire();
        assert_eq!(retired.len(), 2);
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (2, 2));
        assert_eq!(state.retained_len(), 0);
        assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
    }

    #[test]
    fn dropping_an_unconsumed_arrival_notice_terminally_retires_its_batch() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let source = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(46, 0)
            .expect("fixture pid");
        let commit = match ingress.begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(source))
                .expect("the identity signal prepares"),
        ) {
            Ok(commit) => commit,
            Err(_) => panic!("the open ingress admits one signal"),
        };
        let wake = commit
            .commit()
            .expect("the quiet ingress mints one wake claim");
        let notice = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .expect("the exact route accepts its notice");
        drop(notice);

        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (1, 1));
        assert_eq!(state.retained_len(), 0);
        assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
    }

    #[test]
    fn arrival_ingress_rootless_publication_preserves_relationship_and_liveness_order() {
        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let linked = domain.mint_pid(47, 0).expect("fixture link pid");
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let batches = [
            PreparedResidentSignalBatch::try_identity(link_signal(linked.clone()))
                .expect("the relationship signal prepares"),
            PreparedResidentSignalBatch::try_identity(Signal::ProcessLivenessReply {
                fence: ack.into_reply_fence(),
            })
            .expect("the liveness reply prepares"),
        ];
        let mut wake = None;
        for batch in batches {
            let commit = match ingress.begin_prepared_resident_signal_commit(batch) {
                Ok(commit) => commit,
                Err(_) => panic!("the open ingress admits the prepared signal"),
            };
            let claim = commit.commit();
            assert!(
                wake.is_none() || claim.is_none(),
                "one nonquiet ingress generation has one wake claim"
            );
            wake = wake.or(claim);
        }
        let owner = wake
            .expect("the first admission mints one wake claim")
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the exact local route claims the batch");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut inbox = Inbox::new();
        while let Some(front) = drain.claim_front() {
            let prepared = inbox.prepare_selected_rootless_staged_publication(front);
            let ResidentRootlessStagedFrontPreparation::Prepared(publication) = prepared else {
                panic!("both fixture signals are rootless identity publications")
            };
            if publication.publish_into(&mut inbox).is_err() {
                panic!("the reserved rootless publication commits")
            }
        }

        let Some(Signal::Link { from, .. }) = inbox.next_signal() else {
            panic!("the relationship signal retains the first FIFO position")
        };
        assert_eq!(from, linked);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
        let Some(Signal::ProcessLivenessReply { mut fence }) = inbox.next_signal() else {
            panic!("the liveness barrier retains the second FIFO position")
        };
        fence.mark_alive();
        fence.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    }

    #[test]
    fn arrival_ingress_message_and_trace_carriers_retain_one_fifo_generation() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let (_directory, ingress, route) = arrival_route_fixture();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let tracee = domain.mint_pid(48, 0).expect("fixture tracee");
        let gc = SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        };
        let reply = ingress
            .begin_prepared_entry_commit(
                system_task_reply_batch("arrival_request", &gc, true).try_into_batch(),
            )
            .expect("the open ingress admits the reply");
        let wake = reply
            .commit()
            .expect("the first message mints one wake claim");
        let trace = ingress
            .begin_prepared_entry_commit(
                exit_trace_batch(
                    "arrival_reason",
                    tracee.clone(),
                    TraceTimestampSnapshot::Monotonic(49),
                )
                .try_into_batch(),
            )
            .expect("the nonquiet ingress admits the trace");
        assert!(trace.commit().is_none());

        let owner = wake
            .into_notice(
                route.clone(),
                PreparedArrivalOwnerAction::new(route),
                PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
            )
            .and_then(ArrivalWakeNotice::into_owner_claim)
            .expect("the exact local route claims the carrier batch");
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut front = drain.claim_front().expect("the reply is first");
        let reply = front.entry.take().expect("the front retains its reply");
        front.commit();
        assert_eq!(
            system_task_reply_parts(reply),
            (
                "garbage_collect".to_owned(),
                "arrival_request".to_owned(),
                true,
            )
        );
        let mut front = drain.claim_front().expect("the exit trace is second");
        let trace = front.entry.take().expect("the front retains its trace");
        front.commit();
        assert_eq!(
            exit_trace_parts(trace),
            (
                "arrival_reason".to_owned(),
                tracee,
                TraceTimestampSnapshot::Monotonic(49),
            )
        );
        assert!(drain.claim_front().is_none());
    }

    fn staged_identity_pid(entry: StagedEntry) -> dreamvm_term::Pid {
        let StagedEntry::Signal(signal) = entry else {
            panic!("the fixture stages only identity signals")
        };
        let ResidentStagedSignal::Identity(Signal::Link { from, .. }) =
            signal.into_resident_signal()
        else {
            panic!("the fixture stages only link signals")
        };
        from
    }

    fn scalar_signal_recipe() -> ResidentSignalPublicationRecipe {
        let domain = dreamvm_term::VmIdentityDomain::new();
        ResidentSignalPublicationRecipe::normal_port_exit(
            domain.mint_port(1).expect("fixture port"),
        )
        .expect("a normal port exit has no resident roots")
    }

    #[test]
    fn selected_alias_exit_is_direct_and_retains_qualified_priority() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(50, 0).expect("source fixture pid");
        let alias = domain.mint_ref([51, 0, 0]).expect("fixture alias");
        let recipe = ResidentSignalPublicationRecipe::selected_inbound_dist_alias_exit(
            source,
            alias.clone(),
            SelectedInboundDistExitReasonKind::Normal,
            Vec::new(),
            None,
            true,
        )
        .expect("a scalar alias exit has no resident roots");

        let ResidentSignalRecipeKind::Exit {
            link_exit,
            priority,
            normal_kills,
            origin,
            ..
        } = recipe.kind
        else {
            panic!("the purpose constructor must bind one exit recipe")
        };
        assert_eq!(
            origin,
            ResidentSignalExitOrigin::ValidatedInboundAlias(alias)
        );
        assert!(!link_exit, "an ALTACT alias exit is direct");
        assert!(priority, "the qualified EEP-76 bit is retained");
        assert!(!normal_kills, "a remote direct exit is not self-exit");
    }

    #[test]
    fn alias_kill_keeps_its_receiver_qualification_in_the_ordered_lane() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(52, 0).expect("source fixture");
        let alias = domain.mint_ref([53, 0, 0]).expect("alias fixture");
        let recipe = ResidentSignalPublicationRecipe::selected_local_alias_exit(
            source.clone(),
            alias.clone(),
            SelectedInboundDistExitReasonKind::Kill,
            Vec::new(),
            true,
        )
        .expect("a kill has no reason root");
        assert!(!recipe.is_high_priority());
        let signal = Signal::Exit {
            from: source,
            origin: ResidentSignalExitOrigin::LocalAlias(alias),
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: true,
        };
        assert!(!is_high_priority(&signal));
    }

    fn system_task_reply_batch(
        id: &'static str,
        kind: &SystemTaskKind,
        result: bool,
    ) -> PreparedResidentSystemTaskReplyBatch {
        PreparedResidentSystemTaskReplyBatch::try_new(
            OwnedTerm::portable_atom(erly_symbols::Atom::known(id)),
            kind,
            result,
        )
        .unwrap_or_else(|_| panic!("the fixed reply carrier preallocates"))
    }

    fn system_task_reply_parts(entry: StagedEntry) -> (String, String, bool) {
        let StagedEntry::ResidentSystemTaskReply(recipe) = entry else {
            panic!("the fixture stages only system-task replies")
        };
        let (mut request_ids, _plan, tag, result) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(_) => panic!("the fixed reply plan prepares"),
        };
        let request_id = request_ids
            .pop()
            .expect("one reply retains one request identifier");
        let request_id = request_id
            .as_portable_atom()
            .expect("the fixture identifier is portable")
            .as_str()
            .to_owned();
        let ResidentSystemTaskReplyResult::SystemTask(result) = result else {
            panic!("the fixture inspects only Boolean system-task replies")
        };
        (tag.as_str().to_owned(), request_id, result)
    }

    fn exit_trace_batch(
        reason: &'static str,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> PreparedResidentExitTraceBatch {
        PreparedResidentExitTraceBatch::try_new(
            OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
            tracee,
            timestamp,
        )
        .unwrap_or_else(|_| panic!("the fixed trace carrier preallocates"))
    }

    fn exit_trace_parts(
        entry: StagedEntry,
    ) -> (
        String,
        dreamvm_term::Pid,
        dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        let StagedEntry::ResidentExitTrace(recipe) = entry else {
            panic!("the fixture stages only exit traces")
        };
        let (mut reasons, _plan, tracee, timestamp) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(_) => panic!("the fixed exit-trace plan prepares"),
        };
        let reason = reasons
            .pop()
            .expect("one exit trace retains one reason")
            .as_portable_atom()
            .expect("the fixture reason is portable")
            .as_str()
            .to_owned();
        (reason, tracee, timestamp)
    }

    #[test]
    fn selected_receive_trace_structure_change_rejects_stale_credit_and_retries_exact_recipe() {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let sender = domain.mint_pid(39, 0).expect("fixture sender");
        let receiver = domain.mint_pid(40, 0).expect("fixture receiver");
        let mut inbox = Inbox::new();
        let publication = inbox
            .prepare_resident_seq_trace_receive_publication(
                nil_word(),
                ResidentSeqTraceReceiveRecipe::new(
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_message")),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_label")),
                    37,
                    38,
                    Some(sender.clone()),
                    receiver.clone(),
                    TraceTimestampSnapshot::Monotonic(9),
                ),
            )
            .unwrap_or_else(|_| panic!("the first destination snapshot prevalidates"));
        let PrevalidatedResidentSeqTraceReceivePublication {
            generation,
            reservation,
            roots,
            plan,
            last_count,
            serial,
            sender: observed_sender,
            receiver: observed_receiver,
            timestamp,
            output: _,
            _thread_bound: _,
        } = publication;
        inbox.removals = inbox.removals.checked_add(1).expect("fixture mutation");
        assert_eq!(
            inbox
                .cancel_message_insertion(reservation)
                .expect_err("the stale destination snapshot cannot commit"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
        drop(plan.expect("the stale publication retains its build plan"));
        let recipe = ResidentSeqTraceReceiveRecipe::from_prepared_parts(
            roots.expect("the stale publication retains both owned roles"),
            last_count,
            serial,
            observed_sender,
            observed_receiver,
            timestamp,
        )
        .with_generation(generation);

        let retried = inbox
            .prepare_resident_seq_trace_receive_publication(nil_word(), recipe)
            .unwrap_or_else(|_| {
                panic!("the exact recipe retries against the new destination snapshot")
            });
        let recipe = restore_prevalidated_seq_trace_receive(retried);
        let (roots, _plan, last_count, serial, observed_sender, observed_receiver, timestamp) =
            recipe
                .into_prepared_parts()
                .unwrap_or_else(|_| panic!("the recovered recipe prepares again"));
        assert_eq!(
            roots[0].as_portable_atom().unwrap().as_str(),
            "changed_message"
        );
        assert_eq!(
            roots[1].as_portable_atom().unwrap().as_str(),
            "changed_label"
        );
        assert_eq!(last_count, 37);
        assert_eq!(serial, 38);
        assert_eq!(observed_sender, Some(sender));
        assert_eq!(
            observed_receiver,
            ResidentSeqTraceEventTarget::Receive(receiver)
        );
        assert_eq!(timestamp, TraceTimestampSnapshot::Monotonic(9));
    }

    #[test]
    fn selected_exit_system_task_census_and_commit_preserve_exact_fifo() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
        let linked = domain.mint_pid(44, 0).expect("relationship fixture pid");
        let proof = dreamvm_term::execution_word_proof();
        let first = proof.small(71).expect("first request identifier");
        let second = proof.small(72).expect("second request identifier");
        inbox.push_signal(Signal::SystemTask {
            request_id: crate::signal_queue::ResidentSignalRoot::unpublished(first),
            requester: requester.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        });
        inbox.push_signal(Signal::link(linked.clone()));
        inbox.push_signal(Signal::SystemTask {
            request_id: crate::signal_queue::ResidentSignalRoot::unpublished(second),
            requester: requester.clone(),
            kind: SystemTaskKind::CheckProcessCode {
                module: dreamvm_term::AtomIndex::pack(
                    erly_symbols::Atom::known("exit_fixture"),
                    0,
                    0,
                ),
            },
        });

        let prepared = inbox
            .prepare_selected_exit_system_tasks()
            .expect("the exact queued census preallocates");
        assert_eq!(
            prepared
                .iter()
                .map(|task| task.request_id)
                .collect::<Vec<_>>(),
            vec![first, second]
        );
        assert!(prepared.iter().all(|task| task.requester == requester));
        inbox.commit_selected_exit_system_tasks(&prepared);

        let Some(Signal::Link { from, .. }) = inbox.next_signal() else {
            panic!("system-task cleanup preserves unrelated signal order")
        };
        assert_eq!(from, linked);
        assert!(inbox.next_signal().is_none());
    }

    #[test]
    fn deferred_exit_replacement_preserves_the_frozen_trace_label() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(41, 0).expect("source fixture pid");
        let old_reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("old_reason"));
        let label = OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_label"));
        let mut recipe = ResidentSignalPublicationRecipe::abnormal_exit(
            source,
            owned_cohort(vec![old_reason, label]),
            Some(trace_metadata()),
            true,
            false,
            false,
        )
        .expect("a traced abnormal exit retains reason then label");

        recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("replacement"),
        )]));
        let (roots, target) = recipe.into_prepared_signal();
        assert_eq!(target.root_count(), 2);
        let Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label }) = roots else {
            panic!("a replaced traced exit uses the mixed-backing purpose")
        };
        assert_eq!(
            reason.as_portable_atom().map(|atom| atom.as_str()),
            Some("replacement")
        );
        assert_eq!(
            label.as_portable_atom().map(|atom| atom.as_str()),
            Some("trace_label")
        );
    }

    #[test]
    fn scalar_traced_exit_becomes_abnormal_without_advancing_trace_state() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let source = domain.mint_pid(42, 0).expect("source fixture pid");
        let metadata = trace_metadata();
        let mut recipe = ResidentSignalPublicationRecipe::normal_exit(
            source,
            Some(owned_cohort(vec![OwnedTerm::portable_atom(
                erly_symbols::Atom::known("trace_label"),
            )])),
            Some(metadata.clone()),
            true,
            false,
            false,
        )
        .expect("a scalar traced exit retains one label");

        recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("replacement"),
        )]));
        let (_, target) = recipe.into_prepared_signal();
        let PreparedSignalTarget::Two {
            purpose:
                PreparedTwoRootSignal::ExitReasonAndTrace {
                    metadata: observed, ..
                },
            ..
        } = target
        else {
            panic!("a scalar traced replacement becomes an abnormal two-role exit")
        };
        assert_eq!(observed.serial_prev, metadata.serial_prev);
        assert_eq!(observed.serial_curr, metadata.serial_curr);
    }

    #[test]
    fn selected_exit_relationship_cleanup_is_preflighted_and_exact() {
        let mut inbox = Inbox::new();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let linked = domain.mint_pid(34, 0).expect("link fixture pid");
        let leader = domain.mint_pid(35, 0).expect("leader fixture pid");
        inbox.push_signal(Signal::link(linked.clone()));
        inbox.push_signal(Signal::SetGroupLeader {
            new_leader: leader.clone(),
        });

        let prepared = inbox
            .prepare_selected_exit_relationships()
            .expect("one rootless cleanup preflights");
        assert_eq!(
            prepared,
            vec![SelectedQueuedExitRelationship::Link { from: linked }]
        );
        inbox.commit_selected_exit_relationships(&prepared);

        let remaining: Vec<_> = inbox.signal_iter().collect();
        assert_eq!(remaining.len(), 1);
        assert!(matches!(
            remaining[0],
            Signal::SetGroupLeader { new_leader } if new_leader == &leader
        ));
    }

    #[test]
    fn selected_system_limit_exit_stays_scalar_until_exact_atom_materialization() {
        let mut inbox = Inbox::new();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(24, 0)
            .expect("fixture pid");
        let recipe = ResidentSignalPublicationRecipe::system_limit_exit(
            from.clone(),
            None,
            None,
            true,
            false,
            false,
        )
        .expect("system_limit carries no resident root");
        let prepared = inbox
            .prepare_resident_signal_publication(nil_word(), recipe)
            .expect("reserve one scalar exit");
        let PrevalidatedResidentSignalPublication {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the unchanged exit prevalidates");
        assert!(roots.is_none());
        let signal = target.install([nil_word(); 2]);
        credit.reservation.arm_postcommit();
        inbox
            .prepare_scheduler_resident_inbox_postcommit(
                SchedulerResidentInboxPostcommitPublication {
                    kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
                    retirement_incident: false,
                    _thread_bound: std::marker::PhantomData,
                },
            )
            .publish();

        let Some(Signal::Exit {
            from: observed,
            reason,
            ..
        }) = inbox.next_signal()
        else {
            panic!("the exact exit signal is published")
        };
        assert_eq!(observed, from);
        assert_eq!(
            reason
                .selected_scalar_atom()
                .expect("system_limit is scalar")
                .as_str(),
            "system_limit"
        );
    }

    fn nil_word() -> ExecutionWord {
        dreamvm_term::execution_word_proof().nil()
    }

    fn scalar_postcommit(inbox: &mut Inbox) -> SchedulerResidentInboxPostcommitPublication {
        let prepared = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve one scalar signal");
        let PrevalidatedResidentSignalPublication {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the exact unchanged inbox prevalidates");
        assert!(roots.is_none());
        assert_eq!(target.root_count(), 0);
        let signal = target.install([nil_word(); 2]);
        credit.reservation.arm_postcommit();
        SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        }
    }

    fn message_postcommit(
        inbox: &mut Inbox,
        value: i64,
        priority: bool,
    ) -> SchedulerResidentInboxPostcommitPublication {
        let reservation = inbox
            .publication_identity
            .reserve()
            .expect("reserve one message epoch");
        let destination = if priority {
            &mut inbox.priority_messages
        } else {
            &mut inbox.entries
        };
        destination
            .try_reserve(1)
            .expect("reserve the exact message lane");
        let snapshot = inbox.publication_snapshot();
        let mut reservation = reservation.seal(snapshot);
        reservation.arm_postcommit();
        let after_counts = inbox
            .message_counts
            .checked_add(1, 1)
            .expect("fixture count")
            .0;
        let final_state = snapshot
            .after_message(priority, after_counts)
            .expect("fixture final state");
        SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit: ResidentInboxPublicationCredit {
                    reservation,
                    after_counts,
                    final_state,
                },
                entry: InboxEntry::Message {
                    term: dreamvm_term::execution_word_proof()
                        .small(value)
                        .expect("fixture small"),
                    token: ResidentInboxMsgToken::Nil,
                    publication_epoch: None,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        }
    }

    fn monitor_ref(domain: &dreamvm_term::VmIdentityDomain, value: u32) -> Ref {
        domain
            .mint_ref([value, 0, 0])
            .expect("fixture reference belongs to the domain")
    }

    fn publish_reserved_message(inbox: &mut Inbox, value: i64, priority: bool) {
        let reservation = inbox
            .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1)
            .expect("the fixture reserves one ordinary message");
        inbox.publish_reserved_messages(
            reservation,
            vec![
                dreamvm_term::execution_word_proof()
                    .small(value)
                    .expect("fixture small"),
            ]
            .into_boxed_slice(),
        );
    }

    fn publish_monitor_down(
        inbox: &mut Inbox,
        monitor_ref: Ref,
        value: i64,
        priority: bool,
        traced: bool,
    ) {
        let token = if traced {
            InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
                1, 2, false, false, false, false, false, false, None,
            ))
        } else {
            InboxMessageTokenPurpose::Preserve
        };
        let root_count = if traced { 2 } else { 1 };
        let reservation = inbox
            .reserve_monitor_down_message_insertion(monitor_ref, token, priority, root_count)
            .expect("the fixture reserves one monitor DOWN");
        let proof = dreamvm_term::execution_word_proof();
        let mut roots = Vec::with_capacity(root_count);
        roots.push(proof.small(value).expect("fixture small"));
        if traced {
            roots.push(proof.small(value + 100).expect("fixture trace label"));
        }
        inbox.publish_reserved_messages(reservation, roots.into_boxed_slice());
    }

    #[test]
    fn selected_mailbox_await_scan_is_independent_and_priority_first() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 5, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();
        let ordinary_save = inbox.save_ptr;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let priority = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&priority, |message, _| message)
            .expect("priority candidate remains exact");
        assert_eq!(observed, proof.small(5).expect("fixture small"));
        assert_eq!(inbox.save_ptr, ordinary_save);
        assert_eq!(inbox.priority_save_ptr, 1);

        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
            .expect("advance independent cursor");
        let ordinary = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("ordinary candidate")
            .expect("ordinary message exists");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&ordinary, |message, _| message)
            .expect("ordinary candidate remains exact");
        assert_eq!(observed, proof.small(10).expect("fixture small"));
        assert_eq!(inbox.save_ptr, ordinary_save);
        assert_eq!(inbox.priority_save_ptr, 1);
    }

    #[test]
    fn selected_mailbox_await_claim_and_commit_shift_but_never_reset_save_ptrs() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 30, false);
        publish_reserved_message(&mut inbox, 5, true);
        inbox.save_ptr = 2;
        inbox.priority_save_ptr = 1;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let priority = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
            .expect("skip unmatched priority");
        let first = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("first ordinary candidate")
            .expect("ordinary message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &first)
            .expect("skip first ordinary");
        let matched = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("matched ordinary candidate")
            .expect("second ordinary message exists");
        let message = inbox
            .claim_resident_mailbox_await_candidate(&matched)
            .expect("claim matched message");
        assert_eq!(message, proof.small(20).expect("fixture small"));
        assert_eq!(inbox.save_ptr, 2, "claim does not change bytecode cursor");
        assert_eq!(inbox.priority_save_ptr, 1);

        assert!(matches!(
            inbox.commit_resident_mailbox_await_candidate(matched),
            ResidentInboxMsgToken::Undefined
        ));
        assert_eq!(
            inbox.save_ptr, 1,
            "ordinary cursor stays on the same logical third message"
        );
        assert_eq!(
            inbox.priority_save_ptr, 1,
            "an ordinary removal cannot reset the priority cursor"
        );
        let Some(InboxEntry::Message { term, .. }) = inbox.entries.get(1) else {
            panic!("the third message remains at the shifted save pointer")
        };
        assert_eq!(*term, proof.small(30).expect("fixture small"));
    }

    #[test]
    fn selected_mailbox_await_priority_removal_shifts_only_the_priority_cursor() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        publish_reserved_message(&mut inbox, 5, true);
        publish_reserved_message(&mut inbox, 6, true);
        inbox.save_ptr = 1;
        inbox.priority_save_ptr = 2;

        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let matched = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("priority candidate")
            .expect("priority message exists");
        let message = inbox
            .claim_resident_mailbox_await_candidate(&matched)
            .expect("claim priority message");
        assert_eq!(message, proof.small(5).expect("fixture small"));
        assert!(matches!(
            inbox.commit_resident_mailbox_await_candidate(matched),
            ResidentInboxMsgToken::Undefined
        ));

        assert_eq!(inbox.priority_save_ptr, 1);
        assert_eq!(
            inbox.save_ptr, 1,
            "a priority removal cannot disturb the ordinary bytecode cursor"
        );
        let Some(InboxEntry::Message { term, .. }) = inbox.priority_messages.front() else {
            panic!("the second priority message remains at the shifted cursor")
        };
        assert_eq!(*term, proof.small(6).expect("fixture small"));
    }

    #[test]
    fn selected_mailbox_await_cursor_restarts_after_unrelated_removal() {
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_reserved_message(&mut inbox, 20, false);
        let mut cursor = inbox
            .resident_mailbox_await_cursor()
            .expect("checked cursor generation");
        let first = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("first candidate")
            .expect("first message exists");
        inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &first)
            .expect("advance independent cursor");
        let _ = inbox.remove_entry(0);

        let restarted = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .expect("cursor generation refreshes")
            .expect("remaining message is rescanned");
        let observed = inbox
            .with_resident_mailbox_await_candidate_words(&restarted, |message, _| message)
            .expect("restarted candidate remains exact");
        assert_eq!(observed, proof.small(20).expect("fixture small"));
    }

    #[test]
    fn selected_monitor_down_carrier_keeps_one_cold_pointer() {
        assert_eq!(
            std::mem::size_of::<ResidentMonitorDownMessageBox>(),
            std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn selected_monitor_down_removal_preserves_wrong_ref_and_reconciles_ordinary_lane() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 41);
        let wrong = monitor_ref(&domain, 42);
        let from = domain.mint_pid(7, 0).expect("fixture pid");
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, target.clone(), 20, false, true);
        inbox.push_signal(Signal::link(from));
        publish_reserved_message(&mut inbox, 30, false);
        inbox.signal_floor = 2;
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        assert!(inbox.has_delivered_monitor_down(&target));
        let before = inbox.publication_snapshot();
        assert!(!inbox.remove_delivered_monitor_down(&wrong));
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (3, 1));
        assert_eq!(inbox.signal_floor, 2);

        assert!(inbox.remove_delivered_monitor_down(&target));
        assert!(!inbox.has_delivered_monitor_down(&target));
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(inbox.signal_floor, 1);
        assert_eq!(inbox.removals, before.removals.wrapping_add(1));
        assert_eq!(inbox.save_ptr, 0);
        assert_eq!(inbox.priority_save_ptr, 0);

        let proof = dreamvm_term::execution_word_proof();
        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        assert_eq!(
            payloads,
            [10, 30].map(|value| proof.small(value).expect("fixture small"))
        );
    }

    #[test]
    fn stale_seq_event_publication_releases_seat_without_queue_or_count_changes() {
        let service = crate::SeqTraceResetGeneration::new();
        let mut inbox = Inbox::new();
        let mut publication = message_postcommit(&mut inbox, 17, false);
        let before = inbox.publication_snapshot();
        let SchedulerResidentInboxPostcommitKind::Message {
            event_generation, ..
        } = &mut publication.kind
        else {
            unreachable!("the fixture prepares a message publication")
        };
        *event_generation = Some(service.stamp());
        service.advance().expect("one checked reset advances");
        inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
            .publish();
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        let fresh = message_postcommit(&mut inbox, 23, false);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(fresh)
            .publish();
        assert_eq!(inbox.resident_root_counts(), (1, 0));
    }

    #[test]
    fn selected_seq_trace_stamp_rejects_another_vm_at_the_same_generation() {
        let source = crate::SeqTraceResetGeneration::new();
        let destination = crate::SeqTraceResetGeneration::new();
        let mut metadata = trace_metadata();
        metadata.admit_destination(&source);
        assert!(metadata.is_current());
        metadata.admit_destination(&destination);
        assert!(!metadata.is_current());
        destination.advance().expect("the destination can advance");
        assert!(!metadata.is_current());
    }

    #[test]
    fn selected_seq_trace_stale_scrub_preserves_fresh_token_and_label_roots() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let service = crate::SeqTraceResetGeneration::new();
        let old_ref = monitor_ref(&domain, 73);
        let fresh_ref = monitor_ref(&domain, 74);
        let mut inbox = Inbox::new();
        inbox.bind_seq_trace_generation(service.clone());
        publish_monitor_down(&mut inbox, old_ref.clone(), 10, false, true);
        service.advance().expect("one checked reset advances");
        publish_monitor_down(&mut inbox, fresh_ref.clone(), 20, true, true);
        assert_eq!(inbox.resident_root_counts(), (2, 2));
        inbox.clear_stale_seq_trace_tokens();
        assert_eq!(inbox.resident_root_counts(), (2, 1));
        assert!(inbox.has_delivered_monitor_down(&old_ref));
        assert!(inbox.has_delivered_monitor_down(&fresh_ref));
        let mut labels = Vec::new();
        inbox
            .visit_roots_mut(|kind, word| {
                if kind == InboxRootKind::SeqTraceLabel {
                    labels.push(*word);
                }
            })
            .retain();
        assert_eq!(
            labels,
            vec![
                dreamvm_term::execution_word_proof()
                    .small(120)
                    .expect("fresh label")
            ]
        );
        inbox.clear_stale_seq_trace_tokens();
        assert_eq!(inbox.resident_root_counts(), (2, 1));
    }

    #[test]
    fn selected_seq_trace_reset_preserves_monitor_down_and_exact_message_roots() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let priority_ref = monitor_ref(&domain, 71);
        let ordinary_ref = monitor_ref(&domain, 72);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, priority_ref.clone(), 1, true, true);
        publish_monitor_down(&mut inbox, ordinary_ref.clone(), 2, false, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();
        assert_eq!(inbox.resident_root_counts(), (3, 2));

        inbox.clear_message_tokens();
        assert_eq!(inbox.resident_root_counts(), (3, 0));
        assert_eq!(inbox.save_ptr, 2);
        assert_eq!(inbox.priority_save_ptr, 1);
        let mut roots = 0;
        inbox
            .visit_roots_mut(|kind, _| {
                assert_eq!(kind, InboxRootKind::Message);
                roots += 1;
            })
            .retain();
        assert_eq!(roots, 3);
        assert!(inbox.remove_delivered_monitor_down(&priority_ref));
        assert!(inbox.remove_delivered_monitor_down(&ordinary_ref));
        assert_eq!(inbox.resident_root_counts(), (1, 0));
        inbox.clear_message_tokens();
        assert_eq!(inbox.resident_root_counts(), (1, 0));
    }

    #[test]
    fn selected_monitor_down_removal_is_priority_first_and_root_exact() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 51);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, target.clone(), 1, true, true);
        publish_reserved_message(&mut inbox, 2, true);
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        assert_eq!(inbox.resident_root_counts(), (3, 1));
        assert!(inbox.remove_delivered_monitor_down(&target));
        assert_eq!(inbox.priority_messages.len(), 1);
        assert_eq!(inbox.entries.len(), 1);
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(inbox.save_ptr, 0);
        assert_eq!(inbox.priority_save_ptr, 0);
        assert_eq!(inbox.removals, 1);

        let proof = dreamvm_term::execution_word_proof();
        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        assert_eq!(
            payloads,
            [2, 10].map(|value| proof.small(value).expect("fixture small"))
        );
    }

    #[test]
    fn selected_monitor_down_reservation_rejection_preserves_inbox() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = monitor_ref(&domain, 61);
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        inbox.save_ptr = inbox.entries.len();
        let before = inbox.publication_snapshot();

        let rejection = inbox.reserve_monitor_down_message_insertion(
            target,
            InboxMessageTokenPurpose::Preserve,
            false,
            2,
        );
        assert!(matches!(
            rejection,
            Err(InboxMessageInsertionReservationRejection::RootArity)
        ));
        assert_eq!(inbox.publication_snapshot(), before);
        assert_eq!(inbox.resident_root_counts(), (1, 0));
    }

    #[test]
    fn empty_resident_inbox_has_no_hidden_root_or_staging_authority() {
        let mut inbox = Inbox::new();
        assert_eq!(inbox.resident_root_counts(), (0, 0));
        let mut signal_roles = Vec::new();
        inbox.resident_signal_root_counts(|role| signal_roles.push(role));
        assert!(signal_roles.is_empty());
        let mut roles = Vec::new();
        let authority = inbox.visit_roots_mut(|role, _slot| roles.push(role));
        authority.retain();
        assert!(roles.is_empty());
    }

    #[test]
    fn selected_priority_lane_is_fifo_and_precedes_ordinary_roots() {
        let mut inbox = Inbox::new();
        for (value, priority) in [(10, false), (1, true), (2, true), (20, false)] {
            let publication = message_postcommit(&mut inbox, value, priority);
            assert!(
                !inbox
                    .prepare_scheduler_resident_inbox_postcommit(publication)
                    .publish()
            );
        }

        let mut visited = Vec::new();
        inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                visited.push(*word);
            }
        });
        let proof = dreamvm_term::execution_word_proof();
        assert_eq!(
            visited,
            [1, 2, 10, 20].map(|value| proof.small(value).expect("fixture small"))
        );
        assert_eq!(inbox.priority_messages.len(), 2);
        assert_eq!(inbox.entries.len(), 2);
    }

    #[test]
    fn mixed_signal_mutations_preserve_count_and_signal_free_prefix() {
        let reconcile = |inbox: &Inbox| {
            assert_eq!(inbox.signal_count, inbox.scan_signal_len());
            assert!(inbox.signal_floor <= inbox.entries.len());
            assert!(
                inbox
                    .entries
                    .iter()
                    .take(inbox.signal_floor)
                    .all(|entry| matches!(entry, InboxEntry::Message { .. }))
            );
            assert_eq!(inbox.signal_is_empty(), inbox.signal_count == 0);
            assert_eq!(inbox.signal_len(), inbox.scan_signal_len());
            let expected: Vec<_> = inbox
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    InboxEntry::Signal(signal) => Some(signal.as_ref()),
                    InboxEntry::Message { .. } => None,
                })
                .collect();
            let observed: Vec<_> = inbox.signal_iter().collect();
            assert_eq!(observed.len(), expected.len());
            assert!(
                observed
                    .iter()
                    .zip(&expected)
                    .all(|(left, right)| std::ptr::eq(*left, *right))
            );
            let mut expected_roles = Vec::new();
            for signal in expected {
                signal.execution_root_count(|role| {
                    expected_roles.push(inbox_signal_root_kind(role));
                });
            }
            let mut observed_roles = Vec::new();
            inbox.resident_signal_root_counts(|role| observed_roles.push(role));
            assert_eq!(observed_roles, expected_roles);
        };
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        inbox.push_signal(Signal::DeferredMessage { id: 1 });
        publish_reserved_message(&mut inbox, 20, false);
        inbox.push_signal(Signal::DeferredMessage { id: 2 });
        publish_reserved_message(&mut inbox, 5, true);
        reconcile(&inbox);

        let (index, signal) = inbox.take_next_queued_signal().expect("first signal");
        assert_eq!(index, 1);
        assert!(matches!(signal, Signal::DeferredMessage { id: 1 }));
        reconcile(&inbox);
        inbox.restore_signal_in_place(index, signal);
        reconcile(&inbox);

        assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
        assert_eq!(inbox.signal_floor, 0, "removal shifts the original floor");
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 1 })
        ));
        reconcile(&inbox);

        let (index, id) = inbox
            .take_next_deferred_message_signal()
            .expect("second signal");
        assert_eq!((index, id), (1, 2));
        reconcile(&inbox);
        inbox.restore_signal_in_place(index, Signal::DeferredMessage { id });
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 2 })
        ));
        reconcile(&inbox);
        publish_reserved_message(&mut inbox, 30, false);
        inbox.push_signal(Signal::DeferredMessage { id: 3 });
        reconcile(&inbox);
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::DeferredMessage { id: 3 })
        ));
        reconcile(&inbox);
        assert!(inbox.next_signal().is_none());
        reconcile(&inbox);
        assert_eq!(
            inbox.message_len(),
            3,
            "signal mutation preserves both message lanes"
        );
    }

    #[test]
    fn signal_iterator_keeps_root_census_and_kill_order_after_a_cold_prefix() {
        for prefix in [0, 1, 1024] {
            let mut inbox = Inbox::new();
            for value in 0..prefix {
                publish_reserved_message(&mut inbox, value, false);
            }
            assert_eq!(inbox.signal_iter().count(), 0);
            assert!(!inbox.has_high_priority_signal());
            assert!(!inbox.has_pending_direct_kill());
            assert!(!inbox.has_system_task_signal());
            let mut roles = Vec::new();
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());

            let domain = dreamvm_term::VmIdentityDomain::new();
            let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
            let request_id = dreamvm_term::execution_word_proof().small(71).unwrap();
            inbox.push_signal(Signal::SystemTask {
                request_id: crate::signal_queue::ResidentSignalRoot::unpublished(request_id),
                requester: requester.clone(),
                kind: SystemTaskKind::GarbageCollect {
                    mode: crate::GcRequest::Major,
                },
            });
            // The sole rooted signal may be withdrawn while only ordinary
            // messages remain. Its root returns with the same restored source.
            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert_eq!(inbox.signal_len(), 0);
            assert_eq!(inbox.signal_iter().count(), 0);
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());
            let mut signal_roots = 0;
            inbox
                .visit_roots_mut(|role, _| {
                    signal_roots += usize::from(role != InboxRootKind::Message);
                })
                .retain();
            assert_eq!(signal_roots, 0);
            inbox.restore_signal_in_place(index, signal);
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
            roles.clear();

            publish_reserved_message(&mut inbox, 2000, false);
            inbox.push_signal(Signal::Exit {
                from: requester,
                origin: ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            assert!(
                !inbox.has_high_priority_signal(),
                "kill cannot pass the earlier request"
            );
            assert!(inbox.has_pending_direct_kill());
            assert!(inbox.has_system_task_signal());
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
            let mut visited = Vec::new();
            inbox
                .visit_roots_mut(|role, word| {
                    if role == InboxRootKind::SignalSystemTaskRequestId {
                        visited.push(*word);
                    }
                })
                .retain();
            assert_eq!(visited, [request_id]);

            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert_eq!(index, prefix as usize);
            assert!(inbox.signal_floor > 0 || prefix == 0);
            assert!(!inbox.has_system_task_signal());
            assert!(inbox.has_high_priority_signal());
            inbox.restore_signal_in_place(index, signal);
            assert!(!inbox.has_high_priority_signal());
            assert!(inbox.has_system_task_signal());
            if prefix != 0 {
                assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
            }
            let (index, signal) = inbox.take_next_queued_signal().unwrap();
            assert!(matches!(signal, Signal::SystemTask { .. }));
            inbox.discard_signal_slot(index);
            assert!(inbox.has_high_priority_signal());
            assert!(matches!(
                inbox.next_signal(),
                Some(Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                })
            ));
            assert_eq!(inbox.signal_iter().count(), 0);
            assert!(!inbox.has_pending_direct_kill());
            let mut roles = Vec::new();
            inbox.resident_signal_root_counts(|role| roles.push(role));
            assert!(roles.is_empty());
        }
    }

    #[test]
    fn selected_signal_fold_terminals_preserve_prefix_indices_and_late_kill() {
        for prefix in [0, 1, 1024] {
            for priority in [false, true] {
                let domain = dreamvm_term::VmIdentityDomain::new();
                let from = domain.mint_pid(71, 0).expect("fixture pid");
                let exit = || Signal::Exit {
                    from: from.clone(),
                    origin: ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Normal,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                };
                let mut inbox = Inbox::new();
                for value in 0..prefix {
                    publish_reserved_message(&mut inbox, value as i64, false);
                }
                // Advance the existing floor through real signal removal,
                // rather than assigning a guessed floor in this fixture.
                inbox.push_signal(Signal::DeferredMessage { id: 71 });
                assert!(matches!(
                    inbox.next_signal(),
                    Some(Signal::DeferredMessage { id: 71 })
                ));
                assert_eq!(inbox.signal_floor, prefix);
                inbox.push_signal(exit());
                let generation = core::num::NonZeroU64::new(71).unwrap();
                let wrong = core::num::NonZeroU64::new(72).unwrap();
                let source = inbox
                    .install_resident_signal_fold_placeholder(generation)
                    .expect("the real exit becomes the exact marker");
                let before = inbox.publication_snapshot();
                assert!(
                    inbox
                        .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                        .is_err()
                );
                assert!(!inbox.discard_resident_signal_fold_placeholder(wrong));
                let source = inbox
                    .restore_resident_signal_fold_placeholder(wrong, source)
                    .expect_err("a stale generation returns the same source");
                assert_eq!(inbox.publication_snapshot(), before);
                let reservation = inbox
                    .reserve_resident_signal_fold_publication(generation, priority, 1, None)
                    .expect("the physical marker reserves its conversion");
                assert_eq!(reservation.index, prefix);
                let reserved = inbox.publication_snapshot();
                inbox
                    .cancel_resident_signal_fold_publication(reservation)
                    .unwrap();
                assert_eq!(inbox.publication_snapshot(), reserved);
                inbox
                    .restore_resident_signal_fold_placeholder(generation, source)
                    .expect("cancellation restores the original exit");
                assert!(matches!(&inbox.entries[prefix], InboxEntry::Signal(signal)
                    if matches!(signal.as_ref(), Signal::Exit { from: actual, reason: ExitReason::Normal, .. } if actual == &from)));

                let source = inbox
                    .install_resident_signal_fold_placeholder(wrong)
                    .unwrap();
                assert!(matches!(
                    source,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                let reservation = inbox
                    .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                    .unwrap();
                let folded = dreamvm_term::execution_word_proof().small(2001).unwrap();
                inbox.publish_resident_signal_fold(reservation, folded, ResidentInboxMsgToken::Nil);
                assert_eq!(inbox.signal_count, 0);
                assert_eq!(inbox.message_len(), prefix + 1);
                assert_eq!(inbox.resident_root_counts(), (prefix + 1, 0));
                let mut payloads = Vec::new();
                inbox
                    .visit_roots_mut(|role, word| {
                        if role == InboxRootKind::Message {
                            payloads.push(*word);
                        }
                    })
                    .retain();
                let mut expected = (0..prefix)
                    .map(|value| {
                        dreamvm_term::execution_word_proof()
                            .small(value as i64)
                            .unwrap()
                    })
                    .collect::<Vec<_>>();
                if priority {
                    expected.insert(0, folded);
                } else {
                    expected.push(folded);
                }
                assert_eq!(
                    payloads, expected,
                    "conversion retains both original lane orders"
                );

                inbox.push_signal(exit());
                let discarded = core::num::NonZeroU64::new(73).unwrap();
                let source = inbox
                    .install_resident_signal_fold_placeholder(discarded)
                    .unwrap();
                assert!(matches!(
                    source,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                inbox.push_signal(Signal::Exit {
                    from: from.clone(),
                    origin: ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
                let floor = inbox.signal_floor;
                if prefix > 0 {
                    assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
                    assert_eq!(inbox.signal_floor, floor - 1);
                }
                assert!(inbox.has_pending_direct_kill());
                assert!(
                    !inbox.has_high_priority_signal(),
                    "the late kill cannot overtake the marker"
                );
                assert_eq!(
                    inbox.next_resident_signal_fold_placeholder(),
                    Some(discarded)
                );
                inbox
                    .restore_resident_signal_fold_placeholder(discarded, source)
                    .expect("the same source restores after a below-floor removal");
                let restored = inbox
                    .install_resident_signal_fold_placeholder(discarded)
                    .unwrap();
                assert!(matches!(
                    restored,
                    Signal::Exit {
                        reason: ExitReason::Normal,
                        ..
                    }
                ));
                assert!(inbox.discard_resident_signal_fold_placeholder(discarded));
                assert_eq!(inbox.signal_count, 1);
                assert!(matches!(
                    inbox.next_signal(),
                    Some(Signal::Exit {
                        reason: ExitReason::Kill,
                        ..
                    })
                ));
                assert_eq!(inbox.signal_count, inbox.scan_signal_len());
                assert!(
                    inbox
                        .entries
                        .iter()
                        .take(inbox.signal_floor)
                        .all(|entry| matches!(entry, InboxEntry::Message { .. }))
                );
            }
        }
    }

    #[test]
    fn selected_signal_fold_priority_publication_preserves_exact_lane_order() {
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        let generation = core::num::NonZeroU64::new(1).expect("nonzero generation");
        inbox.push_signal(Signal::ResidentSignalFold { generation });
        publish_reserved_message(&mut inbox, 20, false);

        let reservation = inbox
            .reserve_resident_signal_fold_publication(generation, true, 1, None)
            .expect("the unchanged marker reserves one priority terminal");
        let folded = dreamvm_term::execution_word_proof()
            .small(99)
            .expect("fixture folded message");
        inbox.publish_resident_signal_fold(reservation, folded, ResidentInboxMsgToken::Nil);

        let mut payloads = Vec::new();
        let authority = inbox.visit_roots_mut(|role, word| {
            if role == InboxRootKind::Message {
                payloads.push(*word);
            }
        });
        authority.retain();
        let proof = dreamvm_term::execution_word_proof();
        assert_eq!(
            payloads,
            [99, 10, 20].map(|value| proof.small(value).expect("fixture small")),
            "one priority fold precedes existing ordinary FIFO without reordering it"
        );
        assert_eq!(inbox.signal_len(), 0);
        assert_eq!(inbox.resident_root_counts(), (3, 0));
    }

    #[test]
    fn selected_signal_fold_refusal_keeps_the_marker_and_counters_unchanged() {
        let mut inbox = Inbox::new();
        let generation = core::num::NonZeroU64::new(7).expect("nonzero generation");
        inbox.push_signal(Signal::ResidentSignalFold { generation });
        let before = inbox.publication_snapshot();
        let reservation = inbox
            .reserve_resident_signal_fold_publication(generation, false, 1, None)
            .expect("one exact terminal reservation");
        inbox
            .cancel_resident_signal_fold_publication(reservation)
            .expect("the unchanged marker cancels its terminal");
        let after = inbox.publication_snapshot();
        assert_eq!(after.entries_len, before.entries_len);
        assert_eq!(after.priority_messages_len, before.priority_messages_len);
        assert_eq!(after.message_counts, before.message_counts);
        assert_eq!(after.signal_count, before.signal_count);
        assert_eq!(after.save_ptr, before.save_ptr);
        assert_eq!(after.priority_save_ptr, before.priority_save_ptr);
        assert_eq!(after.signal_floor, before.signal_floor);
        assert_eq!(after.removals, before.removals);
        assert_eq!(
            inbox.next_resident_signal_fold_placeholder(),
            Some(generation)
        );
    }

    #[test]
    fn selected_priority_arrival_does_not_rewind_the_ordinary_save_cursor() {
        let mut inbox = Inbox::new();
        let ordinary = message_postcommit(&mut inbox, 10, false);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(ordinary)
            .publish();
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();

        let priority = message_postcommit(&mut inbox, 1, true);
        inbox
            .prepare_scheduler_resident_inbox_postcommit(priority)
            .publish();
        assert_eq!(inbox.save_ptr, 1);
        assert_eq!(inbox.priority_save_ptr, 0);
        assert!(inbox.has_unscanned_message());
        inbox.advance_save();
        assert!(!inbox.has_unscanned_message());
    }

    fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

    #[test]
    fn pending_liveness_reply_is_owner_work() {
        let mut inbox = Inbox::new();
        let (ack, _wait) = dreamvm_resources::ProcessLivenessAck::channel();
        inbox.push_signal(Signal::ProcessLivenessReply {
            fence: ack.into_reply_fence(),
        });
        assert!(inbox.has_pending_process_liveness_barrier());
    }

    #[test]
    fn hard_load_reply_preserves_fatal_and_unrelated_fifo_and_receive_cursor() {
        let mut inbox = Inbox::new();
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(7, 0)
            .unwrap();
        inbox.push_signal(Signal::Exit {
            from: from.clone(),
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        inbox.push_signal(Signal::link(from.clone()));
        let (other_ack, mut other_wait) = dreamvm_resources::ProcessLivenessAck::channel();
        inbox.push_signal(Signal::ProcessLivenessReply {
            fence: other_ack.into_reply_fence(),
        });
        let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let mut fence = ack.into_reply_fence();
        fence.mark_alive();
        assert!(fence.matches_wait(&wait));
        assert!(!fence.matches_wait(&other_wait));
        inbox.push_signal(Signal::ProcessLivenessReply { fence });
        inbox.save_ptr = inbox.entries.len();
        let before_save = inbox.save_ptr;
        let before_signals = inbox.signal_count;
        let selected = inbox.take_hard_load_liveness_reply(&wait).unwrap();
        assert_eq!(inbox.save_ptr, before_save - 1);
        assert_eq!(inbox.signal_count, before_signals - 1);
        assert!(poll_liveness(&mut wait).is_pending());
        selected.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        assert!(poll_liveness(&mut other_wait).is_pending());
        assert!(inbox.take_hard_load_liveness_reply(&wait).is_none());
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert!(
            matches!(inbox.next_signal(), Some(Signal::Link { from: actual, .. }) if actual == from)
        );
        assert!(matches!(
            inbox.next_signal(),
            Some(Signal::ProcessLivenessReply { .. })
        ));
    }

    #[test]
    fn non_liveness_retirement_preserves_the_exact_staged_signal() {
        let from = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(7, 0)
            .expect("fixture pid");
        let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
            Signal::link(from.clone()),
        )));

        let entry = match entry.retire_selected_process_liveness_request() {
            Ok(_) => panic!("a relationship signal is not a liveness request"),
            Err(entry) => entry,
        };
        let StagedEntry::Signal(signal) = entry else {
            panic!("rejected retirement returns the original signal entry")
        };
        assert!(matches!(
            signal.into_resident_signal(),
            ResidentStagedSignal::Identity(Signal::Link { from: actual, .. }) if actual == from
        ));
    }

    #[test]
    fn resident_publication_credit_rejects_foreign_and_changed_inboxes() {
        let mut first = Inbox::new();
        let second = Inbox::new();
        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the first inbox reserves one scalar signal");
        assert_eq!(
            second
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("a safe inbox identity rejects a foreign destination"),
            ResidentInboxPublicationCreditRejection::ForeignInbox
        );
        assert_eq!(
            first
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "foreign prevalidation drops and cancels only its original credit"
        );

        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the original inbox reserves a fresh epoch");
        first
            .publication_identity
            .brand
            .active_epoch
            .store(0, Ordering::Release);
        assert_eq!(
            first
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("a retired epoch is stale even for the same inbox"),
            ResidentInboxPublicationCreditRejection::StaleEpoch
        );

        let prepared = first
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("the original inbox may reserve again");
        first.removals = 1;
        assert_eq!(
            first
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("the complete structural snapshot detects mutation"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
    }

    #[test]
    fn resident_publication_credit_rejects_an_inexact_final_state() {
        let mut inbox = Inbox::new();
        let mut prepared = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve one scalar signal");
        prepared.credit.final_state.signal_count = prepared
            .credit
            .final_state
            .signal_count
            .checked_add(1)
            .expect("fixture signal count");
        assert_eq!(
            inbox
                .prevalidate_resident_signal_publication(prepared)
                .expect_err("the final state must be the exact reserved transition"),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "rejected final state drops and cancels its reservation"
        );
    }

    #[test]
    fn candidate_drop_cancels_only_its_matching_nonwrapping_epoch() {
        let mut inbox = Inbox::new();
        let first = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("reserve the first epoch");
        let first_epoch = first.credit.reservation.epoch;
        drop(first);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0
        );
        assert!(inbox.entries.is_empty());
        assert_eq!(inbox.message_counts.0, 0);
        assert_eq!(inbox.signal_count, 0);
        assert_eq!(
            (inbox.save_ptr, inbox.priority_save_ptr, inbox.signal_floor),
            (0, 0, 0)
        );

        let second = inbox
            .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
            .expect("cancellation permits one later reservation");
        let second_epoch = second.credit.reservation.epoch;
        assert!(
            second_epoch > first_epoch,
            "cancelled epochs are never reused"
        );
        let stale = InboxPublicationReservation {
            brand: Arc::clone(&inbox.publication_identity.brand),
            epoch: first_epoch,
            rollback: None,
            cancel_on_drop: true,
        };
        drop(stale);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            second_epoch.get(),
            "a stale Drop cannot cancel the newer reservation"
        );
        drop(second);

        inbox
            .publication_identity
            .brand
            .issued_epoch
            .store(u64::MAX, Ordering::Release);
        assert_eq!(
            inbox
                .publication_identity
                .reserve()
                .expect_err("epochs do not wrap"),
            ResidentInboxPublicationReservationRejection::EpochExhausted
        );
    }

    #[test]
    fn abandoning_a_postcommit_token_cannot_unwind_and_blocks_overtaking() {
        let mut inbox = Inbox::new();
        let committed = scalar_postcommit(&mut inbox);
        let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(committed);
        }));
        assert!(
            abandoned.is_ok(),
            "postcommit abandonment cannot unwind after the heap commit"
        );
        assert!(matches!(
            inbox.prepare_resident_signal_publication(nil_word(), scalar_signal_recipe()),
            Err(ResidentSignalPublicationPreparationError::Reservation {
                rejection: ResidentInboxPublicationReservationRejection::Busy,
                ..
            })
        ));
    }

    #[test]
    fn postcommit_publication_finishes_before_reporting_its_incident() {
        let mut inbox = Inbox::new();
        let mut committed = scalar_postcommit(&mut inbox);
        committed.retirement_incident = true;
        assert!(
            inbox
                .prepare_scheduler_resident_inbox_postcommit(committed)
                .publish()
        );
        assert_eq!(inbox.signal_count, 1);
        assert_eq!(inbox.entries.len(), 1);
        assert_eq!(
            inbox
                .publication_identity
                .brand
                .active_epoch
                .load(Ordering::Acquire),
            0,
            "publication releases the epoch only after queue membership exists"
        );
    }

    #[test]
    fn owned_authored_send_target_reserves_one_message_root_and_recovers_both_build_roots() {
        for tagged in [false, true] {
            let domain = dreamvm_term::VmIdentityDomain::new();
            let recipe = ResidentSendTraceRecipe::with_owned_target(
                OwnedTerm::portable_small(41).expect("portable message"),
                domain.mint_pid(1, 0).expect("fixture tracee"),
                OwnedTerm::portable_small(99).expect("portable authored target"),
                ResidentSendTraceOperation::Send,
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            );
            let recipe = recipe.with_match_spec_result(
                tagged.then(|| OwnedTerm::portable_small(73).expect("portable match result")),
            );
            let expected_roots = if tagged { 3 } else { 2 };
            let mut inbox = Inbox::new();
            let publication = inbox
                .prepare_resident_send_trace_publication(nil_word(), recipe)
                .unwrap_or_else(|_| panic!("the owned-target recipe prevalidates"));
            assert_eq!(
                publication.reservation.root_count, 1,
                "immutable build inputs collapse into one resident trace-message root",
            );
            assert_eq!(
                publication.roots.as_ref().map(Vec::len),
                Some(expected_roots),
                "the retry carrier keeps each original source distinct",
            );
            let recipe = restore_prevalidated_send_trace(publication);
            assert_eq!(
                inbox.message_counts.0, 0,
                "restoring a prepublication refusal leaves mailbox accounting unchanged",
            );

            let (roots, plan, tracee, target, operation, timestamp) = recipe
                .into_prepared_parts()
                .unwrap_or_else(|_| panic!("the recovered owned-target recipe prepares"));
            assert_eq!(roots.len(), expected_roots);
            assert_eq!(roots[0].as_portable_small(), Some(41));
            assert_eq!(roots[1].as_portable_small(), Some(99));
            if tagged {
                assert_eq!(roots[2].as_portable_small(), Some(73));
            }
            assert!(target.is_none());
            drop(plan);

            let restored = ResidentSendTraceRecipe::from_prepared_parts(
                roots, tracee, target, operation, timestamp,
            );
            let (roots, plan, _, target, _, _) = restored
                .into_prepared_parts()
                .unwrap_or_else(|_| panic!("one rejected publication recovers the exact recipe"));
            assert_eq!(roots.len(), expected_roots);
            assert_eq!(roots[0].as_portable_small(), Some(41));
            assert_eq!(roots[1].as_portable_small(), Some(99));
            if tagged {
                assert_eq!(roots[2].as_portable_small(), Some(73));
            }
            assert!(target.is_none());
            drop(plan);
        }
    }
}
